//! `unmatched_steps` and `judge_max_images` (issue #942) — split out of
//! `tests/driven_lane.rs` only to keep each file under the repo's 500-line
//! ceiling. The module doc there covers every file of this binary.
//!
//! Non-vacuity: drop either key from `routing::driven::build` and its test
//! here goes red on the served model or the judge's body; label an
//! `InvalidRequest` drive `invalid_reply` again and
//! `a_turn_over_the_image_limit_is_recorded_as_input_rejected` goes red.

use serde_json::{json, Value};
use wiremock::{MockServer, ResponseTemplate};

use super::judge_harness::driven::{
    captured_capability_reply, captured_custom_reply, judge_reply_mock, lane_config,
    unmatched_capability_reply, Entry, Judge, CAPABILITY_ROUTER, CAPABILITY_ROUTER_NEW_SESSION,
    CLASSIFIER_OVERLAY, CUSTOM_ROUTER,
};
use super::judge_harness::{
    can_bind_loopback, env, start_gateway, tier_mock, TestGateway, CAPABLE_UPSTREAM_MODEL,
    EFFICIENT_UPSTREAM_MODEL, SESSION,
};
use super::{common, post, post_with, source, user_turn};

/// One gateway over the three upstreams, asserted on by what each received.
struct Lane {
    capable: MockServer,
    efficient: MockServer,
    judge: MockServer,
    gateway: TestGateway,
}

impl Lane {
    async fn start(entry: Entry<'_>, verdict: ResponseTemplate, judge_calls: u64) -> Self {
        let capable = MockServer::start().await;
        let efficient = MockServer::start().await;
        let judge = MockServer::start().await;
        tier_mock(CAPABLE_UPSTREAM_MODEL, 0)
            .expect(0..)
            .mount(&capable)
            .await;
        tier_mock(EFFICIENT_UPSTREAM_MODEL, 0)
            .expect(0..)
            .mount(&efficient)
            .await;
        judge_reply_mock(verdict, judge_calls).mount(&judge).await;
        let gateway = start_gateway(lane_config(
            &capable,
            &efficient,
            &[Judge::anthropic("judge-a", &judge)],
            entry,
        ))
        .await;
        Self {
            capable,
            efficient,
            judge,
            gateway,
        }
    }

    /// Post `messages` and assert where the turn landed and why.
    async fn expect(&self, messages: Value, routed: &str, route_source: &str) {
        let response = post(&self.gateway, messages).await;
        assert_routed(&response, routed, route_source);
    }
}

fn assert_routed(response: &reqwest::Response, routed: &str, route_source: &str) {
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        (
            response
                .headers()
                .get("x-gateway-routed-model")
                .unwrap_or_else(|| panic!("no x-gateway-routed-model header, expected {routed}"))
                .to_str()
                .unwrap(),
            source(response)
        ),
        (routed, route_source)
    );
}

/// The last body `server` received, as text.
async fn last_body(server: &MockServer) -> String {
    let requests = server.received_requests().await.expect("recording is on");
    let last = requests.last().expect("the server received a request");
    String::from_utf8(last.body.clone()).expect("the body is UTF-8")
}

pub(crate) fn image(data: &str) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}})
}

pub(crate) const FIRST: &str = "Zmlyc3Q=";
pub(crate) const SECOND: &str = "c2Vjb25k";

/// A human turn carrying text and one image per entry of `images`.
pub(crate) fn image_turn(images: &[&str]) -> Value {
    let mut content = vec![json!({"type": "text", "text": "match this screenshot"})];
    content.extend(images.iter().map(|data| image(data)));
    json!([{"role": "user", "content": content}])
}

/// `p_solve` 0.8 sits between the one-step bar (0.7) and the two-step one
/// (0.9), so only the number of steps decides the tier.
#[tokio::test]
async fn unmatched_steps_moves_the_bar_for_an_unmatched_verdict() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    for (steps, routed) in [
        ("", "efficient-alias"),
        ("unmatched_steps = 2", "capable-alias"),
    ] {
        let router = format!("{CAPABILITY_ROUTER}threshold_step = 0.2\n{steps}\n");
        let lane = Lane::start(
            Entry::Router(&router),
            unmatched_capability_reply("upstream-judge-a", 0.8),
            1,
        )
        .await;
        lane.expect(user_turn(), routed, "llm-classifier").await;
        lane.judge.verify().await;
    }
}

/// At `0` the judge reads the text and a placeholder, its verdict still routes
/// the turn, and the answering model gets the caller's image.
#[tokio::test]
async fn a_zero_image_limit_withholds_images_from_the_judge_only() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let router = format!("{CAPABILITY_ROUTER}judge_max_images = 0\n");
    let lane = Lane::start(
        Entry::Router(&router),
        captured_capability_reply("upstream-judge-a", 0.82),
        1,
    )
    .await;

    lane.expect(image_turn(&[FIRST]), "efficient-alias", "llm-classifier")
        .await;

    let judged = last_body(&lane.judge).await;
    assert!(judged.contains("match this screenshot"), "{judged}");
    assert!(judged.contains("[image omitted]"), "{judged}");
    assert!(!judged.contains(FIRST), "{judged}");
    let answered = last_body(&lane.efficient).await;
    assert!(answered.contains(FIRST), "{answered}");
    lane.judge.verify().await;
}

/// The limit itself is allowed, and an absent key sends every image.
#[tokio::test]
async fn images_within_the_limit_reach_the_judge() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    for limit in ["", "judge_max_images = 2"] {
        let router = format!("{CAPABILITY_ROUTER}{limit}\n");
        let lane = Lane::start(
            Entry::Router(&router),
            captured_capability_reply("upstream-judge-a", 0.82),
            1,
        )
        .await;

        lane.expect(
            image_turn(&[FIRST, SECOND]),
            "efficient-alias",
            "llm-classifier",
        )
        .await;

        let judged = last_body(&lane.judge).await;
        assert!(
            judged.contains(FIRST) && judged.contains(SECOND),
            "{limit:?}: {judged}"
        );
        lane.judge.verify().await;
    }
}

/// Over a positive limit a capability entry serves the strong target without a
/// judge call, keeps nothing for the session, and spends none of its one-call
/// allowance: the next turn is judged, although the trigger is `new_session`.
#[tokio::test]
async fn a_capability_turn_over_the_limit_fails_open_and_costs_nothing() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let router = format!("{CAPABILITY_ROUTER_NEW_SESSION}judge_max_images = 1\n");
    let lane = Lane::start(
        Entry::Router(&router),
        captured_capability_reply("upstream-judge-a", 0.82),
        1,
    )
    .await;

    lane.expect(
        image_turn(&[FIRST, SECOND]),
        "capable-alias",
        "classifier_fail_open",
    )
    .await;
    let answered = last_body(&lane.capable).await;
    assert!(
        answered.contains(FIRST) && answered.contains(SECOND),
        "{answered}"
    );

    lane.expect(image_turn(&[FIRST]), "efficient-alias", "llm-classifier")
        .await;
    lane.judge.verify().await;
}

/// The custom forms fail open to the first model of `default_target`, which
/// is the other tier from the verdict this judge would have given.
#[tokio::test]
async fn a_custom_turn_over_the_limit_serves_the_default_group() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let router = format!("judge_max_images = 1\n{CUSTOM_ROUTER}");
    let overlay = format!("judge_max_images = 1\n{CLASSIFIER_OVERLAY}");
    let headers = [
        ("x-claude-code-session-id", SESSION),
        ("x-claude-code-agent-id", "a7a11c2e22e29e67a"),
    ];
    for (entry, headers) in [
        (Entry::Router(&router), &headers[..1]),
        (Entry::Overlay(&overlay), &headers[..]),
    ] {
        let lane = Lane::start(
            entry,
            captured_custom_reply("upstream-judge-a", "capable"),
            1,
        )
        .await;

        let over = post_with(&lane.gateway, image_turn(&[FIRST, SECOND]), headers).await;
        assert_routed(&over, "efficient-alias", "classifier_fail_open");
        let within = post_with(&lane.gateway, image_turn(&[FIRST]), headers).await;
        assert_routed(&within, "capable-alias", "llm-classifier");
        lane.judge.verify().await;
    }
}

/// Claude Code's image reads arrive as tool results, which do not count: not
/// for a tool-result-only continuation, and not for the nested images a recent
/// turn window does show the judge.
#[tokio::test]
async fn images_in_a_tool_result_do_not_count_toward_the_limit() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let tool_use = json!({"role": "assistant", "content": [
        {"type": "tool_use", "id": "a", "name": "Read", "input": {}}
    ]});
    let tool_result = json!({"type": "tool_result", "tool_use_id": "a", "content": [image(FIRST), image(SECOND)]});

    let mut continuation = user_turn().as_array().unwrap().clone();
    continuation.push(tool_use.clone());
    continuation.push(json!({"role": "user", "content": [tool_result.clone()]}));

    let mut mixed = user_turn().as_array().unwrap().clone();
    mixed.push(tool_use);
    mixed.push(json!({"role": "user", "content": [
        tool_result,
        {"type": "text", "text": "match this screenshot"},
        image("ZGlyZWN0"),
    ]}));

    for (window, messages, nested_are_judged) in [
        ("", continuation, false),
        ("recent_turn_window = 4", mixed, true),
    ] {
        let router = format!("{CAPABILITY_ROUTER}judge_max_images = 1\n{window}\n");
        let lane = Lane::start(
            Entry::Router(&router),
            captured_capability_reply("upstream-judge-a", 0.82),
            1,
        )
        .await;

        lane.expect(Value::Array(messages), "efficient-alias", "llm-classifier")
            .await;

        if nested_are_judged {
            let judged = last_body(&lane.judge).await;
            assert!(
                judged.contains(FIRST) && judged.contains(SECOND),
                "{judged}"
            );
        }
        lane.judge.verify().await;
    }
}

/// The turn is counted under its own outcome: no judge was asked, so
/// `invalid_reply` would blame one for nothing.
#[test]
fn a_turn_over_the_image_limit_is_recorded_as_input_rejected() {
    if !can_bind_loopback() {
        return;
    }
    let router = format!("{CAPABILITY_ROUTER}judge_max_images = 1\n");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ((), logs) = common::log_capture::capture_logs(|| {
        runtime.block_on(async {
            let _env = env().await;
            let lane = Lane::start(
                Entry::Router(&router),
                captured_capability_reply("upstream-judge-a", 0.82),
                0,
            )
            .await;
            lane.expect(
                image_turn(&[FIRST, SECOND]),
                "capable-alias",
                "classifier_fail_open",
            )
            .await;
            lane.judge.verify().await;
        });
    });

    assert!(logs.contains("outcome=\"input_rejected\""), "{logs}");
    assert!(!logs.contains("invalid_reply"), "{logs}");
}
