#![allow(clippy::await_holding_lock)] // Intentional cross-module test serialization.

use super::{forward, model_label, pool_sticky_key, CodexOperation, UNKNOWN_MODEL};

/// Matches the production default; individual body-limit behavior is tested in
/// the HTTP tuning layer and handler tests.
const TEST_REQUEST_LIMIT: usize = 32 * 1024 * 1024;
use axum::{
    body::{Body, Bytes},
    http::{header::CONTENT_ENCODING, HeaderMap},
};

use crate::config::{CodexEndpointConfig, CodexRouteConfig, Config};
use crate::server::AppState;
use std::net::SocketAddr;
use wiremock::{
    matchers::{header, method, path},
    Match, Mock, MockServer, Request, ResponseTemplate,
};

/// Asserts a header never reaches the mock upstream.
struct HeaderAbsent(&'static str);

impl Match for HeaderAbsent {
    fn matches(&self, request: &Request) -> bool {
        !request.headers.contains_key(self.0)
    }
}

/// The api-key path must not add the OAuth/Grok `accept: text/event-stream`;
/// reqwest's own default (`*/*`) is the only accept shunt leaves in place.
struct AcceptNotEventStream;

impl Match for AcceptNotEventStream {
    fn matches(&self, request: &Request) -> bool {
        request
            .headers
            .get("accept")
            .and_then(|value| value.to_str().ok())
            != Some("text/event-stream")
    }
}

/// A body big enough that `compress_request_body` does not skip it, shaped
/// like the real inbound Responses request (`model` first, then the turn).
fn request_body(model: &str) -> Bytes {
    let filler = "conversation history ".repeat(200);
    Bytes::from(
        serde_json::json!({
            "model": model,
            "input": [{"role": "user", "content": filler}],
        })
        .to_string(),
    )
}

fn zstd_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_ENCODING, "zstd".parse().unwrap());
    headers
}

/// Real gzip-compressed bytes, so a fixture claiming `content-encoding: gzip`
/// is genuinely unparseable as plain JSON rather than happening to be valid
/// JSON that a naive fallback would accidentally read anyway.
fn gzip_compress(body: &[u8]) -> Bytes {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body).expect("gzip encode should succeed");
    Bytes::from(encoder.finish().expect("gzip encode should succeed"))
}

#[tokio::test]
async fn reads_the_model_from_an_uncompressed_body() {
    assert_eq!(
        model_label(
            &HeaderMap::new(),
            &request_body("gpt-5.2-codex"),
            TEST_REQUEST_LIMIT
        )
        .await,
        "gpt-5.2-codex"
    );
}

/// Current Codex releases zstd-compress the request body on the
/// `chatgpt_base_url` client shape (issue #285). Before decoding, the label
/// parse failed silently and every metric/log/span for the request was
/// labeled `unknown`.
#[tokio::test]
async fn reads_the_model_from_a_zstd_body() {
    let body = crate::compression::compress_request_body(request_body("gpt-5.2-codex"))
        .await
        .expect("compression should succeed")
        .expect("the fixture should be large enough to compress");

    assert_eq!(
        model_label(&zstd_headers(), &body, TEST_REQUEST_LIMIT).await,
        "gpt-5.2-codex"
    );
}

/// `keep_decoded` hands the routed path the buffer the label parse already
/// materialized, so it never decodes the same body twice (PR #478 review, P2).
/// The bytes must equal the plain fixture — anything else would silently ship a
/// different body upstream than the one the label was read from.
#[tokio::test]
async fn keeps_the_decoded_zstd_body_only_when_asked() {
    let plain = request_body("gpt-5.2-codex");
    let body = crate::compression::compress_request_body(plain.clone())
        .await
        .expect("compression should succeed")
        .expect("the fixture should be large enough to compress");

    let kept = super::model::resolve_model(&zstd_headers(), &body, TEST_REQUEST_LIMIT, true).await;
    assert_eq!(kept.model.as_deref(), Some("gpt-5.2-codex"));
    assert_eq!(kept.decoded.as_ref(), Some(&plain));

    let dropped =
        super::model::resolve_model(&zstd_headers(), &body, TEST_REQUEST_LIMIT, false).await;
    assert_eq!(dropped.model.as_deref(), Some("gpt-5.2-codex"));
    assert!(dropped.decoded.is_none());
}

/// An identity body has nothing to reuse — the caller already holds the bytes —
/// so `keep_decoded` is a no-op there rather than an extra copy.
#[tokio::test]
async fn never_keeps_a_decoded_copy_of_an_identity_body() {
    let resolved = super::model::resolve_model(
        &HeaderMap::new(),
        &request_body("gpt-5.2-codex"),
        TEST_REQUEST_LIMIT,
        true,
    )
    .await;
    assert_eq!(resolved.model.as_deref(), Some("gpt-5.2-codex"));
    assert!(resolved.decoded.is_none());
}

/// A body that claims `zstd` but cannot be decoded degrades to the `unknown`
/// label — the request itself still relays verbatim.
#[tokio::test]
async fn falls_back_to_unknown_for_an_undecodable_zstd_body() {
    let body = request_body("gpt-5.2-codex");
    assert_eq!(
        model_label(&zstd_headers(), &body, TEST_REQUEST_LIMIT).await,
        UNKNOWN_MODEL
    );
}

/// A content coding shunt does not decode falls through to a best-effort
/// plain parse (B5): since this fixture's bytes are genuinely
/// gzip-compressed (not valid JSON), the parse still fails and the label
/// still degrades to `unknown` — but for the real reason, not because
/// `Other` was rejected unconditionally. An unconditional rejection would
/// let a client suppress its own model label by sending a bogus
/// `content-encoding` header on an otherwise-plain, parseable body.
#[tokio::test]
async fn falls_back_to_unknown_for_an_unsupported_content_encoding() {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_ENCODING, "gzip".parse().unwrap());
    let body = gzip_compress(request_body("gpt-5.2-codex").as_ref());
    assert_eq!(
        model_label(&headers, &body, TEST_REQUEST_LIMIT).await,
        UNKNOWN_MODEL
    );
}

/// A body claiming an unsupported content-encoding, but that is in fact
/// plain, parseable JSON, still yields its `model` — proving the fallback
/// added for B5 actually reads through rather than only changing the log
/// line.
#[tokio::test]
async fn reads_the_model_despite_an_unsupported_content_encoding_label() {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_ENCODING, "gzip".parse().unwrap());
    assert_eq!(
        model_label(&headers, &request_body("gpt-5.2-codex"), TEST_REQUEST_LIMIT).await,
        "gpt-5.2-codex"
    );
}

#[tokio::test]
async fn falls_back_to_unknown_without_a_model_field() {
    let body = Bytes::from_static(b"{\"input\":[]}");
    assert_eq!(
        model_label(&HeaderMap::new(), &body, TEST_REQUEST_LIMIT).await,
        UNKNOWN_MODEL
    );
}

/// A `model` field present but not a string (B1) degrades to `unknown` just
/// like a missing field, rather than panicking or silently stringifying it.
#[tokio::test]
async fn falls_back_to_unknown_when_the_model_field_is_not_a_string() {
    let body = Bytes::from_static(b"{\"model\":42,\"input\":[]}");
    assert_eq!(
        model_label(&HeaderMap::new(), &body, TEST_REQUEST_LIMIT).await,
        UNKNOWN_MODEL
    );
}

/// Every non-string shape is classified without materializing it, so each
/// still degrades to `unknown` — including the container types, whose contents
/// `ModelField` drains through `IgnoredAny` instead of building.
#[tokio::test]
async fn falls_back_to_unknown_for_every_non_string_model_shape() {
    for body in [
        &b"{\"model\":42,\"input\":[]}"[..],
        &b"{\"model\":1.5,\"input\":[]}"[..],
        &b"{\"model\":true,\"input\":[]}"[..],
        &b"{\"model\":[1,2,3],\"input\":[]}"[..],
        &b"{\"model\":{\"nested\":{\"deep\":[1,2]}},\"input\":[]}"[..],
        &b"{\"model\":null,\"input\":[]}"[..],
    ] {
        assert_eq!(
            model_label(
                &HeaderMap::new(),
                &Bytes::from_static(body),
                TEST_REQUEST_LIMIT
            )
            .await,
            UNKNOWN_MODEL,
            "non-string model {} must degrade to `unknown`",
            String::from_utf8_lossy(body)
        );
    }
}

/// A large array in `model` is drained, not built: the label still comes back
/// `unknown` and the request is never blocked by it. Guards the `visit_seq`
/// arm against a regression to `serde_json::Value`, which would allocate and
/// retain the whole client-controlled value for a field only ever used to name
/// a type in a log line.
#[tokio::test]
async fn a_large_non_string_model_is_drained_rather_than_materialized() {
    let mut body = Vec::from(&b"{\"model\":["[..]);
    for index in 0..100_000 {
        if index > 0 {
            body.push(b',');
        }
        body.extend_from_slice(b"\"filler\"");
    }
    body.extend_from_slice(b"],\"input\":[]}");

    assert_eq!(
        model_label(&HeaderMap::new(), &Bytes::from(body), TEST_REQUEST_LIMIT).await,
        UNKNOWN_MODEL
    );
}

/// Malformed JSON (not merely an unreadable `model`) degrades to `unknown`
/// (B1) rather than propagating a parse error to the caller — the body still
/// forwards verbatim regardless.
#[tokio::test]
async fn falls_back_to_unknown_for_malformed_json() {
    let body = Bytes::from_static(b"not json at all");
    assert_eq!(
        model_label(&HeaderMap::new(), &body, TEST_REQUEST_LIMIT).await,
        UNKNOWN_MODEL
    );
}

#[test]
fn prefixes_the_authenticated_client() {
    assert_eq!(
        pool_sticky_key(Some("alice"), Some("sess-1".to_string())),
        Some("alice:sess-1".to_string())
    );
}

#[test]
fn distinguishes_clients_sharing_a_session_id() {
    // Two tenants replaying the same `session-id` must not collide on the pool,
    // so one cannot pin another's session onto a chosen account.
    let alice = pool_sticky_key(Some("alice"), Some("shared".to_string()));
    let bob = pool_sticky_key(Some("bob"), Some("shared".to_string()));
    assert_ne!(alice, bob);
}

#[test]
fn falls_back_to_the_bare_session_without_auth() {
    assert_eq!(
        pool_sticky_key(None, Some("sess-1".to_string())),
        Some("sess-1".to_string())
    );
}

#[test]
fn is_none_without_a_session_id() {
    assert_eq!(pool_sticky_key(Some("alice"), None), None);
    assert_eq!(pool_sticky_key(None, None), None);
}

/// Pins the raw-session plumbing end to end: `forward` threads the extracted id
/// through `dispatch_routed` into `forward_codex_routed`/`routed_request`, which
/// generates the affinity headers only for a stock-OpenAI api-key route. The
/// provider keeps its exact `api.openai.com` host, and the test client resolves
/// that host to a loopback mock, so the exact-host gate runs for real and the
/// request stays local. Removing the session threading anywhere in
/// `forward` -> `dispatch_routed` -> `forward_codex_routed` leaves the mock
/// with no `session-id`, reddening the `header(...)` match below.
#[tokio::test]
async fn routed_stock_openai_api_key_generates_the_affinity_headers() {
    let upstream = MockServer::start().await;
    let addr: SocketAddr = *upstream.address();

    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header("authorization", "Bearer openai-key"))
        .and(header("session-id", "sess-routed"))
        .and(header("thread-id", "sess-routed"))
        .and(header("x-client-request-id", "sess-routed"))
        .and(header("x-codex-window-id", "client-window"))
        .and(HeaderAbsent("x-api-key"))
        .and(HeaderAbsent("originator"))
        .and(AcceptNotEventStream)
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&upstream)
        .await;

    let _lock = crate::config::CONFIG_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _env =
        crate::auth::shared::EnvVarGuard::set("SHUNT_TEST_TASK1_ROUTED_OPENAI_KEY", "openai-key");

    let mut config = Config::default();
    let openai = config.providers.get_mut("openai").unwrap();
    openai.base_url = "http://api.openai.com/v1".to_string();
    openai.api_key_env = Some("SHUNT_TEST_TASK1_ROUTED_OPENAI_KEY".to_string());
    config.server.codex_endpoint = Some(CodexEndpointConfig {
        provider: "codex".to_string(),
        routes: vec![CodexRouteConfig {
            model: "glm-5.3".to_string(),
            provider: "openai".to_string(),
            upstream_model: Some("gpt-5.6-sol".to_string()),
        }],
    });

    let http_client = reqwest::Client::builder()
        .resolve("api.openai.com", addr)
        .build()
        .unwrap();
    let state = AppState::new(config, http_client).unwrap();

    // The caller's own headers: the three thread-derived codex ids pass
    // through (F7 — the client's real thread identity), everything else is
    // stripped by the allowlist and the credential/affinity set is generated.
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    headers.insert("session-id", "client-session".parse().unwrap());
    headers.insert("x-codex-window-id", "client-window".parse().unwrap());
    headers.insert("authorization", "Bearer client-secret".parse().unwrap());
    headers.insert("x-api-key", "client-api-key".parse().unwrap());
    headers.insert("originator", "codex_cli_rs".parse().unwrap());

    let body = Body::from(r#"{"model":"glm-5.3","input":[]}"#);

    match forward(
        state,
        Some("sess-routed".to_string()),
        headers,
        body,
        std::time::Instant::now(),
        CodexOperation::Responses,
    )
    .await
    {
        Ok(_) => {}
        Err(error) => panic!("inbound codex forward failed: {}", error.message),
    }

    upstream.verify().await;
}

/// Records every `Span::record(...)` value into a shared map, so a test can
/// read what an exporter would see on the request span.
#[derive(Clone, Default)]
struct SpanFieldCapture(
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
);

impl tracing::field::Visit for SpanFieldCapture {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0
            .lock()
            .expect("span capture mutex poisoned")
            .insert(field.name().to_string(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0
            .lock()
            .expect("span capture mutex poisoned")
            .insert(field.name().to_string(), value.to_string());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SpanFieldCapture {
    fn on_record(
        &self,
        _id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        values.record(&mut self.clone());
    }
}

/// An authenticated request rejected by the body limit still carries the
/// `client_kind`/`managed` attribution on its request span: it is recorded
/// right after authentication, before the body is read
/// (`docs/otlp-client-attribution.md`).
#[tokio::test]
async fn a_body_limit_rejection_still_records_the_client_attribution() {
    use tracing::Instrument;
    use tracing_subscriber::layer::SubscriberExt;

    let mut config = Config::default();
    config.server.limits.max_request_bytes = 4;
    config.server.codex_endpoint = Some(CodexEndpointConfig {
        provider: "codex".to_string(),
        routes: vec![],
    });
    let state = AppState::new(config, reqwest::Client::new()).unwrap();

    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    headers.insert("content-length", "64".parse().unwrap());
    headers.insert("originator", "codex_cli_rs".parse().unwrap());

    let captured = SpanFieldCapture::default();
    let _subscriber = crate::testutil::log_capture::set_default(
        tracing_subscriber::registry().with(captured.clone()),
    );
    let span = tracing::info_span!(
        "codex_endpoint_request",
        shunt.client_kind = tracing::field::Empty,
        shunt.managed = tracing::field::Empty,
    );

    let result = forward(
        state,
        None,
        headers,
        Body::from(r#"{"model":"gpt-5.6-sol","input":[]}"#),
        std::time::Instant::now(),
        CodexOperation::Responses,
    )
    .instrument(span)
    .await;

    let error = match result {
        Ok(_) => panic!("a body over the limit must be rejected"),
        Err(error) => error,
    };
    assert_eq!(
        error.response.status(),
        axum::http::StatusCode::PAYLOAD_TOO_LARGE
    );
    let fields = captured.0.lock().unwrap();
    assert_eq!(
        fields.get("shunt.client_kind").map(String::as_str),
        Some("codex")
    );
    assert_eq!(
        fields.get("shunt.managed").map(String::as_str),
        Some("false")
    );
}
