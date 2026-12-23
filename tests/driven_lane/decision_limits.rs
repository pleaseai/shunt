//! The entry's judge limits on a decision call, and the route the call takes
//! to the service.

use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{json, Value};
use shunt::config::{
    CapabilityClassifierConfig, ClassifyTrigger, Config, LlmClassifierConfig, RouterConfig,
};
use wiremock::{matchers::any, Mock, MockServer};

use crate::common::log_capture::set_default_buffered;
use crate::decision_judge::{answer, assert_routed, choice, turn_of, Deployment, KEY, KEY_ENV};
use crate::judge_harness::driven::only_request_body;
use crate::judge_harness::{
    can_bind_loopback, env, stall_mock, tier_reply, Stall, TestGateway, CLIENT_TOKEN,
    EFFICIENT_UPSTREAM_MODEL, ROUTER_ID,
};
use crate::judge_options::{image, image_turn, FIRST, SECOND};
use crate::user_turn;

fn classifier(config: &mut Config) -> &mut CapabilityClassifierConfig {
    match &mut config.models[0].router {
        Some(RouterConfig::LlmClassifier(LlmClassifierConfig::Capability(capability))) => {
            capability
        }
        other => panic!("not a capability classifier: {other:?}"),
    }
}

/// One turn, held to `outcome` in the judge metrics. The deadline is far under
/// the outer drive deadline, so only the call's own limit can meet it.
async fn turn_counted_as(gateway: &TestGateway, outcome: &str, tier: &str, source: &str) {
    messages_counted_as(gateway, user_turn(), outcome, tier, source).await;
}

async fn messages_counted_as(
    gateway: &TestGateway,
    messages: Value,
    outcome: &str,
    tier: &str,
    source: &str,
) {
    let (guard, logs) = set_default_buffered();
    let response = tokio::time::timeout(Duration::from_secs(10), turn_of(gateway, messages))
        .await
        .unwrap_or_else(|_| panic!("{outcome}: the call's own limit did not end it"));
    drop(guard);

    assert_routed(&response, tier, source, outcome);
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains(&format!("outcome=\"{outcome}\"")),
        "{outcome}: {logs}"
    );
}

/// AC-008, with the service silent before its headers and after them.
#[tokio::test]
async fn a_stalled_service_serves_the_fallback_after_the_judge_timeout() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    let silent = Deployment::new(
        answer(choice("efficient", json!({"capable": 0.0}))).set_delay(Duration::from_secs(60)),
    )
    .await;
    let (stalled_url, closed) = stall_mock(Stall::AfterHeaders).await;

    for endpoint in [None, Some(format!("{stalled_url}/v1/decisions"))] {
        let gateway = silent
            .gateway_with(KEY_ENV, "", |config| {
                if let Some(endpoint) = endpoint {
                    config.decision_models.get_mut("decide").unwrap().endpoint = endpoint;
                }
                let classifier = classifier(config);
                classifier.judge_timeout_ms = 500;
                // Pushes the outer drive deadline past the test's own.
                classifier.max_judge_calls = 100;
            })
            .await;

        turn_counted_as(&gateway, "timeout", "capable-alias", "classifier_fail_open").await;
    }

    assert_eq!(silent.calls().await, 1);
    tokio::time::timeout(Duration::from_secs(5), closed)
        .await
        .expect("the stalled call is cancelled")
        .unwrap();
}

#[tokio::test]
async fn a_reply_over_the_byte_limit_serves_the_fallback() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let mut route = choice("efficient", json!({"capable": 0.0}));
    route["padding"] = json!("x".repeat(2048));
    let deployment = Deployment::new(answer(route)).await;

    // The same reply routes the turn when it fits, so the limit is what stops it.
    for (limit, outcome, tier, source) in [
        (65_536, "decided", "efficient-alias", "llm-classifier"),
        (1024, "oversized", "capable-alias", "classifier_fail_open"),
    ] {
        let gateway = deployment
            .gateway_with(KEY_ENV, "", |config| {
                classifier(config).judge_max_response_bytes = limit;
            })
            .await;

        turn_counted_as(&gateway, outcome, tier, source).await;
    }
}

/// AC-012.
#[tokio::test]
async fn a_spent_judge_budget_makes_no_decision_call() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let deployment = Deployment::new(answer(choice("efficient", json!({"capable": 0.0})))).await;
    let gateway = deployment
        .gateway_with(KEY_ENV, "", |config| {
            let classifier = classifier(config);
            classifier.classify_trigger = ClassifyTrigger::EveryRequest;
            classifier.max_judge_calls = 1;
        })
        .await;

    turn_counted_as(&gateway, "decided", "efficient-alias", "llm-classifier").await;
    turn_counted_as(
        &gateway,
        "budget_exhausted",
        "capable-alias",
        "classifier_fail_open",
    )
    .await;
    assert_eq!(deployment.calls().await, 1);
}

/// At `0` the service reads a placeholder and the answering model gets the
/// image; over a positive limit the service is not called.
#[tokio::test]
async fn the_image_limit_applies_to_a_decision_call() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    let efficient = || answer(choice("efficient", json!({"capable": 0.0})));
    let limited = |limit| move |config: &mut Config| classifier(config).judge_max_images = limit;

    let withheld = Deployment::new(efficient()).await;
    let gateway = withheld.gateway_with(KEY_ENV, "", limited(Some(0))).await;
    messages_counted_as(
        &gateway,
        image_turn(&[FIRST]),
        "decided",
        "efficient-alias",
        "llm-classifier",
    )
    .await;
    let asked = only_request_body(&withheld.service).await.to_string();
    assert!(asked.contains("[image omitted]"), "{asked}");
    assert!(!asked.contains(FIRST), "{asked}");
    let answered = only_request_body(&withheld.efficient).await.to_string();
    assert!(answered.contains(FIRST), "{answered}");

    let over = Deployment::new(efficient()).await;
    let gateway = over.gateway_with(KEY_ENV, "", limited(Some(1))).await;
    messages_counted_as(
        &gateway,
        image_turn(&[FIRST, SECOND]),
        "input_rejected",
        "capable-alias",
        "classifier_fail_open",
    )
    .await;
    assert_eq!(over.calls().await, 0);
    let answered = only_request_body(&over.capable).await.to_string();
    assert!(
        answered.contains(FIRST) && answered.contains(SECOND),
        "{answered}"
    );

    // Two images inside a tool result are sent and do not count beside a direct one.
    let nested = Deployment::new(efficient()).await;
    let gateway = nested.gateway_with(KEY_ENV, "", limited(Some(1))).await;
    let messages = json!([
        {"role": "user", "content": "read the screenshots"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "a", "name": "Read", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "a", "content": [image(FIRST), image(SECOND)]},
            {"type": "text", "text": "compare them with this one"},
            image("ZGlyZWN0")]},
    ]);
    messages_counted_as(
        &gateway,
        messages,
        "decided",
        "efficient-alias",
        "llm-classifier",
    )
    .await;
    let asked = only_request_body(&nested.service).await.to_string();
    assert!(asked.contains(FIRST) && asked.contains(SECOND), "{asked}");
}

/// The host's `HTTP_PROXY` still applies to the tiers, which shows it is in
/// force while the loopback decision call goes straight to the service.
#[tokio::test]
async fn a_loopback_service_is_called_without_the_host_proxy() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let deployment = Deployment::new(answer(choice("efficient", json!({"capable": 0.0})))).await;
    let proxy = MockServer::start().await;
    Mock::given(any())
        .respond_with(tier_reply(EFFICIENT_UPSTREAM_MODEL))
        .mount(&proxy)
        .await;
    for name in [
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        vars.unset(name);
    }
    vars.set("HTTP_PROXY", proxy.uri());
    let gateway = deployment.gateway(KEY_ENV, "").await;

    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/v1/messages", gateway.base_url))
        .header("content-type", "application/json")
        .header("x-shunt-token", CLIENT_TOKEN)
        .body(json!({"model": ROUTER_ID, "max_tokens": 16, "messages": user_turn()}).to_string())
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let proxied = proxy.received_requests().await.unwrap();
    assert!(!proxied.is_empty(), "the tier call takes the proxy");
    for request in &proxied {
        assert_ne!(request.url.path(), "/v1/decisions", "the call was proxied");
    }
    assert_eq!(deployment.calls().await, 1);
    assert_routed(&response, "efficient-alias", "llm-classifier", "proxy");
}
