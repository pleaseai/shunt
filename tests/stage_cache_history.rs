//! A `cache_aware` stage router reads the usage of what it serves without
//! touching it: with the key on, a streamed and a whole reply reach the client
//! byte for byte and with their framing, whether or not spend tracking also
//! reads them. The same requests with the key off are the control.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use serde_json::{json, Value};
use shunt::config::{
    AdminConfig, AuthMode, Config, ModelConfig, RouterConfig, SpendConfig, UpstreamAuth,
};
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

mod common;
mod judge_harness;

use judge_harness::{alias, start_gateway, upstream_with, ROUTER_ID, SESSION};

const ADMIN_ENV: &str = "SHUNT_TEST_CACHE_HISTORY_ADMIN";

fn config(upstream: &MockServer, cache_aware: bool, spend: bool) -> Config {
    let mut config = Config::default();
    config.providers.clear();
    config.upstreams = vec![upstream_with(
        "tier",
        upstream.uri(),
        UpstreamAuth::Shorthand(AuthMode::None),
    )];
    config.server.default_provider = "tier".to_string();
    let router: RouterConfig = serde_json::from_value(json!({
        "type": "stage_router",
        "capable_target": "capable-alias",
        "efficient_target": "efficient-alias",
        "cache_aware": cache_aware,
    }))
    .unwrap();
    config.models = vec![
        ModelConfig {
            router: Some(router),
            upstream_model: None,
            ..alias(ROUTER_ID, "tier", "unused")
        },
        alias("capable-alias", "tier", "upstream-capable"),
        alias("efficient-alias", "tier", "upstream-efficient"),
    ];
    if spend {
        config.server.admin = Some(AdminConfig {
            header: "x-shunt-admin-token".to_string(),
            tokens_env: ADMIN_ENV.to_string(),
            tokens_file: None,
            write_keys: Vec::new(),
            read_keys: Vec::new(),
            session_ttl_secs: 3600,
            pending_ttl_secs: 600,
            hide_observed: false,
            oidc: None,
        });
        config.server.spend = Some(SpendConfig {
            state_path: Some(PathBuf::new()),
            ..SpendConfig::default()
        });
    }
    config.validate().expect("the config is well formed")
}

/// Odd spacing, comments, a ping and unknown fields: anything that parsed and
/// re-serialized the body would change it. No `model` is named, so the gateway's
/// own model rewrite has nothing to do.
const STREAM: &str = concat!(
    ": hello\n\n",
    "event: message_start\ndata: {\"type\":\"message_start\",  \"message\":{\"usage\":",
    "{\"input_tokens\":10,\"output_tokens\":1,\"zz\":null}}}\n\n",
    "event: ping\ndata: {\"type\": \"ping\"}\n\n",
    "event: content_block_delta\ndata:{\"type\":\"content_block_delta\",\"index\":0,",
    "\"delta\":{\"type\":\"text_delta\",\"text\":\"h\\u00e9llo 안녕\"}}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);

const MESSAGE: &str = concat!(
    "{ \"type\": \"message\",\n  \"content\": [{\"type\":\"text\",\"text\":\"h\\u00e9llo 안녕\"}],",
    "\"zz\": 1.50, \"usage\": {\"input_tokens\": 10, \"output_tokens\": 4} }\n",
);

#[tokio::test]
async fn recorded_replies_reach_the_client_byte_for_byte() {
    if !judge_harness::can_bind_loopback() {
        return;
    }
    let _env = common::set_env(&[(ADMIN_ENV, "admin:admin-secret")]).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (cache_aware, spend) in [(false, false), (true, false), (true, true)] {
        for (stream, sent, content_type) in [
            (true, STREAM, "text/event-stream"),
            (false, MESSAGE, "application/json"),
        ] {
            let case = format!("cache_aware {cache_aware}, spend {spend}, stream {stream}");
            let upstream = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(sent, content_type))
                .expect(2)
                .mount(&upstream)
                .await;
            let gateway = start_gateway(config(&upstream, cache_aware, spend)).await;
            // The second turn is served on a pin that already has a history.
            for _ in 0..2 {
                let body: Value = json!({"model": ROUTER_ID, "max_tokens": 16, "stream": stream,
                    "messages": [{"role": "user", "content": "hi"}]});
                let response = client
                    .post(format!("{}/v1/messages", gateway.base_url))
                    .header("content-type", "application/json")
                    .header("x-claude-code-session-id", SESSION)
                    .body(body.to_string())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200, "{case}");
                assert_eq!(response.headers()["content-type"], content_type, "{case}");
                if !stream {
                    assert_eq!(
                        response.headers()["content-length"],
                        sent.len().to_string().as_str(),
                        "{case}"
                    );
                }
                assert_eq!(response.bytes().await.unwrap(), sent, "{case}");
            }
        }
    }
}
