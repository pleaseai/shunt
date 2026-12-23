//! `[escalation.deescalation]`, turn by turn over HTTP (issue #940): an
//! escalated session streams live until `strong_min_calls`, then its completed
//! strong turns are held and judged, and it returns to the weak tier on a
//! confirmed release or at the hard limit.

use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{json, Value};
use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};

use super::harness::{
    anthropic_json, anthropic_sse, anthropic_sse_truncated, escalation_router, gated_config,
    header, judge_text, messages_mock, post, sse_events, sse_reply, streamed_text, Tiers,
};
use super::judge_harness::{
    can_bind_loopback, client, env, start_gateway, TestGateway, CAPABLE_UPSTREAM_MODEL,
    CLIENT_TOKEN, EFFICIENT_UPSTREAM_MODEL, ROUTER_ID, SESSION,
};

const WEAK: &str = "efficient-alias";
const STRONG: &str = "capable-alias";

/// One turn: what the tiers and the judge answer, and what the client sees.
struct Turn {
    /// The judge's reply, or `None` when the judge must not be called.
    judge: Option<ResponseTemplate>,
    /// The strong tier's reply, when it is not a complete turn.
    strong: Option<ResponseTemplate>,
    status: StatusCode,
    tier: &'static str,
    source: &'static str,
}

fn turn(tier: &'static str, source: &'static str) -> Turn {
    Turn {
        judge: None,
        strong: None,
        status: StatusCode::OK,
        tier,
        source,
    }
}

impl Turn {
    fn judge(mut self, reply: ResponseTemplate) -> Self {
        self.judge = Some(reply);
        self
    }

    fn strong(mut self, reply: ResponseTemplate) -> Self {
        self.strong = Some(reply);
        self
    }

    fn weak_called(&self) -> bool {
        self.tier == WEAK || (self.source == "escalation_latch" && self.judge.is_some())
    }

    /// The tier the turn calls first, which is not always the one that serves.
    fn starts_on(&self) -> &'static str {
        if self.strong.is_some() || !self.weak_called() {
            STRONG
        } else {
            WEAK
        }
    }
}

/// The judge says the session needs the strong tier.
fn needs_strong() -> ResponseTemplate {
    judge_text(
        r#"{"escalate": true, "category": "repetition", "new_evidence": true, "reason": "stuck"}"#,
    )
}

/// The judge says the weak tier is enough.
fn weak_is_enough() -> ResponseTemplate {
    judge_text(super::DECLINE)
}

fn escalates() -> Turn {
    turn(STRONG, "escalation_latch").judge(needs_strong())
}

fn router(policy: &str) -> String {
    router_with("", policy)
}

/// [`router`] with extra `keys` on the router table itself.
fn router_with(keys: &str, policy: &str) -> String {
    format!(
        "{}{keys}\n[escalation]\nconfirmations = 1\n\n[escalation.deescalation]\n{policy}",
        escalation_router(WEAK)
    )
}

/// A tier's `count_tokens` answer, which names the tier.
fn count_tokens_mock(tier: &str) -> Mock {
    Mock::given(path("/v1/messages/count_tokens"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"input_tokens": tier.len()})))
}

/// The tier a `count_tokens` probe on the session resolves to.
async fn probed_tier(gateway: &TestGateway) -> &'static str {
    let response = client()
        .post(format!("{}/v1/messages/count_tokens", gateway.base_url))
        .header("content-type", "application/json")
        .header("x-shunt-token", CLIENT_TOKEN)
        .header("x-claude-code-session-id", SESSION)
        .body(
            json!({"model": ROUTER_ID, "messages": [{"role": "user", "content": "hi"}]})
                .to_string(),
        )
        .send()
        .await
        .unwrap();
    let counted: Value = response.json().await.unwrap();
    [WEAK, STRONG]
        .into_iter()
        .find(|tier| counted["input_tokens"] == tier.len())
        .expect("a tier answered the probe")
}

/// Sends `turns` in one session and checks each answer, that no tier and no
/// judge was called more or less often than the turns say, and that a probe
/// sent before each turn names the tier that turn then starts on.
async fn assert_turns(router: &str, stream: bool, turns: Vec<Turn>) {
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
    let complete = |model: &str, text: &str| {
        if stream {
            sse_reply(anthropic_sse(model, text))
        } else {
            anthropic_json(model, text)
        }
    };
    let weak_calls = turns.iter().filter(|turn| turn.weak_called()).count() as u64;
    messages_mock(
        complete(EFFICIENT_UPSTREAM_MODEL, "WEAK-ANSWER"),
        weak_calls,
    )
    .mount(&efficient)
    .await;
    count_tokens_mock(WEAK).mount(&efficient).await;
    count_tokens_mock(STRONG).mount(&strong).await;
    for turn in &turns {
        if turn.tier == STRONG || turn.strong.is_some() {
            let reply = turn
                .strong
                .clone()
                .unwrap_or_else(|| complete(CAPABLE_UPSTREAM_MODEL, "STRONG"));
            messages_mock(reply, 1)
                .up_to_n_times(1)
                .mount(&strong)
                .await;
        }
        if let Some(reply) = &turn.judge {
            messages_mock(reply.clone(), 1)
                .up_to_n_times(1)
                .mount(&judge)
                .await;
        }
    }
    let judge_calls = turns.iter().filter(|turn| turn.judge.is_some()).count();
    let tiers = Tiers::of(&strong, &efficient, &responses, judge.uri());
    let gateway = start_gateway(gated_config(&tiers, router)).await;

    for (index, turn) in turns.iter().enumerate() {
        let at = format!("turn {}, stream={stream}", index + 1);
        let probed = probed_tier(&gateway).await;
        assert_eq!(probed, turn.starts_on(), "the probe before {at}");
        let response = post(&gateway, stream).await;
        assert_eq!(response.status(), turn.status, "{at}");
        assert_eq!(
            header(&response, "x-gateway-route-source"),
            turn.source,
            "{at}"
        );
        assert_eq!(
            header(&response, "x-gateway-routed-model"),
            turn.tier,
            "{at}"
        );
        let body = response.text().await.unwrap();
        if turn.status != StatusCode::OK {
            continue;
        }
        let text = if stream {
            streamed_text(&sse_events(&body))
        } else {
            let message: Value = serde_json::from_str(&body).expect("one JSON message");
            message["content"][0]["text"].as_str().unwrap().to_string()
        };
        let expected = if turn.tier == STRONG {
            "STRONG"
        } else {
            "WEAK-ANSWER"
        };
        assert_eq!(text, expected, "{at}");
    }

    strong.verify().await;
    efficient.verify().await;
    let judged = judge.received_requests().await.unwrap().len();
    assert_eq!(judged, judge_calls, "judge calls, stream={stream}");
}

/// The whole cycle: escalate, stream live, hold and judge, restart the release
/// streak on a `retain`, release on two in a row, and escalate again.
///
/// Non-vacuity: build libsy's settings with `deescalation: None` and turn 3
/// goes red; drop the strong-turn arm of `read_evidence` and it does too.
#[tokio::test]
async fn a_confirmed_release_returns_the_session_which_can_escalate_again() {
    for stream in [true, false] {
        assert_turns(
            &router("strong_min_calls = 3\nconfirmations = 2\n"),
            stream,
            vec![
                escalates(),
                turn(STRONG, "escalation_latch"),
                turn(STRONG, "escalation_strong").judge(weak_is_enough()),
                turn(STRONG, "escalation_strong").judge(needs_strong()),
                turn(STRONG, "escalation_strong").judge(weak_is_enough()),
                turn(STRONG, "escalation_strong").judge(weak_is_enough()),
                turn(WEAK, "escalation_weak").judge(weak_is_enough()),
                escalates(),
            ],
        )
        .await;
    }
}

/// The hard limit returns the session without a release verdict, and the
/// cooldown turns after it are not judged.
#[tokio::test]
async fn the_hard_limit_returns_the_session_and_the_cooldown_is_not_judged() {
    for stream in [true, false] {
        assert_turns(
            &router(
                "strong_min_calls = 2\nstrong_max_calls = 3\nconfirmations = 1\nweak_cooldown_calls = 2\n",
            ),
            stream,
            vec![
                escalates(),
                turn(STRONG, "escalation_strong").judge(needs_strong()),
                turn(STRONG, "escalation_strong").judge(needs_strong()),
                turn(WEAK, "escalation_weak"),
                turn(WEAK, "escalation_weak"),
                escalates(),
            ],
        )
        .await;
    }
}

/// A held strong turn cut before its terminal marker reaches the client as the
/// weak answer alone, keeps the session strong, and is not counted: turn 3 is
/// still inside a limit of two strong turns, and turn 4 is not.
#[tokio::test]
async fn a_cut_strong_turn_serves_only_the_weak_answer_and_is_not_counted() {
    assert_turns(
        &router("strong_min_calls = 2\nstrong_max_calls = 2\nconfirmations = 1\n"),
        true,
        vec![
            escalates(),
            turn(WEAK, "escalation_fallback").strong(sse_reply(anthropic_sse_truncated(
                CAPABLE_UPSTREAM_MODEL,
                "STRONG",
            ))),
            turn(STRONG, "escalation_strong").judge(needs_strong()),
            turn(WEAK, "escalation_weak").judge(weak_is_enough()),
        ],
    )
    .await;
}

/// An upstream refusal of a held strong turn is relayed, and the headers name
/// the target that refused it.
///
/// Non-vacuity: answer `refuse` with the entry's fail-open target and the
/// routed model goes red on the weak alias.
#[tokio::test]
async fn an_upstream_error_on_a_held_strong_turn_names_the_strong_target() {
    let refusal = ResponseTemplate::new(400).set_body_json(json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": "unsupported value"},
    }));
    let mut refused = turn(STRONG, "gated_error").strong(refusal);
    refused.status = StatusCode::BAD_REQUEST;
    assert_turns(
        &router("strong_min_calls = 2\nconfirmations = 1\n"),
        false,
        vec![
            escalates(),
            refused,
            turn(STRONG, "escalation_strong").judge(needs_strong()),
        ],
    )
    .await;
}

/// A strong turn whose judge fails, times out, or answers without a verdict is
/// served whole. It is counted — turn 5 is the fifth and last strong turn — and
/// it restarts the release streak: turns 2 and 4 are not two in a row.
///
/// Non-vacuity: answer the strong turn's judge with `judge_call` and the first
/// two failures go red on turn 3's tier.
#[tokio::test]
async fn a_strong_turn_whose_judge_fails_is_served_counted_and_restarts_the_streak() {
    let failures = [
        ("refused", ResponseTemplate::new(400)),
        ("late", weak_is_enough().set_delay(Duration::from_secs(1))),
        ("unusable", judge_text("no idea")),
    ];
    for (name, failure) in failures {
        eprintln!("judge reply: {name}");
        for stream in [true, false] {
            assert_turns(
                &router("strong_min_calls = 2\nstrong_max_calls = 5\nconfirmations = 2\n"),
                stream,
                vec![
                    escalates(),
                    turn(STRONG, "escalation_strong").judge(weak_is_enough()),
                    turn(STRONG, "classifier_fail_open").judge(failure.clone()),
                    turn(STRONG, "escalation_strong").judge(weak_is_enough()),
                    turn(STRONG, "classifier_fail_open").judge(failure.clone()),
                    turn(WEAK, "escalation_weak").judge(weak_is_enough()),
                ],
            )
            .await;
        }
    }
}

/// With the judge allowance spent, a strong turn that is due for judging calls
/// the strong tier once and streams live, and the hard limit still returns the
/// session. A cut strong reply shows the turn is live: its partial text reaches
/// the client, where a held turn would have been replaced by the weak answer.
///
/// Non-vacuity: hold the turn anyway (`FirstCall::StrongHeld`) and turn 2 goes
/// red on its source.
#[tokio::test]
async fn a_spent_allowance_streams_strong_turns_live_until_the_hard_limit() {
    let cut = || sse_reply(anthropic_sse_truncated(CAPABLE_UPSTREAM_MODEL, "STRONG"));
    assert_turns(
        &router_with(
            "max_judge_calls = 1\n",
            "strong_min_calls = 2\nstrong_max_calls = 3\nconfirmations = 1\n",
        ),
        true,
        vec![
            escalates(),
            turn(STRONG, "escalation_latch").strong(cut()),
            turn(STRONG, "escalation_latch"),
            turn(WEAK, "classifier_fail_open"),
        ],
    )
    .await;
}
