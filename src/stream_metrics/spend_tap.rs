//! Served-response spend metering for `[server.spend]` (issue #728).
//!
//! A [`SpendTap`] rides along with one served `/v1/messages` response and adds
//! that response's priced usage to the principal's counters once, when the
//! body ends. It is passive in the same sense as the rest of this module: every
//! byte is forwarded exactly as it was polled, at the moment it was polled, and
//! nothing the tap does can fail or truncate the response it meters.
//!
//! - A streamed response is read by [`StreamSpend`], fed the complete SSE
//!   frames the observer already splits. Anthropic's `message_delta` usage is
//!   cumulative, so a later value replaces an earlier one per field. When the
//!   upstream's final output count never arrives — the stream was cut, the
//!   client hung up, or a translating adapter synthesized the end after a cut
//!   (the [`UPSTREAM_TRUNCATED_MARKER`]) — the output is billed at a floor of
//!   one token per [`CHARS_PER_TOKEN`] characters of delta text the client was
//!   sent.
//! - A non-streamed response is read by [`JsonSpendBody`], a bounded tee:
//!   it keeps at most [`json::MAX_JSON_TEE_BYTES`] of the body for an end-of-body
//!   `usage` parse, and bills a floor from the byte count when the body was
//!   larger than that, cut, or carried no readable `usage`.
//!
//! A streamed inbound Codex endpoint turn speaks the OpenAI Responses protocol
//! instead; [`StreamSpend`] reads it in its Responses mode ([`responses`]),
//! which bills the terminal `response.usage` with the cached tokens split out
//! of the input. Responses reports input only at completion, so a turn that
//! ends without it — the client closed the socket, a `response.create`
//! replaced it, or the upstream stream broke — bills an input estimate over the
//! retained request body ([`RequestBody`]) plus the delivered-output floor. The
//! estimate is made lazily, at settle time, on the blocking pool, and only for
//! such a turn: a turn that reports its input never tokenizes its request.
//!
//! Only a `2xx` response is billed; an error the upstream answered with costs
//! nothing. A response metered elsewhere — the gated capture, for one — is
//! served with no tap at all, which is how a caller switches this hook off.
//!
//! The same two readers also feed the usage history of a `cache_aware` stage
//! router ([`history`]), with or without billing.

use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{body::Bytes, http::StatusCode};
use serde::Deserialize;

use super::{Protocol, UPSTREAM_TRUNCATED_MARKER};
use crate::{
    compression::BodyEncoding,
    gateway::{
        spend::{
            meter::{now_secs, RequestUsage},
            pricing::PriceTable,
        },
        store::GatewayStores,
    },
    proxy::spend_gate::ServedTarget,
};

mod history;
mod json;
mod oversized;
mod responses;

pub(crate) use history::{HistoryTap, UsageTaps};
use json::json_usage;
pub(in crate::stream_metrics) use json::JsonSpendBody;
pub(in crate::stream_metrics) use oversized::OversizedTail;

/// Characters of delivered text billed as one output token when the upstream's
/// own count is missing — the reference gateway's estimate.
const CHARS_PER_TOKEN: u64 = 4;

/// The served-response spend hook for one request.
///
/// Cheap to clone (`Arc`s and a refcounted body); the clones share one
/// [`ServedTarget`] slot, so a committed stream can name its winner after the
/// observer was built.
#[derive(Clone)]
pub(crate) struct SpendTap {
    stores: Arc<GatewayStores>,
    prices: Arc<PriceTable>,
    principal: Arc<str>,
    target: Arc<Mutex<Option<ServedTarget>>>,
    /// The Responses request a usage-less turn estimates its input from;
    /// `None` on `/v1/messages`, whose `message_start` reports the input.
    request: Option<RequestBody>,
}

/// A Codex endpoint turn's request body, kept (a refcount, not a copy) for the
/// input estimate of a turn that ends without reported usage.
#[derive(Clone)]
pub(crate) struct RequestBody {
    bytes: Bytes,
    encoding: BodyEncoding,
    /// The request size limit, which also caps a zstd body's decode.
    max_bytes: usize,
}

#[cfg(test)]
thread_local! {
    /// Input estimates made on this thread: the seam that shows a turn which
    /// reports its usage never runs the estimator.
    static ESTIMATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl RequestBody {
    /// The estimated input tokens. Blocking work — a zstd decode and a
    /// tokenizer pass — so it runs off the async executor. A body that does
    /// not decode or parse estimates zero.
    fn estimate_input_tokens(&self) -> u64 {
        #[cfg(test)]
        ESTIMATES.with(|estimates| estimates.set(estimates.get() + 1));
        let decoded;
        let json = match self.encoding {
            BodyEncoding::Zstd => {
                match crate::compression::decode_zstd_blocking(&self.bytes, self.max_bytes) {
                    Ok(Some(body)) => {
                        decoded = body;
                        &decoded
                    }
                    Ok(None) | Err(_) => return 0,
                }
            }
            // An undecodable coding is tried as plain JSON, as the model label is.
            BodyEncoding::Identity | BodyEncoding::Other => &self.bytes,
        };
        crate::count_tokens::count_responses_input_tokens(json)
    }
}

impl SpendTap {
    /// The tap for a request, or `None` when nothing is metered: no
    /// `[server.spend]`, or no principal (an all-passthrough chain, where the
    /// caller pays the upstream with their own credential).
    pub(crate) fn for_request(
        state: &crate::server::AppState,
        principal: Option<&str>,
    ) -> Option<Self> {
        state.config.server.spend.as_ref()?;
        Some(Self {
            stores: state.gateway_stores.clone(),
            prices: state.spend_prices.clone(),
            principal: Arc::from(principal?),
            target: Arc::default(),
            request: None,
        })
    }

    /// Keeps a Responses turn's request body for the floor's input estimate.
    /// `encoding` is the request's `content-encoding`; `max_bytes` caps a zstd
    /// body's decode.
    pub(crate) fn with_request_body(
        mut self,
        bytes: Bytes,
        encoding: BodyEncoding,
        max_bytes: usize,
    ) -> Self {
        self.request = Some(RequestBody {
            bytes,
            encoding,
            max_bytes,
        });
        self
    }

    /// Names the upstream that served the turn. Until this is called nothing
    /// is billed: a committed stream that never selected a winner served no
    /// upstream's output.
    ///
    /// A target whose `meters` is false (a passthrough route, paid
    /// with the caller's own credential, or a `noop` one) clears the target
    /// and the call is not billed — decided at the winner, not at admission,
    /// because a request admitted against an injecting envelope can still be
    /// served by a passthrough route.
    pub(crate) fn set_target(&self, target: &ServedTarget) {
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) =
            target.meters.then(|| target.clone());
    }

    /// Bills a whole, already-collected JSON reply — a judge answer or a
    /// gated turn's message — under the non-streamed rule: its `usage`, or a
    /// byte floor when that is unreadable. Only a `2xx` reply is billed.
    pub(crate) fn bill_json(&self, status: StatusCode, body: &[u8]) {
        if status.is_success() {
            self.record(&json_usage(Some(body), body.len() as u64, false));
        }
    }

    /// Bills already-collected SSE bytes — a gated turn's captured stream,
    /// whole or cut — under the streamed rule, so a capture that never got
    /// its final usage bills the delivered-text floor. A partial trailing
    /// frame is ignored.
    pub(crate) fn bill_sse(&self, status: StatusCode, mut bytes: &[u8]) {
        let mut spend = StreamSpend::new(self.clone());
        while let Some((boundary, delimiter)) = super::find_boundary(bytes) {
            spend.observe_frame(&bytes[..boundary]);
            bytes = &bytes[boundary + delimiter..];
        }
        spend.settle(status);
    }

    /// Records `usage`; with `estimate`, its input is first replaced by the
    /// estimate over the retained request body (a turn with none bills as is).
    /// The one place the input estimate is computed.
    fn record_estimating_input(self, usage: RequestUsage, estimate: bool) {
        let Some(request) = self.request.clone().filter(|_| estimate) else {
            self.record(&usage);
            return;
        };
        let bill = move || {
            let mut usage = usage;
            usage.tokens.input_tokens = request.estimate_input_tokens();
            self.record(&usage);
        };
        // Settling runs on the stream's poll or drop, inside the runtime, and
        // tokenizing a long conversation would stall that worker.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(bill)),
            Err(_) => bill(),
        }
    }

    /// Prices `usage` on the target and adds it to the principal's counters.
    /// Never panics into the response: a failure inside the meter is caught,
    /// logged, and the response it was metering carries on.
    fn record(&self, usage: &RequestUsage) {
        if *usage == RequestUsage::default() {
            return;
        }
        let Some(target) = self
            .target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let now = now_secs();
        let metered = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let meter = self.stores.spend.meter();
            let cost = meter.cost(
                &self.prices,
                &target.provider,
                &target.model,
                &target.upstream_model,
                usage,
            );
            meter.record(&self.principal, now, cost);
        }));
        if metered.is_err() {
            tracing::warn!(
                principal = %self.principal,
                provider = %target.provider,
                "spend meter failed; this response is not metered"
            );
        }
    }
}

/// The usage fields of an Anthropic usage block that cost money. Unknown
/// fields (`cache_creation`, `service_tier`, …) are ignored, and a field the
/// block omits or nulls leaves the running value alone.
#[derive(Debug, Default, Deserialize)]
struct UsageFields {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    server_tool_use: Option<ServerToolUse>,
}

#[derive(Debug, Default, Deserialize)]
struct ServerToolUse {
    web_search_requests: Option<u64>,
}

impl UsageFields {
    /// Overwrites each field of `usage` this block reports.
    fn apply_to(&self, usage: &mut RequestUsage) {
        let tokens = &mut usage.tokens;
        for (slot, value) in [
            (&mut tokens.input_tokens, self.input_tokens),
            (&mut tokens.output_tokens, self.output_tokens),
            (
                &mut tokens.cache_read_input_tokens,
                self.cache_read_input_tokens,
            ),
            (
                &mut tokens.cache_creation_input_tokens,
                self.cache_creation_input_tokens,
            ),
            (
                &mut usage.web_search_requests,
                self.server_tool_use
                    .as_ref()
                    .and_then(|tool| tool.web_search_requests),
            ),
        ] {
            if let Some(value) = value {
                *slot = value;
            }
        }
    }
}

#[derive(Deserialize)]
struct MessageStart {
    message: UsageHolder,
}

#[derive(Deserialize)]
struct UsageHolder {
    usage: Option<UsageFields>,
}

#[derive(Deserialize)]
struct BlockDelta<'a> {
    #[serde(borrow)]
    delta: DeltaText<'a>,
}

/// The delta fields that carry generated output: `text_delta`,
/// `input_json_delta`, and `thinking_delta`. Borrowed when the JSON string has
/// no escapes, so counting a delta usually allocates nothing.
#[derive(Deserialize)]
struct DeltaText<'a> {
    #[serde(borrow, default)]
    text: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow, default)]
    partial_json: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow, default)]
    thinking: Option<std::borrow::Cow<'a, str>>,
}

/// One billed token per [`CHARS_PER_TOKEN`] units, rounding up.
fn floor_tokens(units: u64) -> u64 {
    units.div_ceil(CHARS_PER_TOKEN)
}

/// Spend accounting over one streamed response, Anthropic or Responses.
///
/// A frame larger than the observer's parse cap is skipped without being
/// seen here, so its text does not count toward the floor. An Anthropic usage
/// rides on small frames and still counts; a Responses terminal frame carries
/// the whole output ahead of its usage, so the observer hands the end of an
/// oversized one to [`StreamSpend::observe_oversized`], which recovers the
/// usage from that bounded window or leaves the turn at the floor.
pub(super) struct StreamSpend {
    taps: UsageTaps,
    protocol: Protocol,
    usage: RequestUsage,
    /// Whether a `message_delta` (or a Responses terminal) reported
    /// `output_tokens`: the upstream's own
    /// final count, which the floor never overrides unless the stream was
    /// marked truncated.
    output_reported: bool,
    /// Whether a usage block reported `input_tokens`. Without one a Responses
    /// turn bills the request's estimated input.
    input_reported: bool,
    /// Whether an Anthropic usage block reported `cache_read_input_tokens`.
    cache_read_reported: bool,
    /// Whether the stream reached its Anthropic `message_stop`.
    stopped: bool,
    truncated: bool,
    delivered_chars: u64,
}

impl StreamSpend {
    /// The Anthropic Messages accounting.
    pub(super) fn new(taps: impl Into<UsageTaps>) -> Self {
        Self::for_protocol(taps, Protocol::Anthropic)
    }

    pub(super) fn for_protocol(taps: impl Into<UsageTaps>, protocol: Protocol) -> Self {
        Self {
            taps: taps.into(),
            protocol,
            usage: RequestUsage::default(),
            output_reported: false,
            input_reported: false,
            cache_read_reported: false,
            stopped: false,
            truncated: false,
            delivered_chars: 0,
        }
    }

    /// Reads one complete SSE frame. Malformed JSON is skipped: the frame was
    /// still relayed, and the floor covers output whose usage never parsed.
    pub(super) fn observe_frame(&mut self, frame: &[u8]) {
        if frame == UPSTREAM_TRUNCATED_MARKER {
            self.truncated = true;
            return;
        }
        let (event, data) = super::event_and_data(frame);
        let Some(data) = data else {
            return;
        };
        if matches!(self.protocol, Protocol::Responses) {
            match responses::observe(event, data) {
                responses::Observed::Delivered(chars) => {
                    self.delivered_chars = self.delivered_chars.saturating_add(chars);
                }
                responses::Observed::Usage(usage) => self.apply_responses_usage(&usage),
                responses::Observed::Nothing => {}
            }
            return;
        }
        match event {
            Some(b"content_block_delta") => {
                if let Ok(frame) = serde_json::from_slice::<BlockDelta<'_>>(data) {
                    let delta = frame.delta;
                    let chars = [delta.text, delta.partial_json, delta.thinking]
                        .iter()
                        .flatten()
                        .map(|text| text.chars().count() as u64)
                        .sum::<u64>();
                    self.delivered_chars = self.delivered_chars.saturating_add(chars);
                }
            }
            Some(b"message_start") => {
                if let Ok(MessageStart {
                    message: UsageHolder { usage: Some(usage) },
                }) = serde_json::from_slice(data)
                {
                    self.apply_usage(&usage);
                }
            }
            Some(b"message_delta") => {
                if let Ok(UsageHolder { usage: Some(usage) }) = serde_json::from_slice(data) {
                    self.output_reported |= usage.output_tokens.is_some();
                    self.apply_usage(&usage);
                }
            }
            Some(b"message_stop") => self.stopped = true,
            _ => {}
        }
    }

    fn apply_usage(&mut self, usage: &UsageFields) {
        self.input_reported |= usage.input_tokens.is_some();
        self.cache_read_reported |= usage.cache_read_input_tokens.is_some();
        usage.apply_to(&mut self.usage);
    }

    fn apply_responses_usage(&mut self, usage: &responses::UsageFields) {
        self.input_reported |= usage.reports_input();
        self.output_reported |= usage.apply_to(&mut self.usage);
    }

    /// Starts a tail window over an oversized frame the observer is about to
    /// skip; `None` for a protocol whose usage never rides on a large frame.
    pub(super) fn begin_oversized(&self, prefix: &[u8]) -> Option<OversizedTail> {
        matches!(self.protocol, Protocol::Responses).then(|| OversizedTail::begin(prefix))
    }

    /// Reads the usage out of a skipped oversized frame's tail, when it holds
    /// one; otherwise the turn bills as it would have before.
    pub(super) fn observe_oversized(&mut self, tail: &OversizedTail) {
        if let Some(usage) = tail.usage() {
            self.apply_responses_usage(&usage);
        }
    }

    /// What this stream costs: the reported usage, with the output raised to
    /// the delivered-text floor when the final count is missing, was
    /// synthesized after a cut, or is zero.
    ///
    /// A reported zero is not a count for a stream that delivered text — a
    /// translating adapter that ends the turn on an emulated stop sequence
    /// reports `output_tokens: 0` because the upstream's usage never arrived
    /// — and when no text was delivered the floor is zero anyway, so a real
    /// zero still bills zero. A nonzero final count on a stream not marked
    /// truncated is billed as reported; a truncated stream, or one whose final
    /// count never arrived, still bills at least the floor.
    fn billable(&self) -> RequestUsage {
        let mut usage = self.usage;
        if !self.output_reported || self.truncated || usage.tokens.output_tokens == 0 {
            let floor = floor_tokens(self.delivered_chars);
            usage.tokens.output_tokens = usage.tokens.output_tokens.max(floor);
        }
        usage
    }

    /// Bills the stream once, however it ended, and records it in the session's
    /// usage history when its own final usage arrived. `status` is the status
    /// the response opened with; a non-`2xx` stream does neither.
    ///
    /// A Responses turn whose usage never reported its input bills the
    /// request's estimated input (see `SpendTap::record_estimating_input`).
    pub(super) fn settle(self, status: StatusCode) {
        if !status.is_success() {
            return;
        }
        if let (Some(history), Some(usage)) = (&self.taps.history, self.reported_usage()) {
            history.record(&usage);
        }
        let usage = self.billable();
        let estimate = matches!(self.protocol, Protocol::Responses) && !self.input_reported;
        if let Some(spend) = self.taps.spend {
            spend.record_estimating_input(usage, estimate);
        }
    }
}

#[cfg(test)]
mod estimate_tests;
#[cfg(test)]
mod tests;
