//! The `cache_aware` check of a stage router, end to end: the usage history is
//! built from served replies, the mock upstreams keep a prompt cache per model,
//! and the prices are the list prices of the two models.
//!
//! Every blocked turn is repeated under a limit no move can exceed, which is
//! the only difference between the two sessions.
//!
//! Non-vacuity: drop the `cache_aware` check from `resolve` and
//! `a_move_that_loses_the_cache_is_served_by_the_current_tier` goes red on the
//! upstream that was hit; let a hard signal reach it and
//! `a_critical_error_still_reaches_the_capable_upstream` goes red.

use std::{
    future::Future,
    sync::{Arc, Mutex},
};

use sentry::protocol::{EnvelopeItem, ItemContainer};
use sentry::test::TestTransport;
use shunt::config::HandoffNotesConfig;
use wiremock::Respond;

use super::*;

const CAPABLE_MODEL: &str = "claude-opus-4-8";
const EFFICIENT_MODEL: &str = "claude-sonnet-4-6";
const NOTE: &str = "The previous model was stalling.";

/// Both upstreams of a session. A prompt is read from cache when the same model
/// answered the turn before, and paid for in full otherwise.
#[derive(Clone, Default)]
struct Cached {
    last_model: Arc<Mutex<Option<String>>>,
}

impl Respond for Cached {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let model = body["model"].as_str().unwrap().to_string();
        let warm = self.last_model.lock().unwrap().replace(model.clone()) == Some(model.clone());
        let tokens = request.body.len() / 4;
        let (input, read) = if warm { (0, tokens) } else { (tokens, 0) };
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "model": model,
            "content": [{"type": "text", "text": "ok"}],
            "usage": {"input_tokens": input, "output_tokens": 5, "cache_read_input_tokens": read},
        }))
    }
}

/// What one turn's response and the upstreams say about where it went.
#[derive(Debug, PartialEq)]
struct Served {
    model: String,
    source: String,
}

fn served(model: &str, source: &str) -> Served {
    Served {
        model: model.to_string(),
        source: source.to_string(),
    }
}

struct Session {
    gateway: TestGateway,
    capable: MockServer,
    efficient: MockServer,
}

impl Session {
    /// A gateway whose router blocks a move above `limit`.
    async fn start(limit: f64) -> Self {
        let (capable, efficient) = (MockServer::start().await, MockServer::start().await);
        let cached = Cached::default();
        for upstream in [&capable, &efficient] {
            Mock::given(path("/v1/messages/count_tokens"))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"input_tokens":7}"#))
                .mount(upstream)
                .await;
            Mock::given(path("/v1/messages"))
                .respond_with(cached.clone())
                .mount(upstream)
                .await;
        }
        let mut config = router_config(&capable, &efficient);
        let Some(RouterConfig::StageRouter(router)) = &mut config.models[0].router else {
            panic!("the first entry carries the stage router");
        };
        router.min_dwell_turns = 1;
        router.cache_aware = true;
        router.max_cache_penalty = Some(limit);
        router.handoff_notes = Some(HandoffNotesConfig {
            escalation_note: NOTE.to_string(),
            deescalation_note: Some(NOTE.to_string()),
            only_on_wrong_signal_escalation: true,
        });
        config.models[1] = tier_alias("capable-alias", "capable", CAPABLE_MODEL);
        config.models[2] = tier_alias("efficient-alias", "efficient", EFFICIENT_MODEL);
        let config = config.validate().expect("the config is well formed");
        Self {
            gateway: start_gateway(config).await,
            capable,
            efficient,
        }
    }

    /// Moves the session between the tiers until each has been returned to
    /// twice, then stays on the tier `last` asks for.
    async fn settled(limit: f64, last: fn() -> Value, other: fn() -> Value) -> Self {
        let session = Self::start(limit).await;
        for messages in [
            last, other, last, other, last, other, last, last, last, last,
        ] {
            let moved = session.turn(messages()).await;
            assert_ne!(moved.source, "cache_stay", "settling is never blocked");
        }
        session
    }

    /// Sends one turn, checks that exactly the upstream its headers name was
    /// asked, and reads the reply to its end.
    async fn turn(&self, messages: Value) -> Served {
        self.send("/v1/messages", messages).await
    }

    async fn send(&self, path: &str, messages: Value) -> Served {
        let before = (hits(&self.capable).await, hits(&self.efficient).await);
        let response = post_to(&self.gateway, path, messages).await;
        assert_eq!(response.status(), StatusCode::OK);
        let header = |name| {
            let value = response.headers().get(name)?;
            Some(value.to_str().unwrap().to_string())
        };
        let source = header("x-gateway-route-source").unwrap_or_default();
        let named = header("x-gateway-upstream-model");
        response.bytes().await.unwrap();
        let after = (hits(&self.capable).await, hits(&self.efficient).await);
        let model = match (after.0 - before.0, after.1 - before.1) {
            (1, 0) => CAPABLE_MODEL,
            (0, 1) => EFFICIENT_MODEL,
            hit => panic!("one upstream answers a turn, not {hit:?}"),
        };
        if let Some(named) = named {
            assert_eq!(named, model);
        }
        served(model, &source)
    }

    /// Whether the last request `upstream` was sent carries the handoff note.
    async fn last_has_note(upstream: &MockServer) -> bool {
        let requests = upstream.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        body.get("system")
            .is_some_and(|system| system.to_string().contains(NOTE))
    }
}

async fn hits(upstream: &MockServer) -> usize {
    upstream.received_requests().await.unwrap().len()
}

/// The counters one test records, read from a Sentry client of its own.
struct Counters {
    client: Arc<sentry::Client>,
    transport: Arc<TestTransport>,
}

impl Counters {
    /// Runs `test` on a current-thread runtime under a hub bound to a new
    /// client, so the gateway it spawns reports there and no other test does.
    fn observe<F: Future<Output = ()>>(test: impl FnOnce(Self) -> F) {
        let transport = TestTransport::new();
        let options = sentry::ClientOptions::new()
            .dsn("https://public@sentry.invalid/1")
            .transport(transport.clone());
        let client: Arc<sentry::Client> = Arc::new(options.into());
        let hub = sentry::Hub::new(Some(client.clone()), Arc::default());
        sentry::Hub::run(Arc::new(hub), || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(test(Self { client, transport }));
        });
    }

    /// `name` counters with their attributes, since the last call.
    fn take(&self, name: &str) -> Vec<BTreeMap<String, Value>> {
        self.client.flush(None);
        let mut found = Vec::new();
        for envelope in self.transport.fetch_and_clear_envelopes() {
            for item in envelope.into_items() {
                let EnvelopeItem::ItemContainer(ItemContainer::Metrics(metrics)) = item else {
                    continue;
                };
                for metric in metrics.into_iter().filter(|metric| metric.name == name) {
                    let attributes = metric.attributes.into_iter();
                    found.push(
                        attributes
                            .map(|(key, value)| (key.into_owned(), value.0))
                            .collect(),
                    );
                }
            }
        }
        found
    }
}

/// Three clean writes: a session producing code, confidently efficient.
fn writing_messages() -> Value {
    calls(3, "Write", false)
}

/// Reads without producing anything, the last one failed: the scorer, not a
/// hard signal, asks for the capable tier.
fn stalled_messages() -> Value {
    calls(4, "Read", true)
}

fn calls(count: usize, tool: &str, last_failed: bool) -> Value {
    (1..=count)
        .flat_map(|id| {
            [
                json!({"role": "assistant", "content": [
                    {"type": "tool_use", "id": id.to_string(), "name": tool}]}),
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": id.to_string(),
                     "is_error": last_failed && id == count}]}),
            ]
        })
        .collect()
}

/// Far above the penalty of any move between the two models.
const NO_LIMIT: f64 = 1000.0;
const LIMIT: f64 = 2.5;

#[test]
fn a_move_that_loses_the_cache_is_served_by_the_current_tier() {
    if !can_bind_loopback() {
        return;
    }
    Counters::observe(|counters| async move {
        let up = (
            writing_messages as fn() -> Value,
            erroring_messages as fn() -> Value,
            stalled_messages as fn() -> Value,
            (EFFICIENT_MODEL, "efficient-alias"),
            CAPABLE_MODEL,
        );
        let down = (
            erroring_messages as fn() -> Value,
            writing_messages as fn() -> Value,
            writing_messages as fn() -> Value,
            (CAPABLE_MODEL, "capable-alias"),
            EFFICIENT_MODEL,
        );
        for (last, other, moving, (current, target), destination) in [up, down] {
            let session = Session::settled(LIMIT, last, other).await;
            counters.take("shunt.router.decisions");
            assert_eq!(
                session.turn(moving()).await,
                served(current, "cache_stay"),
                "from {current}"
            );
            let decisions = counters.take("shunt.router.decisions");
            assert_eq!(decisions.len(), 1, "{decisions:?}");
            assert_eq!(decisions[0]["source"], "cache_stay");
            assert_eq!(decisions[0]["target"], target);

            let session = Session::settled(NO_LIMIT, last, other).await;
            assert_eq!(
                session.turn(moving()).await,
                served(destination, "dimensions"),
                "from {current} without a limit"
            );
        }
    });
}

/// AC-013 and the flip counter, beside a move that does both.
#[test]
fn a_blocked_move_adds_no_note_and_counts_no_flip() {
    if !can_bind_loopback() {
        return;
    }
    Counters::observe(|counters| async move {
        let flips = || counters.take("shunt.stage_router.flips").len();

        let session = Session::settled(LIMIT, writing_messages, erroring_messages).await;
        assert!(flips() > 0, "settling moved the session");
        let blocked = session.turn(stalled_messages()).await;
        assert_eq!(blocked, served(EFFICIENT_MODEL, "cache_stay"));
        assert!(!Session::last_has_note(&session.efficient).await);
        assert_eq!(flips(), 0);

        let session = Session::settled(NO_LIMIT, writing_messages, erroring_messages).await;
        flips();
        let moved = session.turn(stalled_messages()).await;
        assert_eq!(moved, served(CAPABLE_MODEL, "dimensions"));
        assert!(Session::last_has_note(&session.capable).await);
        assert_eq!(flips(), 1);
    });
}

/// AC-005, on the session that blocks the same move when the scorer asks.
#[tokio::test]
async fn a_critical_error_still_reaches_the_capable_upstream() {
    if !can_bind_loopback() {
        return;
    }
    let session = Session::settled(LIMIT, writing_messages, erroring_messages).await;
    let blocked = session.turn(stalled_messages()).await;
    assert_eq!(blocked, served(EFFICIENT_MODEL, "cache_stay"));
    let forced = session.turn(erroring_messages()).await;
    assert_eq!(forced, served(CAPABLE_MODEL, "override"));
}

#[tokio::test]
async fn a_token_count_reaches_the_upstream_of_the_real_turn() {
    if !can_bind_loopback() {
        return;
    }
    for (limit, model) in [(LIMIT, EFFICIENT_MODEL), (NO_LIMIT, CAPABLE_MODEL)] {
        let session = Session::settled(limit, writing_messages, erroring_messages).await;
        for path in ["/v1/messages/count_tokens", "/v1/messages"] {
            let answered = session.send(path, stalled_messages()).await;
            assert_eq!(answered.model, model, "{path} at a limit of {limit}");
        }
    }
}
