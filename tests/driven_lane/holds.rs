//! `capable_hold_turns` on `type = "composite"`, driven turn by turn: libsy
//! keeps the hold, so only a sequence through the gateway shows that the
//! configured count reaches both of the profiles the lane builds.
//!
//! Non-vacuity: pass `0` for `hold_turns` in `composite_stage` and all three
//! tests go red on the first held turn.

use reqwest::StatusCode;
use serde_json::{json, Value};
use wiremock::MockServer;

use super::judge_harness::driven::{
    captured_capability_reply, judge_reply_mock, lane_config, Entry, Judge, COMPOSITE_ROUTER,
};
use super::judge_harness::{
    can_bind_loopback, decisive_messages, env, start_gateway, tier_mock, undecided_messages,
    TestGateway, CAPABLE_UPSTREAM_MODEL, EFFICIENT_UPSTREAM_MODEL,
};
use super::{post, source, user_turn};

const CAPABLE: &str = "capable-alias";
const EFFICIENT: &str = "efficient-alias";

/// A clean write and nothing else: the scorer decides `efficient` on it.
fn clean_write() -> Value {
    json!([
        {"role": "assistant", "content": [{"type": "tool_use", "id": "w", "name": "Write"}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "w", "content": "ok"}]},
    ])
}

/// A tool continuation of [`user_turn`]: no new human turn, so no judge call.
fn continuation(messages: Value) -> Value {
    let mut turn = user_turn().as_array().unwrap().clone();
    turn.extend(messages.as_array().unwrap().iter().cloned());
    Value::Array(turn)
}

/// Sends `turns` in one session against a judge answering `p_solve`, with a
/// two-turn hold, and checks the tier and, where given, the source of each.
async fn assert_sequence(p_solve: f64, judge_calls: u64, turns: &[(Value, &str, Option<&str>)]) {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let capable = MockServer::start().await;
    let efficient = MockServer::start().await;
    let judge = MockServer::start().await;
    let served_by = |tier: &str| turns.iter().filter(|(_, model, _)| *model == tier).count() as u64;
    tier_mock(CAPABLE_UPSTREAM_MODEL, served_by(CAPABLE))
        .mount(&capable)
        .await;
    tier_mock(EFFICIENT_UPSTREAM_MODEL, served_by(EFFICIENT))
        .mount(&efficient)
        .await;
    judge_reply_mock(
        captured_capability_reply("upstream-judge-a", p_solve),
        judge_calls,
    )
    .mount(&judge)
    .await;
    // `[stage]` is the last table of the router, so the key lands in it.
    let router = format!("{COMPOSITE_ROUTER}capable_hold_turns = 2\n");
    let gateway: TestGateway = start_gateway(lane_config(
        &capable,
        &efficient,
        &[Judge::anthropic("judge-a", &judge)],
        Entry::Router(&router),
    ))
    .await;

    for (index, (messages, model, expected_source)) in turns.iter().enumerate() {
        let response = post(&gateway, messages.clone()).await;
        assert_eq!(response.status(), StatusCode::OK, "turn {index}");
        assert_eq!(
            response.headers()["x-gateway-routed-model"],
            *model,
            "turn {index} ({})",
            source(&response)
        );
        if let Some(expected) = expected_source {
            assert_eq!(source(&response), *expected, "turn {index}");
        }
    }

    capable.verify().await;
    efficient.verify().await;
    judge.verify().await;
}

/// The efficient profile: failures switch the session to `capable`, two turns
/// that would score `efficient` are held there, and the third is scored again.
#[tokio::test]
async fn a_composite_switch_to_capable_is_held_for_the_configured_turns() {
    assert_sequence(
        0.9,
        1,
        &[
            (user_turn(), EFFICIENT, None),
            (continuation(decisive_messages()), CAPABLE, Some("override")),
            (continuation(clean_write()), CAPABLE, Some("capable_hold")),
            (continuation(clean_write()), CAPABLE, Some("capable_hold")),
            (continuation(clean_write()), EFFICIENT, Some("dimensions")),
        ],
    )
    .await;
}

/// The capable profile, the other way: a clean write switches to `efficient`,
/// two failing turns are held there, and the third is scored again.
#[tokio::test]
async fn a_composite_switch_to_efficient_is_held_for_the_configured_turns() {
    assert_sequence(
        0.1,
        1,
        &[
            (user_turn(), CAPABLE, None),
            (continuation(clean_write()), EFFICIENT, Some("dimensions")),
            (
                continuation(decisive_messages()),
                EFFICIENT,
                Some("efficient_hold"),
            ),
            (
                continuation(decisive_messages()),
                EFFICIENT,
                Some("efficient_hold"),
            ),
            (continuation(decisive_messages()), CAPABLE, Some("override")),
        ],
    )
    .await;
}

/// A new human turn drops a hold that still has turns left: the judge is asked
/// again and its tier serves both that turn and the undecided one after it.
#[tokio::test]
async fn a_new_user_turn_clears_a_composite_hold() {
    assert_sequence(
        0.9,
        2,
        &[
            (user_turn(), EFFICIENT, None),
            (continuation(decisive_messages()), CAPABLE, Some("override")),
            (continuation(clean_write()), CAPABLE, Some("capable_hold")),
            (user_turn(), EFFICIENT, None),
            (continuation(undecided_messages()), EFFICIENT, None),
        ],
    )
    .await;
}
