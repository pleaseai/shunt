//! What a decision call costs the caller whose turn it judged. Both tiers pass
//! the caller's credential through, so the decision call is the only charge.

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use serde_json::{json, Value};
use shunt::config::{
    AdminConfig, AuthMode, Config, PricingConfig, PricingOverride, SpendConfig, UpstreamAuth,
};
use shunt::gateway::spend::{
    meter::unknown_model_rates,
    pricing::{Rates, Usage},
    store::Period,
};
use shunt::server::AppState;
use wiremock::ResponseTemplate;

use crate::decision_judge::{choice, Deployment, KEY, KEY_ENV};
use crate::judge_harness::{
    can_bind_loopback, env, post_to, start_gateway_with_state, TestGateway, CLIENT_TOKEN,
    TOKENS_ENV,
};
use crate::user_turn;

const ADMIN_ENV: &str = "SHUNT_TEST_DECISION_ADMIN";

/// USD per million: input, output, cache read, cache write.
fn price() -> PricingOverride {
    PricingOverride {
        upstream: "decide".to_string(),
        model: "vendor/decide".to_string(),
        input: 3.0,
        output: 7.0,
        cache_read: 0.5,
        cache_write: 4.0,
    }
}

fn cost(rates: &Rates, input: u64, output: u64) -> u64 {
    rates.cost_femto_usd(&Usage {
        input_tokens: input,
        output_tokens: output,
        ..Usage::default()
    })
}

fn metered(config: &mut Config, overrides: Vec<PricingOverride>) {
    for upstream in &mut config.upstreams {
        upstream.auth = Some(UpstreamAuth::Shorthand(AuthMode::Passthrough));
    }
    config.server.admin = Some(AdminConfig {
        header: "x-shunt-admin-token".to_string(),
        tokens_env: ADMIN_ENV.to_string(),
        tokens_file: None,
        write_keys: Vec::new(),
        read_keys: Vec::new(),
        session_ttl_secs: 3600,
        pending_ttl_secs: 600,
        hide_observed: false,
        oidc: None,
    });
    config.server.spend = Some(SpendConfig {
        // Nothing is written to disk.
        state_path: Some(std::path::PathBuf::new()),
        pricing: Some(PricingConfig {
            multiplier: 1.0,
            overrides,
        }),
        ..SpendConfig::default()
    });
}

/// `reply` as the service's `status` answer, on a metered deployment.
async fn start(
    status: u16,
    reply: &Value,
    overrides: Vec<PricingOverride>,
) -> (Deployment, TestGateway, AppState) {
    let deployment =
        Deployment::new(ResponseTemplate::new(status).set_body_json(reply.clone())).await;
    let config = deployment.classifier_config(KEY_ENV, "", |config| metered(config, overrides));
    let (gateway, _, state) = start_gateway_with_state(config).await;
    (deployment, gateway, state)
}

/// What `principal` spent this month, read from last month's window when the
/// month turned after the charge.
fn spent(state: &AppState, principal: &str) -> u64 {
    let meter = state.gateway_stores.spend.meter();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let current = meter.spent(principal, Period::Monthly, now);
    current.max(meter.spent(principal, Period::Monthly, now - 120))
}

async fn turn(gateway: &TestGateway, token: &str) -> reqwest::Response {
    let response = post_to(gateway, "/v1/messages", user_turn(), Some(token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    response
}

fn reply(selected: &str, usage: Option<Value>) -> Value {
    let mut reply = json!({
        "answers": {"route": choice(selected, json!({"capable": 0.0}))},
    });
    if let Some(usage) = usage {
        reply["usage"] = usage;
    }
    reply
}

async fn metered_env() -> crate::common::EnvVars {
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    vars.set(ADMIN_ENV, "admin:admin-secret");
    vars.set(
        TOKENS_ENV,
        format!("client:{CLIENT_TOKEN},other:other-token"),
    );
    vars
}

/// AC-013, and the replies whose usage is unusual or absent.
#[tokio::test]
async fn a_decision_call_is_charged_at_its_override_price() {
    if !can_bind_loopback() {
        return;
    }
    let _vars = metered_env().await;
    let rates = Rates::from_usd_per_million(3.0, 7.0, 0.5, 4.0);
    let plain = json!({"input_tokens": 1200, "output_tokens": 90});
    let extra = json!({
        "input_tokens": 1200,
        "output_tokens": 90,
        "total_tokens": 1290,
        "cost": 0.00042,
        "cost_details": {"upstream_inference_cost": null},
    });
    let full = cost(&rates, 1200, 90);
    assert!(full > 0);
    let unmetered = reply("efficient", None);
    let estimate = serde_json::to_vec(&unmetered).unwrap().len().div_ceil(4) as u64;

    for (case, status, reply, source, expected) in [
        (
            "token counts only",
            200,
            reply("efficient", Some(plain.clone())),
            "llm-classifier",
            full,
        ),
        (
            "extra usage fields",
            200,
            reply("efficient", Some(extra)),
            "llm-classifier",
            full,
        ),
        (
            "an answer that cannot be used",
            200,
            reply("neither", Some(plain.clone())),
            "classifier_fail_open",
            full,
        ),
        (
            "no usage",
            200,
            unmetered,
            "llm-classifier",
            cost(&rates, 0, estimate),
        ),
        (
            "an error status",
            500,
            reply("efficient", Some(plain.clone())),
            "classifier_fail_open",
            0,
        ),
    ] {
        let (deployment, gateway, state) = start(status, &reply, vec![price()]).await;

        let response = turn(&gateway, CLIENT_TOKEN).await;

        assert_eq!(crate::source(&response), source, "{case}");
        assert_eq!(deployment.calls().await, 1, "{case}");
        assert_eq!(spent(&state, "client"), expected, "{case}");
    }
}

#[tokio::test]
async fn the_charge_lands_on_the_caller_whose_turn_was_judged() {
    if !can_bind_loopback() {
        return;
    }
    let _vars = metered_env().await;
    let usage = json!({"input_tokens": 1200, "output_tokens": 90});
    let (_deployment, gateway, state) =
        start(200, &reply("efficient", Some(usage)), vec![price()]).await;
    let one = cost(&Rates::from_usd_per_million(3.0, 7.0, 0.5, 4.0), 1200, 90);

    turn(&gateway, "other-token").await;
    assert_eq!(
        (spent(&state, "client"), spent(&state, "other")),
        (0, one),
        "after a turn of `other`"
    );
    turn(&gateway, CLIENT_TOKEN).await;
    assert_eq!(
        (spent(&state, "client"), spent(&state, "other")),
        (one, one),
        "after a turn of each"
    );
}

#[tokio::test]
async fn a_decision_model_without_a_price_is_charged_the_unknown_model_rate() {
    if !can_bind_loopback() {
        return;
    }
    let _vars = metered_env().await;
    let usage = json!({"input_tokens": 1200, "output_tokens": 90});
    let (_deployment, gateway, state) =
        start(200, &reply("efficient", Some(usage)), Vec::new()).await;

    turn(&gateway, CLIENT_TOKEN).await;

    let expected = cost(&unknown_model_rates(), 1200, 90);
    assert!(expected > 0);
    assert_eq!(spent(&state, "client"), expected);
}
