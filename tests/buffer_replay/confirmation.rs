//! `confirmations = 2` on `mode = "escalation"`, verdict by verdict: only two
//! consecutive escalate verdicts of one category, each with new evidence, move
//! the session to the strong tier.

use reqwest::StatusCode;
use wiremock::MockServer;

use super::harness::{
    anthropic_json, escalation_router, gated_config, header, judge_text, messages_mock, post,
    post_as, Tiers,
};
use super::judge_harness::{
    can_bind_loopback, env, start_gateway, CAPABLE_UPSTREAM_MODEL, EFFICIENT_UPSTREAM_MODEL,
    SESSION,
};

const WEAK: &str = "efficient-alias";
const STRONG: &str = "capable-alias";

fn escalate(category: &str, new_evidence: bool) -> String {
    format!(
        r#"{{"escalate": true, "category": "{category}", "new_evidence": {new_evidence}, "reason": "stuck"}}"#
    )
}

/// Sends one turn per entry in one session, answering each judge call with
/// the entry's verdict, and checks which tier served the turn.
async fn assert_verdicts(turns: &[(String, &str)]) {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let (strong, efficient, responses, judge) = (
        MockServer::start().await,
        MockServer::start().await,
        MockServer::start().await,
        MockServer::start().await,
    );
    let strong_turns = turns.iter().filter(|(_, tier)| *tier == STRONG).count() as u64;
    messages_mock(
        anthropic_json(CAPABLE_UPSTREAM_MODEL, "STRONG"),
        strong_turns,
    )
    .mount(&strong)
    .await;
    // The weak tier runs first on every judged turn, the escalating one included.
    messages_mock(
        anthropic_json(EFFICIENT_UPSTREAM_MODEL, "WEAK-ANSWER"),
        turns.len() as u64,
    )
    .mount(&efficient)
    .await;
    for (verdict, _) in turns {
        messages_mock(judge_text(verdict), 1)
            .up_to_n_times(1)
            .mount(&judge)
            .await;
    }
    let tiers = Tiers::of(&strong, &efficient, &responses, judge.uri());
    let router = format!(
        "{}\n[escalation]\nconfirmations = 2\n",
        escalation_router(WEAK)
    );
    let gateway = start_gateway(gated_config(&tiers, &router)).await;

    for (index, (_, tier)) in turns.iter().enumerate() {
        let response = post(&gateway, false).await;
        assert_eq!(response.status(), StatusCode::OK, "turn {index}");
        assert_eq!(
            header(&response, "x-gateway-routed-model"),
            *tier,
            "turn {index}"
        );
    }

    strong.verify().await;
    efficient.verify().await;
    judge.verify().await;
}

/// Non-vacuity: with `confirmations = 1` the first turn escalates and goes red.
#[tokio::test]
async fn a_category_change_restarts_the_confirmation_streak() {
    assert_verdicts(&[
        (escalate("repetition", true), WEAK),
        (escalate("drift", true), WEAK),
        (escalate("drift", true), STRONG),
    ])
    .await;
}

#[tokio::test]
async fn an_escalate_verdict_without_new_evidence_resets_the_confirmation_streak() {
    assert_verdicts(&[
        (escalate("repetition", true), WEAK),
        (escalate("repetition", false), WEAK),
        (escalate("repetition", true), WEAK),
        (escalate("repetition", true), STRONG),
    ])
    .await;
}

/// A delegated child is served by the latch its parent set, and leaves it in
/// place for the parent's next turn.
///
/// Non-vacuity: keep the agent id in the metadata `drive_gated` hands libsy and
/// the child runs its own weak turn and judge call.
#[tokio::test]
async fn a_delegated_child_shares_its_parents_latch() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let (strong, efficient, responses, judge) = (
        MockServer::start().await,
        MockServer::start().await,
        MockServer::start().await,
        MockServer::start().await,
    );
    messages_mock(anthropic_json(CAPABLE_UPSTREAM_MODEL, "STRONG"), 3)
        .mount(&strong)
        .await;
    messages_mock(anthropic_json(EFFICIENT_UPSTREAM_MODEL, "WEAK-ANSWER"), 1)
        .mount(&efficient)
        .await;
    messages_mock(judge_text(&escalate("repetition", true)), 1)
        .mount(&judge)
        .await;
    let tiers = Tiers::of(&strong, &efficient, &responses, judge.uri());
    let router = format!(
        "{}\n[escalation]\nconfirmations = 1\n",
        escalation_router(WEAK)
    );
    let gateway = start_gateway(gated_config(&tiers, &router)).await;

    for agent in [None, Some("agent-1"), None] {
        let response = post_as(&gateway, false, Some(SESSION), agent).await;
        assert_eq!(response.status(), StatusCode::OK, "{agent:?}");
        assert_eq!(
            header(&response, "x-gateway-route-source"),
            "escalation_latch",
            "{agent:?}"
        );
    }

    strong.verify().await;
    efficient.verify().await;
    judge.verify().await;
}
