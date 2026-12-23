use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{to_bytes, Body, Bytes},
    http::{header::CONTENT_TYPE, Response, StatusCode},
};
use futures_util::{stream, StreamExt};
use http_body::Body as _;
use serde_json::json;

use super::{JsonSpendBody, SpendTap, StreamSpend};
use crate::proxy::spend_gate::ServedTarget;
use crate::{
    config::RateLimitsConfig,
    gateway::{
        spend::{
            meter::{window, RequestUsage},
            pricing::{PriceTable, Usage},
            store::Period,
        },
        store::GatewayStores,
    },
    stream_metrics::{observe_served, Protocol, UPSTREAM_TRUNCATED_MARKER},
};

const PRINCIPAL: &str = "alice";
const UPSTREAM_MODEL: &str = "claude-sonnet-4-6";

fn tap() -> SpendTap {
    let tap = SpendTap {
        stores: Arc::new(GatewayStores::new(&RateLimitsConfig::default(), None)),
        prices: Arc::new(PriceTable::from_config(None)),
        principal: Arc::from(PRINCIPAL),
        target: Arc::default(),
        request: None,
    };
    tap.set_target(&ServedTarget {
        provider: "anthropic".to_string(),
        model: "an-alias".to_string(),
        upstream_model: UPSTREAM_MODEL.to_string(),
        meters: true,
    });
    tap
}

fn spent(tap: &SpendTap) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Charges were recorded earlier than this read. If a day boundary fell
    // between them they are split over two windows, so sum; in one, count once.
    let meter = tap.stores.spend.meter();
    let current = meter.spent(PRINCIPAL, Period::Daily, now);
    if window(Period::Daily, now).start == window(Period::Daily, now - 120).start {
        current
    } else {
        current + meter.spent(PRINCIPAL, Period::Daily, now - 120)
    }
}

/// The list price of `tokens` on the upstream model, computed through the
/// pricing table rather than through the tap.
fn priced(tokens: Usage) -> u64 {
    PriceTable::from_config(None)
        .resolve("anthropic", "an-alias", UPSTREAM_MODEL)
        .expect("a built-in model has a list price")
        .cost_femto_usd(&tokens)
}

fn event(name: &str, data: serde_json::Value) -> String {
    format!("event: {name}\ndata: {data}")
}

fn start(input: u64, output: u64) -> String {
    event(
        "message_start",
        json!({"type": "message_start", "message": {"usage": {
            "input_tokens": input, "output_tokens": output,
            "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}}),
    )
}

fn text(text: &str) -> String {
    event(
        "content_block_delta",
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": text}}),
    )
}

fn delta(output: u64) -> String {
    event(
        "message_delta",
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
               "usage": {"output_tokens": output}}),
    )
}

fn stream_spend(frames: &[String]) -> StreamSpend {
    let mut spend = StreamSpend::new(tap());
    for frame in frames {
        spend.observe_frame(frame.as_bytes());
    }
    spend
}

#[test]
fn a_reported_final_count_is_billed_as_reported() {
    let spend = stream_spend(&[start(100, 1), text("0123456789abcdef"), delta(30)]);
    assert_eq!(
        spend.billable().tokens,
        Usage {
            input_tokens: 100,
            output_tokens: 30,
            ..Usage::default()
        }
    );
}

/// A reported zero beside delivered text is not a count (an emulated stop
/// sequence reports one), so it bills the floor; a nonzero count below the
/// floor is a real tokenization and is billed as reported.
#[test]
fn a_reported_zero_with_delivered_text_bills_the_floor_but_a_low_count_wins() {
    let zero = stream_spend(&[start(100, 0), text("0123456789abcdefg"), delta(0)]);
    assert_eq!(
        zero.billable().tokens.output_tokens,
        5,
        "17 chars floor to 5"
    );

    let low = stream_spend(&[start(100, 0), text("0123456789abcdefg"), delta(2)]);
    assert_eq!(low.billable().tokens.output_tokens, 2);

    let silent = stream_spend(&[start(100, 0), delta(0)]);
    assert_eq!(silent.billable().tokens.output_tokens, 0, "a real zero");
}

#[test]
fn a_cut_stream_bills_its_delivered_text_at_four_chars_a_token() {
    // 8 chars (9 bytes, because of the two-byte `é`) = 2 tokens; counting bytes
    // would bill 3. Above message_start's 1 either way.
    let spend = stream_spend(&[start(100, 1), text("1234567é")]);
    assert_eq!(spend.billable().tokens.output_tokens, 2);
    assert_eq!(spend.billable().tokens.input_tokens, 100);
}

#[test]
fn every_kind_of_generated_delta_counts_toward_the_floor() {
    let spend = stream_spend(&[
        event(
            "content_block_delta",
            json!({"delta": {"type": "thinking_delta", "thinking": "abcd"}}),
        ),
        event(
            "content_block_delta",
            json!({"delta": {"type": "input_json_delta", "partial_json": "{\"a\":1}"}}),
        ),
        event(
            "content_block_delta",
            json!({"delta": {"type": "signature_delta", "signature": "ignored-entirely"}}),
        ),
    ]);
    // 4 + 7 chars of output; the signature is not output.
    assert_eq!(spend.billable().tokens.output_tokens, 3);
}

#[test]
fn a_synthesized_end_after_a_cut_still_bills_the_floor() {
    // The Responses adapter's cut: marker, then a message_delta with 0 output.
    let marker = std::str::from_utf8(UPSTREAM_TRUNCATED_MARKER).unwrap();
    let spend = stream_spend(&[start(10, 0), text("abcdefgh"), marker.to_string(), delta(0)]);
    assert_eq!(spend.billable().tokens.output_tokens, 2);
}

#[test]
fn later_usage_replaces_earlier_and_web_searches_are_counted() {
    let spend = stream_spend(&[
        start(100, 1),
        event(
            "message_delta",
            json!({"usage": {"input_tokens": 120, "cache_read_input_tokens": 7,
                             "output_tokens": 9,
                             "server_tool_use": {"web_search_requests": 2}}}),
        ),
    ]);
    assert_eq!(
        spend.billable(),
        RequestUsage {
            tokens: Usage {
                input_tokens: 120,
                output_tokens: 9,
                cache_read_input_tokens: 7,
                cache_creation_input_tokens: 0,
            },
            web_search_requests: 2,
        }
    );
}

#[test]
fn settle_records_once_on_the_principal_and_only_for_success() {
    let spend = stream_spend(&[start(1000, 1), delta(200)]);
    let tap = spend.taps.spend.clone().expect("the stream is billed");
    spend.settle(StatusCode::OK);
    let expected = priced(Usage {
        input_tokens: 1000,
        output_tokens: 200,
        ..Usage::default()
    });
    assert!(expected > 0);
    assert_eq!(spent(&tap), expected);

    let failed = StreamSpend {
        taps: tap.clone().into(),
        ..stream_spend(&[start(1000, 1), delta(200)])
    };
    failed.settle(StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(spent(&tap), expected, "a non-2xx stream is not billed");
}

#[test]
fn nothing_is_billed_without_usage_or_text_or_without_a_target() {
    let tap = tap();
    StreamSpend::new(tap.clone()).settle(StatusCode::OK);
    assert_eq!(spent(&tap), 0, "no usage and no text");

    let untargeted = SpendTap {
        target: Arc::default(),
        ..tap.clone()
    };
    let mut spend = StreamSpend::new(untargeted);
    spend.observe_frame(start(1000, 1).as_bytes());
    spend.settle(StatusCode::OK);
    assert_eq!(spent(&tap), 0, "no winner was ever named");
}

fn sse_response(chunks: Vec<Bytes>) -> Response<Body> {
    let body =
        stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>)).chain(stream::pending());
    Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(body))
        .unwrap()
}

/// A client that hangs up mid-stream: the observer's drop path bills the
/// floor from the text it had already forwarded.
#[tokio::test]
async fn a_client_drop_mid_stream_bills_the_delivered_floor() {
    let tap = tap();
    let response = observe_served(
        sse_response(vec![
            Bytes::from(format!("{}\n\n", start(40, 1))),
            Bytes::from(format!("{}\n\n", text("abcdefghijkl"))),
        ]),
        Protocol::Anthropic,
        Arc::default(),
        Arc::default(),
        crate::client_attribution::ClientAttribution::UNATTRIBUTED,
        Instant::now(),
        Some(tap.clone()),
    );
    let mut body = response.into_body().into_data_stream();
    body.next().await.unwrap().unwrap();
    body.next().await.unwrap().unwrap();
    assert_eq!(spent(&tap), 0, "nothing is billed before the stream ends");
    drop(body);

    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 40,
            output_tokens: 3,
            ..Usage::default()
        })
    );
}

fn json_body(bytes: &'static [u8]) -> Body {
    Body::from(bytes)
}

const MESSAGE: &[u8] = br#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":50,"output_tokens":20,"cache_read_input_tokens":5}}"#;

#[tokio::test]
async fn a_json_body_is_forwarded_unchanged_and_billed_from_its_usage() {
    let tap = tap();
    let body = JsonSpendBody::new(json_body(MESSAGE), tap.clone(), StatusCode::OK);
    assert_eq!(body.size_hint().exact(), Some(MESSAGE.len() as u64));
    let forwarded = to_bytes(Body::new(body), usize::MAX).await.unwrap();

    assert_eq!(forwarded.as_ref(), MESSAGE);
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 50,
            output_tokens: 20,
            cache_read_input_tokens: 5,
            cache_creation_input_tokens: 0,
        })
    );
}

#[tokio::test]
async fn a_json_body_past_the_bound_bills_a_floor_from_its_bytes() {
    let tap = tap();
    let body = JsonSpendBody::with_bound(json_body(MESSAGE), tap.clone(), StatusCode::OK, 16);
    let forwarded = to_bytes(Body::new(body), usize::MAX).await.unwrap();

    assert_eq!(
        forwarded.as_ref(),
        MESSAGE,
        "the tee never shortens the body"
    );
    assert_eq!(
        spent(&tap),
        priced(Usage {
            output_tokens: (MESSAGE.len() as u64).div_ceil(4),
            ..Usage::default()
        })
    );
}

#[tokio::test]
async fn an_unreadable_or_cut_json_body_bills_a_floor_not_zero() {
    let tap = tap();
    let body = JsonSpendBody::new(
        json_body(b"{\"usage\": \"no\"}"),
        tap.clone(),
        StatusCode::OK,
    );
    to_bytes(Body::new(body), usize::MAX).await.unwrap();
    let floor = priced(Usage {
        output_tokens: 4,
        ..Usage::default()
    });
    assert_eq!(spent(&tap), floor, "15 bytes of unreadable usage");

    // Cut: the client is gone after the first of two chunks.
    let chunks = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
        b"{\"usage\":{\"in",
    ))])
    .chain(stream::pending());
    let mut body = Body::new(JsonSpendBody::new(
        Body::from_stream(chunks),
        tap.clone(),
        StatusCode::OK,
    ))
    .into_data_stream();
    body.next().await.unwrap().unwrap();
    drop(body);
    assert_eq!(
        spent(&tap),
        floor * 2,
        "13 bytes: 4 tokens, the same floor again"
    );
}

#[tokio::test]
async fn a_truncated_json_message_bills_the_delivered_text_floor() {
    const CUT: &[u8] = br#"{"type":"message","content":[{"type":"text","text":"abcdefghijklmnopqrst"}],"usage":{"input_tokens":10,"output_tokens":1}}"#;
    let tap = tap();
    let body = JsonSpendBody::new(json_body(CUT), tap.clone(), StatusCode::OK).truncated(true);
    to_bytes(Body::new(body), usize::MAX).await.unwrap();
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Usage::default()
        }),
        "20 delivered chars floor to 5 output tokens"
    );

    let tap = self::tap();
    let body = JsonSpendBody::new(json_body(CUT), tap.clone(), StatusCode::OK);
    to_bytes(Body::new(body), usize::MAX).await.unwrap();
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 10,
            output_tokens: 1,
            ..Usage::default()
        }),
        "an unmarked message bills its reported nonzero count unchanged"
    );
}

#[tokio::test]
async fn a_json_usage_without_an_output_count_bills_the_content_floor() {
    const PARTIAL: &[u8] = br#"{"type":"message","content":[{"type":"text","text":"abcdefghijklmnopqrst"}],"usage":{"input_tokens":10}}"#;
    let tap = tap();
    let body = JsonSpendBody::new(json_body(PARTIAL), tap.clone(), StatusCode::OK);
    to_bytes(Body::new(body), usize::MAX).await.unwrap();
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Usage::default()
        }),
        "reported input is kept; the missing output floors from 20 content chars"
    );

    const EMPTY: &[u8] =
        br#"{"type":"message","content":[{"type":"text","text":"abcdefgh"}],"usage":{}}"#;
    let tap = self::tap();
    let body = JsonSpendBody::new(json_body(EMPTY), tap.clone(), StatusCode::OK);
    to_bytes(Body::new(body), usize::MAX).await.unwrap();
    assert_eq!(
        spent(&tap),
        priced(Usage {
            output_tokens: 2,
            ..Usage::default()
        }),
        "an empty usage block is not free"
    );
}

/// The JSON twin of the stream rule: a reported zero beside content bills
/// the content floor, a reported zero with no content to count stays zero
/// (never the byte floor), and a nonzero count on an untruncated message is
/// billed as reported.
#[test]
fn a_json_reported_zero_bills_the_content_floor_but_a_low_count_wins() {
    let output = |body: &[u8]| {
        super::json_usage(Some(body), body.len() as u64, false)
            .tokens
            .output_tokens
    };
    let cases: [(&[u8], u64, &str); 4] = [
        (
            br#"{"type":"message","content":[{"type":"text","text":"0123456789abcdefg"}],"usage":{"input_tokens":10,"output_tokens":0}}"#,
            5,
            "17 chars floor to 5",
        ),
        (
            br#"{"type":"message","content":[],"usage":{"input_tokens":10,"output_tokens":0}}"#,
            0,
            "no content: a real zero",
        ),
        (
            br#"{"type":"message","usage":{"input_tokens":10,"output_tokens":0}}"#,
            0,
            "no content key: a zero, not the byte floor",
        ),
        (
            br#"{"type":"message","content":[{"type":"text","text":"0123456789abcdefg"}],"usage":{"input_tokens":10,"output_tokens":2}}"#,
            2,
            "a nonzero count is billed as reported",
        ),
    ];
    for (body, expected, case) in cases {
        assert_eq!(output(body), expected, "{case}");
    }
}

#[tokio::test]
async fn an_error_json_body_is_not_billed() {
    let tap = tap();
    let body = JsonSpendBody::new(json_body(MESSAGE), tap.clone(), StatusCode::BAD_REQUEST);
    to_bytes(Body::new(body), usize::MAX).await.unwrap();
    assert_eq!(spent(&tap), 0);
}

/// A large CRLF-delimited capture is billed from its frames, not just its
/// head: the boundary scan stops at each frame instead of walking the rest of
/// the capture (no timing assertion; a quadratic scan would just never end).
#[test]
fn a_large_crlf_capture_bills_every_frame() {
    let tap = tap();
    let mut capture = format!("{}\r\n\r\n", start(40, 1));
    for _ in 0..20_000 {
        capture.push_str(&text("ab"));
        capture.push_str("\r\n\r\n");
    }
    // No final usage: the output is the floor of all 20,000 frames' text, so
    // a skipped frame would change the bill. 40,000 chars / 4 = 10,000 tokens.
    tap.bill_sse(StatusCode::OK, capture.as_bytes());
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 40,
            output_tokens: 10_000,
            ..Usage::default()
        })
    );
}

/// A gated capture billed after the fact: whole frames only, the partial
/// trailing frame ignored, and the delivered-text floor when the capture was
/// cut before its final usage.
#[test]
fn captured_sse_bytes_bill_like_the_stream_they_were() {
    let tap = tap();
    let cut = format!(
        "{}\r\n\r\n{}\n\n{}",
        start(40, 1),
        text("abcdefghijkl"),
        "event: content_block_delta\ndata: {\"delta\":{\"text\":\"never fin"
    );
    tap.bill_sse(StatusCode::OK, cut.as_bytes());
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 40,
            output_tokens: 3,
            ..Usage::default()
        })
    );

    tap.bill_sse(StatusCode::BAD_GATEWAY, cut.as_bytes());
    tap.bill_json(StatusCode::BAD_GATEWAY, MESSAGE);
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 40,
            output_tokens: 3,
            ..Usage::default()
        }),
        "a non-2xx capture or reply is not billed"
    );
}

fn responses_completed(input: u64, cached: u64, output: u64) -> String {
    event(
        "response.completed",
        json!({"type": "response.completed", "response": {"id": "resp_1", "usage": {
            "input_tokens": input,
            "input_tokens_details": {"cached_tokens": cached},
            "output_tokens": output}}}),
    )
}

fn responses_text(text: &str) -> String {
    event(
        "response.output_text.delta",
        json!({"type": "response.output_text.delta", "delta": text}),
    )
}

fn responses_spend(frames: &[String]) -> StreamSpend {
    let mut spend = StreamSpend::for_protocol(tap(), Protocol::Responses);
    for frame in frames {
        spend.observe_frame(frame.as_bytes());
    }
    spend
}

/// The Responses mode bills the terminal usage with the cached tokens split
/// out of the input, and never reads Anthropic events.
#[test]
fn a_responses_stream_bills_its_terminal_usage_with_the_cached_split() {
    let spend = responses_spend(&[
        start(9_999, 9_999),
        responses_text("0123456789abcdef"),
        responses_completed(1000, 600, 50),
    ]);
    assert_eq!(
        spend.billable().tokens,
        Usage {
            input_tokens: 400,
            output_tokens: 50,
            cache_read_input_tokens: 600,
            cache_creation_input_tokens: 0,
        }
    );

    let saturated = responses_spend(&[responses_completed(10, 25, 3)]);
    assert_eq!(
        saturated.billable().tokens,
        Usage {
            input_tokens: 0,
            output_tokens: 3,
            cache_read_input_tokens: 25,
            cache_creation_input_tokens: 0,
        }
    );
}

/// A Responses stream cut before its terminal bills the delivered-output
/// floor, as an Anthropic one does; the Anthropic mode ignores Responses text.
#[test]
fn a_cut_responses_stream_bills_its_delivered_text_floor() {
    let cut = responses_spend(&[responses_text("abcdefghijkl")]);
    assert_eq!(cut.billable().tokens.output_tokens, 3);

    let anthropic = stream_spend(&[responses_text("abcdefghijkl")]);
    assert_eq!(anthropic.billable().tokens, Usage::default());
}

/// Through the observer: a Responses SSE body is billed once at its end and
/// relayed byte-for-byte, and a non-streamed Responses body is read with
/// Responses usage semantics rather than Anthropic ones.
#[tokio::test]
async fn a_served_responses_stream_and_json_body_are_billed_with_the_cached_split() {
    let tap = tap();
    let frames = format!(
        "{}\n\n{}\n\n",
        responses_text("hi"),
        responses_completed(1000, 600, 50)
    );
    let response = observe_served(
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .body(Body::from(frames.clone()))
            .unwrap(),
        Protocol::Responses,
        Arc::default(),
        Arc::default(),
        crate::client_attribution::ClientAttribution::UNATTRIBUTED,
        Instant::now(),
        Some(tap.clone()),
    );
    let relayed = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(relayed, frames.as_bytes());
    let billed = priced(Usage {
        input_tokens: 400,
        output_tokens: 50,
        cache_read_input_tokens: 600,
        cache_creation_input_tokens: 0,
    });
    assert_eq!(spent(&tap), billed);

    let response = observe_served(
        Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .body(json_body(RESPONSES_MESSAGE))
            .unwrap(),
        Protocol::Responses,
        Arc::default(),
        Arc::default(),
        crate::client_attribution::ClientAttribution::UNATTRIBUTED,
        Instant::now(),
        Some(tap.clone()),
    );
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        RESPONSES_MESSAGE
    );
    assert_eq!(
        spent(&tap),
        billed * 2,
        "a non-streamed Responses body bills the same cached split"
    );
}

/// A `response.completed` frame carries the whole output ahead of its usage, so
/// one past the observer's 256 KiB parse cap is skipped unseen; its usage is
/// still recovered from the bounded tail, and the relayed bytes are untouched.
#[tokio::test]
async fn an_oversized_responses_terminal_still_bills_its_reported_usage() {
    let tap = tap();
    let completed = format!(
        "data: {}\n\n",
        json!({"type": "response.completed", "response": {
            "output": [{"type": "message", "content": [
                {"type": "output_text", "text": "x".repeat(300 * 1024)}]}],
            "usage": {"input_tokens": 1000,
                      "input_tokens_details": {"cached_tokens": 600},
                      "output_tokens": 50}}})
    );
    assert!(completed.len() > 256 * 1024);
    let frames = format!("{}\n\n{completed}", responses_text("hi"));
    let chunks = frames
        .as_bytes()
        .chunks(60_000)
        .map(|chunk| Ok::<_, std::io::Error>(Bytes::copy_from_slice(chunk)))
        .collect::<Vec<_>>();
    let response = observe_served(
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(stream::iter(chunks)))
            .unwrap(),
        Protocol::Responses,
        Arc::default(),
        Arc::default(),
        crate::client_attribution::ClientAttribution::UNATTRIBUTED,
        Instant::now(),
        Some(tap.clone()),
    );
    let relayed = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(relayed, frames.as_bytes());
    assert_eq!(
        spent(&tap),
        priced(Usage {
            input_tokens: 400,
            output_tokens: 50,
            cache_read_input_tokens: 600,
            cache_creation_input_tokens: 0,
        })
    );
}

async fn served_responses_spent(frames: &str) -> u64 {
    let chunks = frames
        .as_bytes()
        .chunks(60_000)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect::<Vec<_>>();
    let (relayed, spent) = served_chunks_spent(chunks).await;
    assert_eq!(relayed.unwrap(), frames.as_bytes());
    spent
}

async fn served_chunks_spent(
    chunks: Vec<Result<Bytes, std::io::Error>>,
) -> (Result<Bytes, axum::Error>, u64) {
    let tap = tap();
    let response = observe_served(
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(stream::iter(chunks)))
            .unwrap(),
        Protocol::Responses,
        Arc::default(),
        Arc::default(),
        crate::client_attribution::ClientAttribution::UNATTRIBUTED,
        Instant::now(),
        Some(tap.clone()),
    );
    let relayed = to_bytes(response.into_body(), usize::MAX).await;
    (relayed, spent(&tap))
}

/// A pending block is billed on a clean EOF, but not when a transport error
/// ends the stream: the WebSocket relay returns on the error without serving
/// it.
#[tokio::test]
async fn a_pending_block_is_billed_on_eof_but_not_after_a_transport_error() {
    let delivered = || Ok(Bytes::from(format!("{}\n\n", responses_text("hi"))));
    let pending = || Ok(Bytes::from(responses_text(&"x".repeat(400))));
    let (_, delivered_only) = served_chunks_spent(vec![delivered()]).await;
    let (_, at_eof) = served_chunks_spent(vec![delivered(), pending()]).await;
    let (relayed, after_error) = served_chunks_spent(vec![
        delivered(),
        pending(),
        Err(std::io::Error::other("connection reset")),
    ])
    .await;
    assert!(relayed.is_err());
    assert!(at_eof > delivered_only, "{at_eof} > {delivered_only}");
    assert_eq!(after_error, delivered_only);
}

/// The WebSocket relay serves a last block that has no closing blank line,
/// so the observer bills that block's usage at EOF, whether it fit the parse
/// buffer or was oversized.
#[tokio::test]
async fn a_last_responses_terminal_without_a_closing_blank_line_bills_its_usage() {
    let reported = priced(Usage {
        input_tokens: 400,
        output_tokens: 50,
        cache_read_input_tokens: 600,
        cache_creation_input_tokens: 0,
    });
    let small = format!(
        "{}\n\n{}",
        responses_text("hi"),
        responses_completed(1000, 600, 50)
    );
    assert_eq!(served_responses_spent(&small).await, reported);

    let oversized = format!(
        "{}\n\ndata: {}\n",
        responses_text("hi"),
        json!({"type": "response.completed", "response": {
            "output": [{"type": "message", "content": [
                {"type": "output_text", "text": "x".repeat(300 * 1024)}]}],
            "usage": {"input_tokens": 1000,
                      "input_tokens_details": {"cached_tokens": 600},
                      "output_tokens": 50}}})
    );
    assert!(oversized.len() > 256 * 1024);
    assert_eq!(served_responses_spent(&oversized).await, reported);
}

const RESPONSES_MESSAGE: &[u8] = br#"{"id":"resp_1","object":"response","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":1000,"input_tokens_details":{"cached_tokens":600},"output_tokens":50,"total_tokens":1050}}"#;

fn responses_json_usage(body: &[u8], truncated: bool) -> Usage {
    super::json::json_usage_for(
        Protocol::Responses,
        Some(body),
        body.len() as u64,
        truncated,
    )
    .tokens
}

/// A Responses body without `usage.output_tokens`, or reporting zero beside
/// delivered `output_text`, bills the text floor from `output[]`; non-message
/// items and non-text parts add nothing, and an unreadable body bills bytes.
#[test]
fn a_responses_json_body_without_an_output_count_bills_its_output_text_floor() {
    let text = "0123456789abcdefg";
    let body = |usage: serde_json::Value| {
        json!({"output": [
            {"type": "reasoning", "content": [{"type": "output_text", "text": "ignored ignored"}]},
            {"type": "message", "content": [
                {"type": "refusal", "text": "ignored ignored"},
                {"type": "output_text", "text": text}]}],
            "usage": usage})
        .to_string()
        .into_bytes()
    };
    let missing = body(json!({"input_tokens": 10}));
    assert_eq!(
        responses_json_usage(&missing, false),
        Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Usage::default()
        }
    );
    let zero = body(json!({"input_tokens": 10, "output_tokens": 0}));
    assert_eq!(responses_json_usage(&zero, false).output_tokens, 5);
    let low = body(json!({"input_tokens": 10, "output_tokens": 2}));
    assert_eq!(responses_json_usage(&low, false).output_tokens, 2);
    assert_eq!(responses_json_usage(&low, true).output_tokens, 5);
    assert_eq!(responses_json_usage(b"not json", false).output_tokens, 2);
}
