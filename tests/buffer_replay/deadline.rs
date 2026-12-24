//! A turn queued behind a held one has less of its drive deadline left than its
//! judge call may take (issue #948). Its completed answer is still served.
//!
//! The clock is paused, so the upstreams are served on the test's own runtime:
//! their delays then run on the same clock as the gateway's deadlines. The test
//! steps that clock itself ([`run_until`]): left alone, tokio jumps to the next
//! deadline whenever the runtime idles, a loopback socket still in flight or not.
//!
//! With `gated_max_duration_ms = 10000`, `judge_timeout_ms = 2000` and two judge
//! calls, a drive may run 15 s. The first turn holds the session for 11 s (9 s
//! of its model call, 2 s of its stalled judge), and the second's model call
//! takes 2.5 s more, which leaves less than one judge deadline.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use axum::{response::IntoResponse, routing::post as on_post, Json, Router};
use reqwest::StatusCode;
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use super::harness::{gated_config, header, post, Tiers};
use super::judge_harness::{can_bind_loopback, env, start_gateway, TestGateway};
use crate::common::log_capture::set_default_buffered;

const ROUTER: &str = r#"
type = "llm_classifier"
mode = "escalation"
classifier_target = "judge-alias"
strong_target = "capable-alias"
weak_target = "efficient-alias"
gated_max_duration_ms = 10000
judge_timeout_ms = 2000
"#;

/// One call's answer: its text after a delay in milliseconds, or never.
type Reply = Option<(u64, &'static str)>;

/// A judge reply that moves the session to the strong tier.
const ESCALATE: &str =
    r#"{"escalate": true, "category": "repetition", "new_evidence": true, "reason": "stuck"}"#;

/// Appended to [`ROUTER`]: the third strong turn is the last one, and three judge
/// calls make the drive 17 s.
const RETURN_POLICY: &str = r#"
max_judge_calls = 3

[escalation]
confirmations = 1

[escalation.deescalation]
strong_min_calls = 2
strong_max_calls = 3
confirmations = 1
"#;

/// An Anthropic upstream that answers its calls with `replies`, in order.
async fn upstream(replies: &'static [Reply]) -> (String, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let app = Router::new().route(
        "/v1/messages",
        on_post(move || {
            let call = counted.fetch_add(1, Ordering::SeqCst);
            async move {
                let Some((delay, text)) = replies[call] else {
                    return std::future::pending().await;
                };
                tokio::time::sleep(Duration::from_millis(delay)).await;
                Json(json!({
                    "id": "msg_1",
                    "type": "message",
                    "role": "assistant",
                    "model": "upstream",
                    "content": [{"type": "text", "text": text}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 1, "output_tokens": 1},
                }))
                .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

/// Lets the runtime deliver what the sockets hold, with the clock standing still
/// unless `step` moves it, until `done`.
async fn wait(step: Duration, done: impl Fn() -> bool) {
    for _ in 0..2000 {
        // Real time for the sockets, then the runtime's turns to read them. The
        // task stays ready throughout, so tokio never advances the clock itself.
        std::thread::sleep(Duration::from_millis(1));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        if done() {
            return;
        }
        tokio::time::advance(step).await;
    }
    panic!("the gateway did not get there");
}

/// Runs the test's clock in 100 ms steps until `done`.
async fn run_until(done: impl Fn() -> bool) {
    wait(Duration::from_millis(100), done).await;
}

fn send(gateway: &Arc<TestGateway>) -> JoinHandle<reqwest::Response> {
    let gateway = Arc::clone(gateway);
    tokio::spawn(async move { post(&gateway, false).await })
}

/// Sends a turn that takes the session first, then a second one behind it, and
/// returns the second's answer. `held_calls` is how many calls `held` will have
/// seen once the first turn's model call is in flight.
async fn queued_turn(
    gateway: &Arc<TestGateway>,
    logs: &Mutex<Vec<u8>>,
    held: &AtomicUsize,
    held_calls: usize,
) -> reqwest::Response {
    let admitted = || {
        String::from_utf8_lossy(&logs.lock().unwrap())
            .matches("inbound client authenticated for route chain")
            .count()
    };
    let before = admitted();
    let first = send(gateway);
    wait(Duration::ZERO, || held.load(Ordering::SeqCst) == held_calls).await;
    let second = send(gateway);
    // Admitted, so its drive deadline is running and it is behind the first.
    wait(Duration::ZERO, || admitted() == before + 2).await;
    run_until(|| second.is_finished()).await;
    assert_eq!(
        first.await.unwrap().status(),
        StatusCode::OK,
        "the turn ahead"
    );
    second.await.unwrap()
}

/// One turn with nothing ahead of it.
async fn turn(gateway: &Arc<TestGateway>) -> reqwest::Response {
    let sent = send(gateway);
    run_until(|| sent.is_finished()).await;
    sent.await.unwrap()
}

async fn served_text(response: reqwest::Response) -> String {
    let message: Value = response.json().await.expect("one JSON message");
    message["content"][0]["text"].as_str().unwrap().to_string()
}

#[tokio::test(start_paused = true)]
async fn a_queued_turn_whose_deadline_ends_in_the_judge_is_served() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let (guard, logs) = set_default_buffered();
    let (weak, weak_calls) = upstream(&[Some((9000, "FIRST")), Some((2500, "SECOND"))]).await;
    let (judge, _) = upstream(&[None, None]).await;
    let (unused, strong_calls) = upstream(&[]).await;
    let tiers = Tiers {
        strong: unused.clone(),
        weak,
        responses: unused,
        judge,
    };
    let gateway = Arc::new(
        start_gateway(gated_config(
            &tiers,
            &format!("{ROUTER}max_judge_calls = 2\n"),
        ))
        .await,
    );

    let response = queued_turn(&gateway, &logs, &weak_calls, 1).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "x-gateway-route-source"),
        "classifier_fail_open"
    );
    assert_eq!(
        header(&response, "x-gateway-routed-model"),
        "efficient-alias"
    );
    assert_eq!(served_text(response).await, "SECOND");
    assert_eq!(strong_calls.load(Ordering::SeqCst), 0);
    drop(guard);
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert_eq!(logs.matches(r#"outcome="timeout""#).count(), 2, "{logs}");
}

/// A held strong turn is served the same way, and libsy still counts it: it is
/// the third and last strong turn, so the next one starts on the weak tier.
#[tokio::test(start_paused = true)]
async fn a_queued_strong_turn_is_served_and_counted() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let (_guard, logs) = set_default_buffered();
    let (weak, weak_calls) = upstream(&[Some((0, "WEAK")), Some((0, "AFTER"))]).await;
    let (strong, strong_calls) = upstream(&[
        Some((0, "ESCALATED")),
        Some((9500, "FIRST")),
        Some((4000, "SECOND")),
    ])
    .await;
    let (judge, _) = upstream(&[Some((0, ESCALATE)), None, None, None]).await;
    let tiers = Tiers {
        strong,
        weak,
        responses: judge.clone(),
        judge,
    };
    let router = format!("{ROUTER}{RETURN_POLICY}");
    let gateway = Arc::new(start_gateway(gated_config(&tiers, &router)).await);
    assert_eq!(turn(&gateway).await.status(), StatusCode::OK);
    assert_eq!(
        weak_calls.load(Ordering::SeqCst),
        1,
        "judged, then escalated"
    );

    let response = queued_turn(&gateway, &logs, &strong_calls, 2).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "x-gateway-route-source"),
        "classifier_fail_open"
    );
    assert_eq!(header(&response, "x-gateway-routed-model"), "capable-alias");
    assert_eq!(served_text(response).await, "SECOND");
    let after = turn(&gateway).await;
    assert_eq!(header(&after, "x-gateway-routed-model"), "efficient-alias");
    assert_eq!(served_text(after).await, "AFTER");
}
