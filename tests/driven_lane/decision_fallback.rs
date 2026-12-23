//! The turns a decision model does not decide: an unusable reply, a redirect,
//! an unusable key, and an unauthenticated caller.

use reqwest::StatusCode;
use serde_json::json;
use shunt::config::{AuthMode, UpstreamAuth};
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

use crate::common::log_capture::set_default_buffered;
use crate::decision_judge::{answer, assert_routed, choice, turn, Deployment, KEY, KEY_ENV};
use crate::judge_harness::{can_bind_loopback, env, post_to, CLIENT_TOKEN};
use crate::user_turn;

/// AC-009 and AC-010, with the label each failure is counted under.
#[tokio::test]
async fn an_unusable_reply_serves_the_fallback_under_its_own_label() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let error_status =
        ResponseTemplate::new(500).set_body_string(format!("rejected the key {KEY}"));
    let cases = [
        ("error status", error_status, "upstream_error"),
        (
            "refusal",
            answer(json!({"type": "refusal"})),
            "invalid_reply",
        ),
        (
            "missing probability",
            answer(choice("capable", json!({"efficient": 0.1}))),
            "invalid_reply",
        ),
        (
            "probability out of range",
            answer(choice("capable", json!({"capable": 1.5}))),
            "invalid_reply",
        ),
        (
            "undeclared choice",
            answer(choice("neither", json!({"capable": 0.1}))),
            "invalid_reply",
        ),
        (
            "wrong answer key",
            ResponseTemplate::new(200)
                .set_body_json(json!({"answers": {"other": {"type": "refusal"}}})),
            "invalid_reply",
        ),
        (
            "wrong answer type",
            answer(json!({"type": "noul", "noul": 0.1})),
            "invalid_reply",
        ),
        (
            "not JSON",
            ResponseTemplate::new(200).set_body_string("<html>"),
            "invalid_reply",
        ),
    ];

    for (case, reply, label) in cases {
        let deployment = Deployment::new(reply).await;
        let gateway = deployment.gateway(KEY_ENV, "").await;
        let (guard, logs) = set_default_buffered();

        let response = turn(&gateway).await;
        drop(guard);

        assert_routed(&response, "capable-alias", "classifier_fail_open", case);
        assert_eq!(deployment.calls().await, 1, "{case}: one attempt");
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains(&format!("outcome=\"{label}\"")),
            "{case}: {logs}"
        );
        assert!(!logs.contains(KEY), "{case}: the key was logged");
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let elsewhere = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(answer(choice("efficient", json!({"capable": 0.0}))))
        .mount(&elsewhere)
        .await;

    for status in [302, 307] {
        let deployment = Deployment::new(
            ResponseTemplate::new(status).insert_header("location", elsewhere.uri().as_str()),
        )
        .await;
        let gateway = deployment.gateway(KEY_ENV, "").await;

        let response = turn(&gateway).await;

        let case = status.to_string();
        assert_routed(&response, "capable-alias", "classifier_fail_open", &case);
        assert_eq!(deployment.calls().await, 1, "{case}");
        assert!(
            elsewhere.received_requests().await.unwrap().is_empty(),
            "{case}: the redirect target was called"
        );
    }
}

/// A variable that is unset, blank, or not a header value makes no request.
/// `OPENAI_API_KEY` is the name the provider key lookup would answer from the
/// stored Codex login instead.
#[tokio::test]
async fn an_unusable_key_makes_no_call_and_borrows_no_stored_credential() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    let login = std::env::temp_dir().join(format!(
        "shunt-decision-codex-auth-{}.json",
        std::process::id()
    ));
    std::fs::write(
        &login,
        r#"{"auth_mode":"apikey","OPENAI_API_KEY":"stored-codex-key"}"#,
    )
    .unwrap();
    vars.set("CODEX_AUTH_FILE", &login);

    for (name, value) in [
        ("OPENAI_API_KEY", None),
        (KEY_ENV, None),
        (KEY_ENV, Some("  ")),
        (KEY_ENV, Some("two\nlines")),
    ] {
        match value {
            Some(value) => vars.set(name, value),
            None => vars.unset(name),
        };
        let deployment =
            Deployment::new(answer(choice("efficient", json!({"capable": 0.0})))).await;
        let gateway = deployment.gateway(name, "").await;
        let (guard, logs) = set_default_buffered();

        let response = turn(&gateway).await;
        drop(guard);

        let case = format!("{name}={value:?}");
        assert_routed(&response, "capable-alias", "classifier_fail_open", &case);
        assert_eq!(deployment.calls().await, 0, "{case}");
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains(r#"outcome="upstream_error""#),
            "{case}: {logs}"
        );
    }
    std::fs::remove_file(login).unwrap();
}

/// Both tiers pass the caller's credential through, so only the decision judge
/// makes this entry demand gateway authentication.
#[tokio::test]
async fn only_an_authenticated_turn_reaches_the_service() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let deployment = Deployment::new(answer(choice("efficient", json!({"capable": 0.0})))).await;
    let gateway = deployment
        .gateway_with(KEY_ENV, "", |config| {
            config.upstreams[0].auth = Some(UpstreamAuth::Shorthand(AuthMode::Passthrough));
        })
        .await;

    let refused = post_to(&gateway, "/v1/messages", user_turn(), None).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    for token in [None, Some(CLIENT_TOKEN)] {
        post_to(&gateway, "/v1/messages/count_tokens", user_turn(), token).await;
    }
    assert_eq!(deployment.calls().await, 0);

    let admitted = turn(&gateway).await;
    assert_routed(
        &admitted,
        "efficient-alias",
        "llm-classifier",
        "authenticated",
    );
    assert_eq!(deployment.calls().await, 1);
}
