//! What the `cache_aware` tests of `tests/stage_router.rs` and
//! `tests/router_judge.rs` share: two upstreams that keep a prompt cache per
//! model, the prompts that move a session, and the counters a turn records.

use std::{
    collections::BTreeMap,
    future::Future,
    sync::{Arc, Mutex},
};

use reqwest::StatusCode;
use sentry::protocol::{EnvelopeItem, ItemContainer};
use sentry::test::TestTransport;
use serde_json::{json, Value};
use wiremock::{matchers::path, Mock, MockServer, Request, Respond, ResponseTemplate};

pub(crate) const CAPABLE_MODEL: &str = "claude-opus-4-8";
pub(crate) const EFFICIENT_MODEL: &str = "claude-sonnet-4-6";

/// Far above the penalty of any move between the two models.
pub(crate) const NO_LIMIT: f64 = 1000.0;
pub(crate) const LIMIT: f64 = 2.5;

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
pub(crate) struct Served {
    pub(crate) model: String,
    pub(crate) source: String,
}

pub(crate) fn served(model: &str, source: &str) -> Served {
    Served {
        model: model.to_string(),
        source: source.to_string(),
    }
}

/// The two upstreams a session moves between.
pub(crate) struct Upstreams {
    pub(crate) capable: MockServer,
    pub(crate) efficient: MockServer,
}

impl Upstreams {
    pub(crate) async fn start() -> Self {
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
        Self { capable, efficient }
    }

    /// Sends one turn, checks that exactly the upstream its headers name was
    /// asked, and reads the reply to its end.
    pub(crate) async fn served_by(
        &self,
        request: impl Future<Output = reqwest::Response>,
    ) -> Served {
        let before = (hits(&self.capable).await, hits(&self.efficient).await);
        let response = request.await;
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
}

async fn hits(upstream: &MockServer) -> usize {
    upstream.received_requests().await.unwrap().len()
}

/// The counters one test records, read from a Sentry client of its own.
pub(crate) struct Counters {
    client: Arc<sentry::Client>,
    transport: Arc<TestTransport>,
}

impl Counters {
    /// Runs `test` on a current-thread runtime under a hub bound to a new
    /// client, so the gateway it spawns reports there and no other test does.
    pub(crate) fn observe<F: Future<Output = ()>>(test: impl FnOnce(Self) -> F) {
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
    pub(crate) fn take(&self, name: &str) -> Vec<BTreeMap<String, Value>> {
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
pub(crate) fn writing_messages() -> Value {
    calls(3, "Write", false)
}

pub(crate) fn calls(count: usize, tool: &str, last_failed: bool) -> Value {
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
