//! A decision model as the judge of a composite router: it sets the tier the
//! stage signals fall back to.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use reqwest::StatusCode;
use serde_json::{json, Value};
use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

use crate::common::log_capture::set_default_buffered;
use crate::decision_judge::{answer, choice, Deployment, KEY, KEY_ENV};
use crate::judge_harness::driven::{captured_capability_reply, judge_reply_mock, Judge};
use crate::judge_harness::{
    can_bind_loopback, decisive_messages, env, start_gateway, start_gateway_with_state, TestGateway,
};
use crate::{post, source, user_turn};

const CAPABLE: &str = "capable-alias";
const EFFICIENT: &str = "efficient-alias";

/// `judge` is the body of `[classifier]` that names the judge.
pub(crate) fn composite(judge: &str) -> String {
    format!(
        r#"
type = "composite"
judge_timeout_ms = 2000
[stage]
capable_target = "{CAPABLE}"
efficient_target = "{EFFICIENT}"
confidence_threshold = 0.5
[classifier]
classify_trigger = "user_turn"
{judge}
"#
    )
}

pub(crate) const DECISION: &str = r#"target = "decide""#;
const CHAT: &str = "target = \"judge-a\"\nbase_threshold = 0.5";

fn probability(capable: f64) -> ResponseTemplate {
    answer(choice("efficient", json!({"capable": capable})))
}

/// A tool continuation of [`user_turn`]: it consults no judge.
fn continuation(messages: Value) -> Value {
    let mut turn = user_turn().as_array().unwrap().clone();
    turn.extend(messages.as_array().unwrap().iter().cloned());
    Value::Array(turn)
}

fn clean_write() -> Value {
    json!([
        {"role": "assistant", "content": [{"type": "tool_use", "id": "w", "name": "Write"}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "w", "content": "ok"}]},
    ])
}

/// The tier and the source one turn reports.
async fn route(gateway: &TestGateway, messages: Value) -> (String, String) {
    let response = post(gateway, messages).await;
    assert_eq!(response.status(), StatusCode::OK);
    let tier = response.headers()["x-gateway-routed-model"]
        .to_str()
        .unwrap()
        .to_string();
    (tier, source(&response).to_string())
}

/// AC-005, and the two ways past the default cutoff of 0.92.
#[tokio::test]
async fn the_default_cutoff_keeps_a_probability_of_0_8_efficient() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    for (settings, capable, tier) in [
        ("", 0.8, EFFICIENT),
        ("", 0.93, CAPABLE),
        ("[classifier.decision]\ncutoff = 0.7", 0.8, CAPABLE),
    ] {
        let deployment = Deployment::new(probability(capable)).await;
        let router = composite(&format!("{DECISION}\n{settings}"));
        let gateway = start_gateway(deployment.config(&router, &[], KEY_ENV, |_| {})).await;

        let (routed, _) = route(&gateway, user_turn()).await;

        assert_eq!(routed, tier, "{settings:?} {capable}");
        assert_eq!(deployment.calls().await, 1, "{settings:?} {capable}");
    }
}

/// AC-006.
#[tokio::test]
async fn decisive_stage_signals_overrule_the_tier_the_decision_model_set() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    for (capable, set, signals, tier, by) in [
        (0.0, EFFICIENT, decisive_messages(), CAPABLE, "override"),
        (0.99, CAPABLE, clean_write(), EFFICIENT, "dimensions"),
    ] {
        let deployment = Deployment::new(probability(capable)).await;
        let gateway =
            start_gateway(deployment.config(&composite(DECISION), &[], KEY_ENV, |_| {})).await;

        assert_eq!(route(&gateway, user_turn()).await.0, set, "{by}");
        assert_eq!(
            route(&gateway, continuation(signals)).await,
            (tier.to_string(), by.to_string())
        );
        assert_eq!(deployment.calls().await, 1, "{by}");
    }
}

/// AC-011. The second user turn consults the judge again, so what it keeps is
/// the tier of the first, and the efficient default is not what serves it.
#[tokio::test]
async fn a_failed_decision_keeps_the_held_tier_or_the_efficient_one() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    for (reply, outcome) in [
        (ResponseTemplate::new(500), "upstream_error"),
        (answer(choice("capable", json!({}))), "invalid_reply"),
    ] {
        for held in [None, Some(CAPABLE)] {
            let deployment = Deployment::new(reply.clone()).await;
            let gateway =
                start_gateway(deployment.config(&composite(DECISION), &[], KEY_ENV, |_| {})).await;
            if let Some(tier) = held {
                Mock::given(any())
                    .respond_with(probability(0.99))
                    .up_to_n_times(1)
                    .with_priority(1)
                    .mount(&deployment.service)
                    .await;
                assert_eq!(route(&gateway, user_turn()).await.0, tier, "{outcome}");
            }
            let before = deployment.calls().await;
            let (guard, logs) = set_default_buffered();

            let (tier, _) = route(&gateway, user_turn()).await;
            drop(guard);

            let case = format!("{outcome}, held {held:?}");
            assert_eq!(tier, held.unwrap_or(EFFICIENT), "{case}");
            assert_eq!(deployment.calls().await, before + 1, "{case}");
            let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
            assert!(
                logs.contains(&format!("outcome=\"{outcome}\"")),
                "{case}: {logs}"
            );
        }
    }
}

/// An opening turn that both consults the judge and carries decisive tool
/// history is routed by the stage signals, and still reports how the call went.
#[tokio::test]
async fn an_overruled_judge_call_still_reports_how_it_went() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    for (reply, outcome) in [
        (ResponseTemplate::new(500), "upstream_error"),
        (answer(choice("capable", json!({}))), "invalid_reply"),
        (probability(0.0), "decided"),
    ] {
        let deployment = Deployment::new(reply).await;
        let router = composite(DECISION).replace(r#""user_turn""#, r#""new_session""#);
        let gateway = start_gateway(deployment.config(&router, &[], KEY_ENV, |_| {})).await;
        let (guard, logs) = set_default_buffered();

        let routed = route(&gateway, continuation(decisive_messages())).await;
        drop(guard);

        assert_eq!(
            routed,
            (CAPABLE.to_string(), "override".to_string()),
            "{outcome}"
        );
        assert_eq!(deployment.calls().await, 1, "{outcome}");
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains(&format!("outcome=\"{outcome}\"")),
            "{outcome}: {logs}"
        );
    }
}

/// The router metrics of one turn, as `(name, attributes)` pairs.
async fn routed_with_metrics(
    gateway: &TestGateway,
) -> ((String, String), BTreeSet<(String, String)>) {
    let transport = sentry::test::TestTransport::new();
    let options = sentry::ClientOptions::new()
        .dsn("https://public@sentry.invalid/1")
        .transport(transport.clone())
        .enable_metrics(true)
        .enable_logs(false);
    let client = Arc::new(sentry::Client::from(options));
    let hub = Arc::new(sentry::Hub::new(
        Some(client.clone()),
        Arc::new(sentry::Scope::default()),
    ));
    // The runtime has one thread, so the gateway records on this hub too.
    let guard = sentry::HubSwitchGuard::new(hub);
    let routed = route(gateway, user_turn()).await;
    drop(guard);
    client.flush(Some(Duration::from_secs(5)));

    let mut metrics = BTreeSet::new();
    for envelope in transport.fetch_and_clear_envelopes() {
        let mut bytes = Vec::new();
        envelope.to_writer(&mut bytes).unwrap();
        for line in String::from_utf8(bytes).unwrap().lines() {
            let line: Value = serde_json::from_str(line).unwrap();
            for item in line["items"].as_array().into_iter().flatten() {
                let name = item["name"].as_str().unwrap();
                if name.starts_with("shunt.stage_router.") || name.starts_with("shunt.router.") {
                    let labels: Vec<String> =
                        ["model", "algorithm", "target", "tier", "source", "outcome"]
                            .iter()
                            .filter_map(|key| {
                                let value = item["attributes"][*key]["value"].as_str()?;
                                Some(format!("{key}={value}"))
                            })
                            .collect();
                    metrics.insert((name.to_string(), labels.join(" ")));
                }
            }
        }
    }
    (routed, metrics)
}

/// The two kinds of judge, agreeing on a tier, are told apart by nothing the
/// turn reports.
#[tokio::test]
async fn a_settled_turn_reports_what_a_chat_judged_one_reports() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    for (tier, label, p_solve, capable) in [
        (CAPABLE, "capable", 0.1, 0.99),
        (EFFICIENT, "efficient", 0.9, 0.01),
    ] {
        let deployment = Deployment::new(probability(capable)).await;
        let chat = MockServer::start().await;
        judge_reply_mock(captured_capability_reply("upstream-judge-a", p_solve), 1)
            .mount(&chat)
            .await;
        let judges = [Judge::anthropic("judge-a", &chat)];
        let mut reports = Vec::new();
        for judge in [CHAT, DECISION] {
            let config = deployment.config(&composite(judge), &judges, KEY_ENV, |_| {});
            reports.push(routed_with_metrics(&start_gateway(config).await).await);
        }

        chat.verify().await;
        assert_eq!(deployment.calls().await, 1, "{tier}");
        assert_eq!(reports[0], reports[1], "{tier}");
        let ((routed, source), metrics) = &reports[1];
        assert_eq!(routed, tier);
        let stage = metrics
            .iter()
            .find(|(name, _)| name == "shunt.stage_router.decisions")
            .unwrap_or_else(|| panic!("{tier}: no stage metric in {metrics:?}"));
        assert!(
            stage.1.ends_with(&format!("tier={label} source={source}")),
            "{stage:?}"
        );
        assert!(
            metrics
                .iter()
                .any(|(name, labels)| name == "shunt.router.judge_calls"
                    && labels.ends_with("outcome=decided")),
            "{metrics:?}"
        );
    }
}

/// The chat judge sets the capable tier and the decision model the efficient
/// one, so the tier shows which was asked.
#[tokio::test]
async fn a_reload_that_switches_the_kind_of_judge_applies_to_the_next_turn() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let deployment = Deployment::new(probability(0.0)).await;
    let chat = MockServer::start().await;
    judge_reply_mock(captured_capability_reply("upstream-judge-a", 0.1), 2)
        .mount(&chat)
        .await;
    let judges = [Judge::anthropic("judge-a", &chat)];
    let path = std::env::temp_dir().join(format!(
        "shunt-decision-judge-reload-{}.toml",
        std::process::id()
    ));
    let (gateway, shared, _) =
        start_gateway_with_state(deployment.config(&composite(CHAT), &judges, KEY_ENV, |_| {}))
            .await;
    assert_eq!(route(&gateway, user_turn()).await.0, CAPABLE);

    for (judge, tier) in [(DECISION, EFFICIENT), (CHAT, CAPABLE)] {
        let mut written = String::new();
        // Taken before validation merges `upstreams` into `providers`: a file
        // may declare only one of the two.
        deployment.config(&composite(judge), &judges, KEY_ENV, |config| {
            written = toml::to_string(config)
                .unwrap()
                .replace("[providers]\n", "");
        });
        std::fs::write(&path, written).unwrap();
        let reloaded = shunt::reload::reload(&shared, Some(&path));
        std::fs::remove_file(&path).unwrap();
        reloaded.expect("the config reloads");

        assert_eq!(route(&gateway, user_turn()).await.0, tier, "{judge}");
    }

    assert_eq!(deployment.calls().await, 1);
    chat.verify().await;
}
