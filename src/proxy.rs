use std::time::Instant;

use axum::{
    body::Body,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
};
use serde_json::Value;
use tracing::Instrument;

use crate::{error::ShuntError, model::responses::anthropic_error_type, server::AppState};

pub(crate) mod chain_stream;
pub(crate) mod failover;
pub(crate) mod safeguards;
pub(crate) mod spend_gate;
pub(crate) mod spend_headers;

pub async fn post(
    State(state): State<AppState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> axum::response::Response {
    // Snapshot the live config once, at request entry: a mid-request reload
    // never changes config underneath an in-flight request, while a request that
    // arrives after a reload sees the new config.
    let state = state.refreshed();
    let started_at = Instant::now();
    let path = uri.path().to_string();
    let session_id = headers
        .get("x-claude-code-session-id")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    // The `session_id` span field rides into any span export — the OTel trace
    // bridge and the Sentry tracing layer both forward span fields — so withhold
    // the request-derived id unless the operator opted in for their backend
    // (`[otel] include_session_id` / `[sentry] include_session_id`). The decision
    // is pinned at startup (see `telemetry::withhold_session_id`), not read from
    // the hot-swappable request config: both exporters are built once and never
    // rebuilt on reload, so a mid-run config edit must not flip what the running
    // exporters emit. With neither exporting spans the id stays on the span for
    // local stderr logs, exactly as before.
    let span_session_id = if crate::telemetry::withhold_session_id() {
        ""
    } else {
        session_id.as_deref().unwrap_or("")
    };
    // The GenAI/provider/status fields start empty and are filled in once known
    // (deep inside `failover::forward`, via `tracing::Span::current()`), rather
    // than being set here — the model is resolved from the body and the status
    // from the upstream response, both well after this span is created. See
    // `crate::observability` for why (root-causing an upstream failure from
    // Sentry alone, #281).
    let span = tracing::info_span!(
        "proxy_request",
        method = %method,
        path = %path,
        session_id = span_session_id,
        gen_ai.request.model = tracing::field::Empty,
        shunt.provider = tracing::field::Empty,
        shunt.client_kind = tracing::field::Empty,
        shunt.managed = tracing::field::Empty,
        http.response.status_code = tracing::field::Empty,
        otel.status_code = tracing::field::Empty
    );

    async move {
        match failover::forward(state, &uri, &headers, body, started_at).await {
            Ok((status, response)) => {
                log_proxied_request(status, started_at, &response);
                crate::response_coding::encode_response(response)
            }
            Err(error) => {
                log_failed_request(&error, started_at);
                error.into_response()
            }
        }
    }
    .instrument(span)
    .await
}

/// Log one answered request.
///
/// `account` names the pool account that served it, read back from the
/// `x-shunt-account` response header the pool adapters set. With the span's
/// session id, it shows from the log alone when a session moved to another
/// account, which costs that session its prompt cache. It is the label the
/// client receives: a pool replaces any label its upstream sent, while a
/// provider without a pool relays its upstream's, so behind a chained shunt
/// it names that shunt's account. It is absent when the response carries no
/// such header: after pool exhaustion, unless the upstream sent one, and on a
/// Codex or ChatGPT pool stream committed before its account was chosen,
/// which names the account in an `event: account` frame instead (see
/// `adapters::responses::pool::pool_events_stream`).
fn log_proxied_request(
    status: StatusCode,
    started_at: Instant,
    response: &axum::response::Response,
) {
    let account = response
        .headers()
        .get("x-shunt-account")
        .and_then(|value| value.to_str().ok());
    tracing::info!(
        upstream_status = status.as_u16(),
        latency_ms = started_at.elapsed().as_millis(),
        account,
        "proxied request"
    );
}

/// Log one request that ends in a [`ForwardError`].
fn log_failed_request(error: &ForwardError, started_at: Instant) {
    let latency_ms = started_at.elapsed().as_millis();
    if error.refused {
        tracing::warn!(
            status = error.status().as_u16(),
            latency_ms,
            error = %error.message,
            "request refused"
        );
    } else {
        tracing::warn!(latency_ms, error = %error.message, "upstream request failed");
    }
}

pub(crate) struct ForwardError {
    message: String,
    /// Boxed to keep `Result<_, ForwardError>` small: an `axum` `Response` alone
    /// is 128 bytes, which trips `clippy::result_large_err` on every `forward`.
    response: Box<axum::response::Response>,
    /// Set when shunt turned the request away before handing it to an adapter,
    /// so the log does not blame an upstream that was never called.
    refused: bool,
}

impl ForwardError {
    /// A dispatched request that failed, from a message and an already-rendered
    /// response.
    pub(crate) fn new(message: String, response: Box<axum::response::Response>) -> Self {
        Self {
            message,
            response,
            refused: false,
        }
    }

    /// A request shunt turned away before handing it to an adapter.
    pub(crate) fn refused(message: String, response: Box<axum::response::Response>) -> Self {
        Self {
            refused: true,
            ..Self::new(message, response)
        }
    }

    /// The status the client would have been answered with. Read by
    /// `routing::serve`, which turns a failed internal call into a typed libsy
    /// client error rather than relaying it.
    pub(crate) fn status(&self) -> StatusCode {
        self.response.status()
    }

    /// The gateway-side message, for the same conversion.
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// The byte cap an adapter refused the upstream body against, when that is
    /// why this call failed.
    ///
    /// Read by `routing::serve`, which must report `oversized` rather than
    /// `upstream_error` for a reply its own cap stopped — the label set on
    /// `shunt.router.judge_calls` is closed, and folding the two together would
    /// name the wrong operator key.
    pub(crate) fn body_too_large(&self) -> Option<crate::adapters::UpstreamBodyTooLarge> {
        self.response
            .extensions()
            .get::<crate::adapters::UpstreamBodyTooLarge>()
            .copied()
    }

    /// Whether an adapter's whole-body read went silent past the call's idle
    /// gap, or a gated error body sent no byte within the error-envelope
    /// budget (#710).
    ///
    /// Read by `routing::serve`, which cuts a gated turn at its idle bound
    /// whether the stall happened inside the adapter or in its own collector.
    pub(crate) fn body_idle(&self) -> bool {
        self.response
            .extensions()
            .get::<crate::adapters::UpstreamBodyIdle>()
            .is_some()
    }

    /// Whether an adapter's whole-body read of a successful reply broke after
    /// the headers were committed.
    ///
    /// Read by `routing::serve`, where such a turn ended before its terminal
    /// marker and is cut rather than reported as the upstream's own failure.
    pub(crate) fn body_broke(&self) -> bool {
        self.response
            .extensions()
            .get::<crate::adapters::UpstreamBodyBroke>()
            .is_some()
    }
}

impl IntoResponse for ForwardError {
    fn into_response(self) -> axum::response::Response {
        *self.response
    }
}

pub(crate) fn is_count_tokens(uri: &Uri) -> bool {
    uri.path().ends_with("/count_tokens")
}

pub(crate) fn normalize_request_body(body: &mut crate::request::RequestBody) {
    // Refresh the raw passthrough bytes only when a block was actually dropped.
    // The common case keeps the client's exact bytes and the already-parsed tree.
    body.mutate(normalize_empty_text_blocks);
}

pub(crate) fn normalize_empty_text_blocks(request: &mut Value) -> bool {
    let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for message in messages {
        let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        if content.iter().all(is_empty_text_block) {
            // Every block is empty text: a message with no text, tool_use, or
            // thinking at all. The #132 poisoned turns (tool-only /
            // reasoning-only) always carry a surviving tool_use or thinking
            // block, so the adapter never produces this shape — it is a
            // degenerate case only. Anthropic rejects both an empty `content`
            // array and an empty text block, and dropping the message would
            // break user/assistant alternation, so there is no local transform
            // that makes such a message valid. Keep the first block as a last
            // resort (truncating in place, no clone); the block may still be
            // empty (see the `keeps_one_block...` test).
            if content.len() > 1 {
                content.truncate(1);
                changed = true;
            }
        } else {
            let before = content.len();
            content.retain(|block| !is_empty_text_block(block));
            changed |= content.len() != before;
        }
    }
    changed
}

fn is_empty_text_block(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text")
        && block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.trim().is_empty())
}

fn count_tokens_unsupported() -> (StatusCode, axum::response::Response) {
    let status = StatusCode::NOT_IMPLEMENTED;
    (
        status,
        ShuntError::new(
            status,
            anthropic_error_type(status),
            "count_tokens is not available for this model; Claude Code estimates tokens locally",
        )
        .into_response(),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use axum::http::{StatusCode, Uri};
    use serde_json::json;

    use super::{
        is_count_tokens, is_empty_text_block, log_proxied_request, normalize_empty_text_blocks,
    };

    fn capture(operation: impl FnOnce()) -> String {
        crate::testutil::log_capture::capture_logs(operation).1
    }

    /// The account that served a pooled request must be on its log line: it
    /// is the only per-request record of which account a session landed on.
    #[test]
    fn proxied_request_log_names_the_serving_account() {
        let response = axum::response::Response::builder()
            .header("x-shunt-account", "backup")
            .body(axum::body::Body::empty())
            .unwrap();
        let logs = capture(|| log_proxied_request(StatusCode::OK, Instant::now(), &response));
        assert!(logs.contains("proxied request"), "{logs}");
        assert!(logs.contains("upstream_status=200"), "{logs}");
        assert!(logs.contains("account=\"backup\""), "{logs}");
    }

    #[test]
    fn proxied_request_log_omits_the_account_without_a_pool_header() {
        let response = axum::response::Response::new(axum::body::Body::empty());
        let logs = capture(|| log_proxied_request(StatusCode::OK, Instant::now(), &response));
        assert!(logs.contains("proxied request"), "{logs}");
        assert!(!logs.contains("account="), "{logs}");
    }

    #[test]
    fn detects_count_tokens_path() {
        assert!(is_count_tokens(
            &"/v1/messages/count_tokens".parse::<Uri>().unwrap()
        ));
        assert!(is_count_tokens(
            &"http://host/v1/messages/count_tokens?beta=true"
                .parse::<Uri>()
                .unwrap()
        ));
        assert!(!is_count_tokens(&"/v1/messages".parse::<Uri>().unwrap()));
    }

    #[test]
    fn strips_empty_text_blocks_and_preserves_other_content() {
        let mut body = json!({
            "messages": [{
                "role": "assistant",
                "content": [
                    {"type": "text", "text": ""},
                    {"type": "text", "text": "  \n"},
                    {"type": "thinking", "thinking": "reason"},
                    {"type": "tool_use", "id": "tool_1", "name": "work", "input": {}}
                ]
            }]
        });

        normalize_empty_text_blocks(&mut body);

        assert_eq!(
            body["messages"][0]["content"],
            json!([
                {"type": "thinking", "thinking": "reason"},
                {"type": "tool_use", "id": "tool_1", "name": "work", "input": {}}
            ])
        );
    }

    #[test]
    fn truncates_an_all_empty_text_message_to_one_block() {
        let mut body = json!({
            "messages": [{
                "role": "assistant",
                "content": [
                    {"type": "text", "text": ""},
                    {"type": "text", "text": "  \n"}
                ]
            }]
        });

        assert!(normalize_empty_text_blocks(&mut body));

        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "must retain exactly one content block");
        assert!(is_empty_text_block(&content[0]));
    }

    // A message whose content is *only* empty text is a degenerate shape the
    // #132 adapter path never produces (tool-only / reasoning-only turns always
    // keep a tool_use or thinking block). Anthropic rejects both an empty
    // `content` array and an empty text block, and dropping the message would
    // break role alternation, so normalization keeps one block rather than risk
    // an alternation error — meaning the surviving block may itself still be
    // empty. This test pins that known limitation so the fallback is not
    // mistaken for a fix that guarantees a non-empty survivor.
    #[test]
    fn keeps_one_block_for_an_all_empty_text_message_even_if_still_empty() {
        let mut body = json!({
            "messages": [{"role": "assistant", "content": [{"type": "text", "text": "  "}]}]
        });

        normalize_empty_text_blocks(&mut body);

        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "must never leave an empty content array");
        // Known limitation: with no non-empty block to fall back to, the
        // surviving block is still the empty text block.
        assert!(is_empty_text_block(&content[0]));
    }
}
