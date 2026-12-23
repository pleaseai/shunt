//! What a served response adds to a session's usage history, driven through
//! the real observer. Every case that records nothing runs next to one that
//! records through the same helper.

use std::sync::Arc;
use std::time::Instant;

use axum::{
    body::{Body, Bytes},
    http::{header::CONTENT_TYPE, Response, StatusCode},
};
use futures_util::{stream, StreamExt};
use http_body::Body as _;
use serde_json::{json, Value};

use super::*;
use crate::{
    routing::{
        stage::{
            store::{upstream_identity, UsageHistory, UsageRecord},
            StageTier,
        },
        AdapterKind,
    },
    stream_metrics::{
        observe_served, spend_tap::json::JsonSpendBody, Protocol, UpstreamTruncated,
        UPSTREAM_TRUNCATED_MARKER,
    },
};

const PROMPT_BYTES: usize = 4321;

fn target(provider: &str, upstream_model: &str) -> ServedTarget {
    ServedTarget {
        provider: provider.to_string(),
        model: "an-alias".to_string(),
        upstream_model: upstream_model.to_string(),
        // A passthrough route: not billed, still recorded.
        meters: false,
    }
}

fn unnamed() -> (Arc<UsageHistory>, UsageTaps) {
    let (history, recorder) = HistoryRecorder::standalone(StageTier::Capable);
    let first = Route {
        provider: "own".to_string(),
        adapter: AdapterKind::Anthropic,
        model: "an-alias".to_string(),
        upstream_model: "tier-model".to_string(),
        effort: None,
        service_tier: None,
    };
    let taps = UsageTaps {
        spend: None,
        history: Some(HistoryTap::new(recorder, PROMPT_BYTES, &first)),
    };
    (history, taps)
}

fn named() -> (Arc<UsageHistory>, UsageTaps) {
    let (history, taps) = unnamed();
    taps.set_target(&target("own", "tier-model"));
    (history, taps)
}

fn record(input: u32, output: u32, cache_read: Option<u32>, cache_creation: u32) -> UsageRecord {
    UsageRecord {
        tier: StageTier::Capable,
        prompt_bytes: 4321,
        input,
        output,
        cache_read,
        cache_creation,
        upstream: upstream_identity("own", "tier-model"),
        after_gap: false,
    }
}

fn frame(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

fn start(usage: Value) -> String {
    frame("message_start", json!({"message": {"usage": usage}}))
}

fn text() -> String {
    frame(
        "content_block_delta",
        json!({"delta": {"type": "text_delta", "text": "hello"}}),
    )
}

fn delta(usage: Value) -> String {
    frame("message_delta", json!({"usage": usage}))
}

fn stop() -> String {
    frame("message_stop", json!({"type": "message_stop"}))
}

fn observe(response: Response<Body>, taps: UsageTaps) -> Response<Body> {
    observe_served(
        response,
        Protocol::Anthropic,
        Arc::default(),
        Arc::default(),
        crate::client_attribution::ClientAttribution::UNATTRIBUTED,
        Instant::now(),
        taps,
    )
}

fn sse(status: StatusCode, frames: &[String]) -> Response<Body> {
    let chunks: Vec<_> = frames
        .iter()
        .map(|frame| Ok::<_, axum::Error>(Bytes::from(frame.clone())))
        .collect();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream::iter(chunks)))
        .unwrap()
}

async fn collect(response: Response<Body>) -> Bytes {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
}

/// The records one whole stream leaves, checking its bytes on the way.
async fn streamed(status: StatusCode, frames: &[String]) -> Vec<UsageRecord> {
    let (history, taps) = named();
    let body = collect(observe(sse(status, frames), taps)).await;
    assert_eq!(body, frames.concat());
    history.records()
}

/// The same for a JSON body.
async fn whole(response: Response<Body>) -> Vec<UsageRecord> {
    let (history, taps) = named();
    collect(observe(response, taps)).await;
    history.records()
}

fn message(usage: Value) -> Response<Body> {
    let body = json!({"content": [{"type": "text", "text": "hello"}], "usage": usage});
    Response::new(Body::from(body.to_string()))
}

#[tokio::test]
async fn a_finished_stream_is_recorded_with_its_final_counts() {
    let frames = [
        start(json!({"input_tokens": 1, "output_tokens": 1,
            "cache_read_input_tokens": 200, "cache_creation_input_tokens": 30})),
        text(),
        delta(json!({"input_tokens": 10, "output_tokens": 40})),
        stop(),
    ];
    assert_eq!(
        streamed(StatusCode::OK, &frames).await,
        [record(10, 40, Some(200), 30)]
    );
}

#[tokio::test]
async fn an_unreported_cache_read_stays_unknown() {
    let usage = json!({"input_tokens": 10, "output_tokens": 4});
    let zero = json!({"input_tokens": 10, "output_tokens": 4, "cache_read_input_tokens": 0});
    for (usage, cache_read) in [(usage, None), (zero, Some(0))] {
        let expected = [record(10, 4, cache_read, 0)];
        let frames = [start(json!({})), text(), delta(usage.clone()), stop()];
        assert_eq!(streamed(StatusCode::OK, &frames).await, expected);
        assert_eq!(whole(message(usage)).await, expected);
    }
}

#[tokio::test]
async fn an_unfinished_or_untrusted_stream_is_not_recorded() {
    let head = || start(json!({"input_tokens": 10, "output_tokens": 1}));
    let end = || delta(json!({"output_tokens": 4}));
    let marker = format!(
        "{}\n\n",
        std::str::from_utf8(UPSTREAM_TRUNCATED_MARKER).unwrap()
    );
    let error = frame("error", json!({"error": {"type": "overloaded_error"}}));
    let complete = [head(), text(), end(), stop()];
    assert_eq!(streamed(StatusCode::OK, &complete).await.len(), 1);
    assert_eq!(streamed(StatusCode::BAD_GATEWAY, &complete).await, []);
    for cut in [
        vec![head(), text()],
        vec![head(), text(), end()],
        vec![head(), text(), end(), error],
        vec![head(), text(), marker, end(), stop()],
        vec![head(), text(), delta(json!({"output_tokens": 0})), stop()],
        // A translated turn whose upstream reported nothing: an estimated input.
        vec![head(), delta(json!({"output_tokens": 0})), stop()],
        vec![start(json!({})), text(), end(), stop()],
        vec![head(), text(), delta(json!({})), stop()],
    ] {
        assert_eq!(streamed(StatusCode::OK, &cut).await, [], "{cut:?}");
    }
}

#[tokio::test]
async fn a_client_that_leaves_early_records_nothing_but_one_that_saw_the_end_does() {
    let frames = [
        start(json!({"input_tokens": 10, "output_tokens": 1})),
        text(),
        delta(json!({"output_tokens": 4})),
        stop(),
    ];
    for (read, recorded) in [(2, 0), (4, 1)] {
        let (history, taps) = named();
        let mut body = observe(sse(StatusCode::OK, &frames), taps)
            .into_body()
            .into_data_stream();
        for _ in 0..read {
            body.next().await.unwrap().unwrap();
        }
        assert_eq!(history.records(), [], "nothing before the stream ends");
        drop(body);
        assert_eq!(history.records().len(), recorded, "{read} frames read");
    }
}

#[tokio::test]
async fn a_json_message_is_recorded_only_when_its_own_counts_arrived() {
    let usage = || json!({"input_tokens": 10, "output_tokens": 4});
    assert_eq!(whole(message(usage())).await, [record(10, 4, None, 0)]);

    let mut synthesized = message(usage());
    synthesized.extensions_mut().insert(UpstreamTruncated);
    let mut failed = message(usage());
    *failed.status_mut() = StatusCode::BAD_REQUEST;
    for response in [
        synthesized,
        failed,
        message(json!({"input_tokens": 10, "output_tokens": 0})),
        message(json!({"input_tokens": 10})),
        message(json!({"output_tokens": 4})),
        Response::new(Body::from("{\"usage\": {\"input_tokens\": 10, ")),
    ] {
        assert_eq!(whole(response).await, []);
    }
}

#[tokio::test]
async fn a_json_body_past_the_bound_is_forwarded_but_not_recorded() {
    let body = || {
        let usage = json!({"usage": {"input_tokens": 10, "output_tokens": 4}});
        Body::from(usage.to_string())
    };
    for (bound, recorded) in [(1024, 1), (8, 0)] {
        let (history, taps) = named();
        let tee = JsonSpendBody::with_bound(body(), taps, StatusCode::OK, bound);
        let expected = collect(Response::new(body())).await;
        assert_eq!(collect(Response::new(Body::new(tee))).await, expected);
        assert_eq!(history.records().len(), recorded, "bound {bound}");
    }
}

/// Without billing the tee still hands over each frame as it comes, and keeps
/// the framing the inner body declared.
#[tokio::test]
async fn a_json_body_read_for_history_alone_is_not_held_back() {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
    let frames = stream::unfold(receiver, |mut receiver| async move {
        let frame = receiver.recv().await?;
        Some((Ok::<_, axum::Error>(frame), receiver))
    });
    let (history, taps) = named();
    let response = Response::new(Body::from_stream(frames));
    let mut body = observe(response, taps).into_body().into_data_stream();
    let halves = ["{\"usage\":{\"input_tokens\":3,", "\"output_tokens\":4}}"];
    for half in halves {
        sender.send(Bytes::from(half)).unwrap();
        // The sender is still open: a tee that waited for more would hang.
        assert_eq!(body.next().await.unwrap().unwrap(), half);
    }
    drop(sender);
    assert!(body.next().await.is_none());
    assert_eq!(history.records(), [record(3, 4, None, 0)]);

    let (_, taps) = named();
    let sized = observe(message(json!({})), taps).into_body();
    let plain = message(json!({})).into_body();
    assert!(plain.size_hint().exact().is_some());
    assert_eq!(sized.size_hint().exact(), plain.size_hint().exact());
}

#[tokio::test]
async fn only_the_tiers_own_first_upstream_is_recorded() {
    for (served, recorded) in [
        (Some(target("own", "tier-model")), 1),
        (Some(target("other", "tier-model")), 0),
        (Some(target("own", "pinned-model")), 0),
        (None, 0),
    ] {
        let (history, taps) = unnamed();
        if let Some(served) = &served {
            taps.set_target(served);
        }
        let usage = json!({"input_tokens": 10, "output_tokens": 4});
        collect(observe(message(usage), taps)).await;
        assert_eq!(history.records().len(), recorded, "{served:?}");
    }
}
