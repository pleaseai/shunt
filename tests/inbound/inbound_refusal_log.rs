//! Which message the proxy's failure log line carries (issue #866): a request
//! shunt refuses is not an upstream failure, and an upstream `401` is one.

use reqwest::StatusCode;
use shunt::{
    config::{
        ApiKeyHeader, AuthMode, Config, InboundAuthConfig, ProviderConfig, ProviderKind,
        RouteConfig,
    },
    server,
};
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

use crate::common::{self, log_capture::set_default_buffered};

/// Sends one request for `mapped-model`, a route that injects an API key,
/// behind `[server.auth]`, and returns the status with what the gateway logged.
async fn post_and_capture(upstream: &MockServer, token: Option<&str>) -> (StatusCode, String) {
    let mut vars = common::env_lock().await;
    vars.set("SHUNT_TEST_866_KEY", "upstream-key");
    vars.set("SHUNT_TEST_866_TOKENS", "alice:tok-a");
    let mut config = Config::default();
    let mut provider: ProviderConfig = config.providers["anthropic"].clone();
    provider.kind = ProviderKind::Responses;
    provider.base_url = upstream.uri();
    provider.auth = AuthMode::ApiKey;
    provider.api_key_env = Some("SHUNT_TEST_866_KEY".to_string());
    provider.api_key_header = ApiKeyHeader::Bearer;
    config.providers.insert("mapped".to_string(), provider);
    config.routes.push(RouteConfig {
        model: "mapped-model".to_string(),
        provider: "mapped".to_string(),
        upstream_model: None,
        effort: None,
        service_tier: None,
    });
    config.server.auth = Some(InboundAuthConfig {
        jwt: Vec::new(),
        header: "x-shunt-token".to_string(),
        tokens_env: "SHUNT_TEST_866_TOKENS".to_string(),
        ..Default::default()
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    // Installed on this thread, which the current-thread runtime also serves on.
    let (guard, logs) = set_default_buffered();
    let (app, _shared, _state) = server::build_router(config).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .body(r#"{"model":"mapped-model","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#);
    if let Some(token) = token {
        request = request.header("x-shunt-token", token);
    }
    let status = request.send().await.unwrap().status();
    task.abort();
    drop(guard);
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    (status, logs)
}

#[tokio::test]
async fn a_refused_request_is_not_logged_as_an_upstream_failure() {
    if std::net::TcpListener::bind("127.0.0.1:0").is_err() {
        return;
    }
    let upstream = MockServer::start().await;

    let (status, logs) = post_and_capture(&upstream, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let line = logs
        .lines()
        .find(|line| line.contains("request refused"))
        .unwrap_or_else(|| panic!("no refusal line: {logs}"));
    assert!(line.contains("status=401"), "{line}");
    assert!(line.contains("latency_ms="), "{line}");
    assert!(
        line.contains("error=inbound authentication failed"),
        "{line}"
    );
    assert!(!logs.contains("upstream request failed"), "{logs}");
    assert!(upstream.received_requests().await.unwrap().is_empty());
}

/// The same status as a refusal, but the upstream answered it.
#[tokio::test]
async fn an_upstream_401_is_still_logged_as_an_upstream_failure() {
    if std::net::TcpListener::bind("127.0.0.1:0").is_err() {
        return;
    }
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&upstream)
        .await;

    let (status, logs) = post_and_capture(&upstream, Some("tok-a")).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(logs.contains("upstream request failed"), "{logs}");
    assert!(!logs.contains("request refused"), "{logs}");
    upstream.verify().await;
}
