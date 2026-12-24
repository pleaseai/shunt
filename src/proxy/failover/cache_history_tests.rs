//! Usage history of a `cache_aware` stage router through the real `forward`,
//! against wiremock upstreams.
//!
//! In-crate because nothing public shows the history yet. Each test reads what
//! the session's next turn would read, and every case that records nothing sits
//! next to a turn of the same setup that records.
//!
//! Non-vacuity: name the first route of the chain left after the refusal skips
//! as the tier's own and `a_skipped_first_upstream_leaves_the_turn_unrecorded`
//! goes red; switch the JSON tee off when nothing is billed and
//! `streams_and_messages_are_recorded_with_and_without_spend` goes red.

use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use serde_json::{json, Value};
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

use crate::config::{
    AuthMode, Config, ProviderKind, RouterConfig, SpendConfig, StageRouterConfig, UpstreamAuth,
};
use crate::gateway::spend::{
    meter::{now_secs, ANONYMOUS_PRINCIPAL},
    store::Period,
};
use crate::routing::{
    context::RouterContext,
    stage::{
        store::{upstream_identity, HistoryRecorder, UsageRecord},
        StageTier,
    },
};
use crate::server::AppState;

const ROUTER_ID: &str = "claude-auto";
const SESSION: &str = "session-941";
const CHILD: &str = "agent-941";

const ROUTER: &str = r#"
[models.router]
type = "stage_router"
capable_target = "capable-alias"
efficient_target = "efficient-alias"
cache_aware = true
"#;

const JUDGE: &str = r#"
[models.router.classifier]
target = "judge-alias"
base_threshold = 0.5
"#;

/// `first` and `second` serve the capable tier in that order; `efficient`
/// serves the efficient tier and, as `judge`, the judge.
struct Upstreams {
    first: MockServer,
    second: MockServer,
    efficient: MockServer,
    judge: MockServer,
}

impl Upstreams {
    async fn start() -> Self {
        Self {
            first: MockServer::start().await,
            second: MockServer::start().await,
            efficient: MockServer::start().await,
            judge: MockServer::start().await,
        }
    }

    /// The config the turns run against; `router` is the entry's router table.
    fn config(&self, router: &str) -> Config {
        let mut text = String::from(
            "[server]\nbind = \"127.0.0.1:0\"\ndefault_provider = \"efficient\"\n[providers]\n",
        );
        for (name, server) in [
            ("first", &self.first),
            ("second", &self.second),
            ("efficient", &self.efficient),
            ("judge", &self.judge),
        ] {
            text += &format!(
                "[[upstreams]]\nname = {name:?}\nkind = \"anthropic\"\nauth = \"none\"\n\
                 base_url = {:?}\n",
                server.uri()
            );
        }
        for (id, upstreams) in [
            ("capable-alias", &["first", "second"][..]),
            ("efficient-alias", &["efficient"]),
            ("judge-alias", &["judge"]),
        ] {
            text += &format!("[[models]]\nid = {id:?}\n[models.upstream_model]\n");
            for upstream in upstreams {
                text += &format!("{upstream} = \"{upstream}-model\"\n");
            }
        }
        text += &format!("[[models]]\nid = {ROUTER_ID:?}\n{router}");
        toml::from_str(&text).expect("the config parses")
    }
}

async fn reply(server: &MockServer, template: ResponseTemplate) {
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(server)
        .await;
}

fn message(input: u64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "type": "message",
        "content": [{"type": "text", "text": "hello"}],
        "usage": {"input_tokens": input, "output_tokens": 2, "cache_read_input_tokens": 5},
    }))
}

fn sse(frames: &[(&str, Value)]) -> ResponseTemplate {
    let body: String = frames
        .iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect();
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

fn stream(input: u64, complete: bool) -> ResponseTemplate {
    let usage = json!({"input_tokens": input, "output_tokens": 1, "cache_read_input_tokens": 5});
    let mut frames = vec![
        ("message_start", json!({"message": {"usage": usage}})),
        ("content_block_delta", json!({"delta": {"text": "hello"}})),
    ];
    if complete {
        frames.push(("message_delta", json!({"usage": {"output_tokens": 2}})));
        frames.push(("message_stop", json!({"type": "message_stop"})));
    }
    sse(&frames)
}

/// A conversation with `errors` failed tool calls: two escalate, one leaves the
/// scorer undecided, none keeps the efficient default.
fn messages(errors: usize) -> Value {
    if errors == 0 {
        return json!([{"role": "user", "content": "hi"}]);
    }
    (0..errors)
        .flat_map(|id| {
            [
                json!({"role": "assistant", "content": [
                    {"type": "tool_use", "id": id.to_string(), "name": "Read"}]}),
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": id.to_string(), "is_error": true}]}),
            ]
        })
        .collect()
}

struct Turn {
    path: &'static str,
    stream: bool,
    agent: Option<&'static str>,
    errors: usize,
    /// The tier expected to serve the turn.
    tier: StageTier,
}

const CAPABLE: Turn = Turn {
    path: "/v1/messages",
    stream: false,
    agent: None,
    errors: 2,
    tier: StageTier::Capable,
};

const EFFICIENT: Turn = Turn {
    errors: 0,
    tier: StageTier::Efficient,
    ..CAPABLE
};

impl Turn {
    fn body(&self) -> String {
        json!({"model": ROUTER_ID, "max_tokens": 16, "stream": self.stream,
               "messages": messages(self.errors)})
        .to_string()
    }

    /// Sends the turn and reads its response to the end.
    async fn send(&self, state: &AppState) -> StatusCode {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("content-type", Some("application/json")),
            ("x-claude-code-session-id", Some(SESSION)),
            ("x-claude-code-agent-id", self.agent),
        ] {
            if let Some(value) = value {
                headers.insert(
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                );
            }
        }
        let uri: Uri = self.path.parse().unwrap();
        let body = axum::body::Body::from(self.body());
        let response =
            match super::forward(state.clone(), &uri, &headers, body, Instant::now()).await {
                Ok((_, response)) => response,
                Err(error) => axum::response::IntoResponse::into_response(error),
            };
        let status = response.status();
        // A cut upstream body is an error here; the turn has still ended.
        drop(axum::body::to_bytes(response.into_body(), usize::MAX).await);
        status
    }
}

fn state(config: Config) -> AppState {
    AppState::new(config, reqwest::Client::new()).expect("the config is valid")
}

fn router(state: &AppState) -> StageRouterConfig {
    let entry = state.config.models.iter().find(|m| m.id == ROUTER_ID);
    let Some(RouterConfig::StageRouter(stage)) = entry.and_then(|m| m.router.clone()) else {
        panic!("the entry carries a stage router");
    };
    stage
}

fn recorded(state: &AppState, agent: Option<&str>) -> Option<Vec<UsageRecord>> {
    let hints = RouterContext {
        session_id: Some(SESSION),
        agent_id: agent,
        ..RouterContext::default()
    };
    state
        .stage_router
        .recorded_usage(ROUTER_ID, &hints, &router(state), Instant::now())
}

/// `(tier, input)` of the parent session's records.
fn inputs(state: &AppState) -> Vec<(StageTier, u32)> {
    let records = recorded(state, None).expect("the session has a cache_aware pin");
    records.iter().map(|r| (r.tier, r.input)).collect()
}

fn record(turn: &Turn, input: u32) -> UsageRecord {
    let provider = match turn.tier {
        StageTier::Capable => "first",
        StageTier::Efficient => "efficient",
    };
    UsageRecord {
        tier: turn.tier,
        prompt_bytes: u32::try_from(turn.body().len()).unwrap(),
        input,
        output: 2,
        cache_read: Some(5),
        cache_creation: 0,
        upstream: upstream_identity(provider, &format!("{provider}-model")),
        after_gap: false,
    }
}

#[tokio::test]
async fn streams_and_messages_are_recorded_with_and_without_spend() {
    let upstreams = Upstreams::start().await;
    for spend in [false, true] {
        let mut config = upstreams.config(ROUTER);
        if spend {
            // Empty `tokens_env` so an ambient `SHUNT_ADMIN_TOKENS` cannot fail the build.
            config.server.admin = Some(
                toml::from_str(
                    "tokens_env = \"\"\nwrite_keys = [{ id = \"ops\", key = \"not-a-real-admin-key-only-for-this-unit-test\" }]",
                )
                .unwrap(),
            );
            config.server.spend = Some(SpendConfig {
                state_path: Some(std::path::PathBuf::new()),
                ..SpendConfig::default()
            });
        }
        let state = state(config);
        let streamed = Turn {
            stream: true,
            ..CAPABLE
        };
        reply(&upstreams.efficient, message(10)).await;
        assert_eq!(EFFICIENT.send(&state).await, StatusCode::OK);
        reply(&upstreams.first, stream(20, true)).await;
        assert_eq!(streamed.send(&state).await, StatusCode::OK);
        assert_eq!(
            recorded(&state, None),
            Some(vec![record(&EFFICIENT, 10), record(&streamed, 20)]),
            "spend: {spend}"
        );
        let billed = state.gateway_stores.spend.meter().spent(
            ANONYMOUS_PRINCIPAL,
            Period::Monthly,
            now_secs(),
        );
        assert_eq!(billed > 0, spend, "billing reads the same responses");
    }
}

/// The caller pays for a passthrough tier, so nothing is billed, but the cache
/// is still the session's.
#[tokio::test]
async fn a_passthrough_tier_is_recorded() {
    let upstreams = Upstreams::start().await;
    let mut config = upstreams.config(ROUTER);
    config.upstreams[0].auth = Some(UpstreamAuth::Shorthand(AuthMode::Passthrough));
    let state = state(config);
    reply(&upstreams.first, message(10)).await;
    CAPABLE.send(&state).await;
    assert_eq!(recorded(&state, None), Some(vec![record(&CAPABLE, 10)]));
}

#[tokio::test]
async fn a_router_without_the_key_keeps_no_history() {
    let upstreams = Upstreams::start().await;
    reply(&upstreams.first, message(10)).await;
    for (router, expected) in [
        (ROUTER.to_string(), Some(1)),
        (ROUTER.replace("cache_aware = true", ""), None),
    ] {
        let state = state(upstreams.config(&router));
        assert_eq!(CAPABLE.send(&state).await, StatusCode::OK);
        assert_eq!(recorded(&state, None).map(|r| r.len()), expected);
    }
}

#[tokio::test]
async fn a_token_count_a_cut_stream_and_a_failure_record_nothing() {
    let upstreams = Upstreams::start().await;
    let state = state(upstreams.config(ROUTER));
    let streamed = Turn {
        stream: true,
        ..EFFICIENT
    };
    let probe = Turn {
        path: "/v1/messages/count_tokens",
        ..EFFICIENT
    };
    reply(&upstreams.efficient, message(10)).await;
    EFFICIENT.send(&state).await;
    let only = vec![(StageTier::Efficient, 10)];
    assert_eq!(inputs(&state), only);

    // Even a count that comes back shaped like a whole message.
    assert_eq!(probe.send(&state).await, StatusCode::OK);
    assert_eq!(inputs(&state), only);

    reply(&upstreams.efficient, stream(11, false)).await;
    streamed.send(&state).await;
    assert_eq!(inputs(&state), only);

    let failed = message(12).set_body_json(json!({"usage": {
        "input_tokens": 12, "output_tokens": 2}}));
    for status in [400, 500] {
        let template = ResponseTemplate::new(status).set_body_json(json!({
            "usage": {"input_tokens": 12, "output_tokens": 2}}));
        reply(&upstreams.efficient, template).await;
        assert_eq!(EFFICIENT.send(&state).await.as_u16(), status);
        assert_eq!(inputs(&state), only);
    }

    reply(&upstreams.efficient, failed).await;
    EFFICIENT.send(&state).await;
    assert_eq!(inputs(&state).len(), 2, "the same body with a 200 counts");
}

#[tokio::test]
async fn a_failover_answer_records_nothing() {
    let upstreams = Upstreams::start().await;
    let state = state(upstreams.config(ROUTER));
    reply(&upstreams.first, ResponseTemplate::new(500)).await;
    reply(&upstreams.second, message(20)).await;
    assert_eq!(CAPABLE.send(&state).await, StatusCode::OK);
    assert_eq!(inputs(&state), []);

    reply(&upstreams.first, message(10)).await;
    assert_eq!(CAPABLE.send(&state).await, StatusCode::OK);
    assert_eq!(inputs(&state), [(StageTier::Capable, 10)]);
}

/// The skip drops the first route before the chain is built, so the first
/// attempt of the turn is already a failover upstream.
#[tokio::test]
async fn a_skipped_first_upstream_leaves_the_turn_unrecorded() {
    let upstreams = Upstreams::start().await;
    let state = state(upstreams.config(ROUTER));
    reply(&upstreams.first, message(10)).await;
    reply(&upstreams.second, message(20)).await;
    CAPABLE.send(&state).await;
    assert_eq!(inputs(&state), [(StageTier::Capable, 10)]);

    state
        .accounts
        .upstream_skips()
        .record("first", Duration::from_secs(60));
    assert_eq!(CAPABLE.send(&state).await, StatusCode::OK);
    assert_eq!(upstreams.second.received_requests().await.unwrap().len(), 1);
    assert_eq!(inputs(&state), [(StageTier::Capable, 10)]);
}

/// A streaming chain with a Responses route commits before it has a winner, and
/// names the winner to the tap from inside the stream.
#[tokio::test]
async fn a_committed_stream_is_recorded_only_when_the_first_upstream_wins() {
    let upstreams = Upstreams::start().await;
    let mut config = upstreams.config(ROUTER);
    config.upstreams[0].kind = Some(ProviderKind::Responses);
    config.upstreams[0].retry.max_retries = 0;
    let state = state(config);
    let streamed = Turn {
        stream: true,
        ..CAPABLE
    };

    reply(&upstreams.first, ResponseTemplate::new(500)).await;
    reply(&upstreams.second, stream(20, true)).await;
    assert_eq!(streamed.send(&state).await, StatusCode::OK);
    assert_eq!(upstreams.second.received_requests().await.unwrap().len(), 1);
    assert_eq!(inputs(&state), []);

    let completed = json!({"response": {"usage": {"input_tokens": 30, "output_tokens": 2,
        "input_tokens_details": {"cached_tokens": 5}}}});
    let frames = [
        ("response.created", json!({"response": {"id": "r"}})),
        ("response.output_text.delta", json!({"delta": "hello"})),
        ("response.completed", completed),
    ];
    reply(&upstreams.first, sse(&frames)).await;
    assert_eq!(streamed.send(&state).await, StatusCode::OK);
    assert_eq!(recorded(&state, None), Some(vec![record(&streamed, 25)]));
}

#[tokio::test]
async fn a_child_agent_records_into_its_own_history() {
    let upstreams = Upstreams::start().await;
    let state = state(upstreams.config(ROUTER));
    let child = Turn {
        agent: Some(CHILD),
        ..CAPABLE
    };
    reply(&upstreams.first, message(10)).await;
    CAPABLE.send(&state).await;
    reply(&upstreams.first, message(20)).await;
    child.send(&state).await;
    assert_eq!(recorded(&state, None), Some(vec![record(&CAPABLE, 10)]));
    assert_eq!(
        recorded(&state, Some(CHILD)),
        Some(vec![record(&child, 20)])
    );
}

/// An overlay answers the child before the router runs, so the child's turn
/// earns no pin and its usage lands nowhere.
#[tokio::test]
async fn a_subagents_overlay_turn_records_nothing() {
    let upstreams = Upstreams::start().await;
    let overlay = "[models.subagents]\ntype = \"passthrough\"\ntarget = \"efficient-alias\"";
    let state = state(upstreams.config(&format!("{ROUTER}{overlay}")));
    let child = Turn {
        agent: Some(CHILD),
        ..EFFICIENT
    };
    reply(&upstreams.efficient, message(10)).await;
    EFFICIENT.send(&state).await;
    assert_eq!(child.send(&state).await, StatusCode::OK);
    assert_eq!(
        upstreams.efficient.received_requests().await.unwrap().len(),
        2
    );
    assert_eq!(recorded(&state, None), Some(vec![record(&EFFICIENT, 10)]));
    assert_eq!(recorded(&state, Some(CHILD)), None);
}

/// The turn is recorded under the tier the judge chose, and the judge's own
/// call not at all.
#[tokio::test]
async fn a_judged_turn_records_the_answer_and_not_the_judge() {
    let upstreams = Upstreams::start().await;
    let state = state(upstreams.config(&format!("{ROUTER}{JUDGE}")));
    let verdict = json!({"crux": "hard", "primary_rule": "SUP-1",
        "capability_boundary": "supported", "p_solve": 0.05});
    reply(
        &upstreams.judge,
        ResponseTemplate::new(200).set_body_json(json!({
            "type": "message", "role": "assistant", "model": "judge-model",
            "content": [{"type": "text", "text": verdict.to_string()}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 99, "output_tokens": 9}})),
    )
    .await;
    reply(&upstreams.first, message(10)).await;
    let undecided = Turn {
        errors: 1,
        ..CAPABLE
    };
    assert_eq!(undecided.send(&state).await, StatusCode::OK);
    assert_eq!(upstreams.judge.received_requests().await.unwrap().len(), 1);
    assert_eq!(recorded(&state, None), Some(vec![record(&undecided, 10)]));
}

/// Cursor's address is fixed to its own hosts, so no mock can answer for it;
/// this asks for the tap of a chain that starts there.
#[tokio::test]
async fn a_cursor_first_upstream_gets_no_history_tap() {
    let upstreams = Upstreams::start().await;
    for (kind, tapped) in [
        (ProviderKind::Anthropic, true),
        (ProviderKind::Cursor, false),
    ] {
        let mut config = upstreams.config(ROUTER);
        config.upstreams[0].kind = Some(kind);
        let state = state(config);
        let first = crate::routing::resolve_model(&state.config, "capable-alias");
        assert_eq!(first.provider, "first");
        let (_history, recorder) = HistoryRecorder::standalone(StageTier::Capable);
        let tap = super::history_tap(&state.config, recorder, 100, &first);
        assert_eq!(tap.is_some(), tapped, "{kind:?}");
    }
}
