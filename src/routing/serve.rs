//! `serve`: how shunt performs one model call libsy asks for while routing
//! (ADR-0005 §3, issue #594).
//!
//! What this module guards is that an internal call is *shunt's* call and not
//! the caller's. Three things follow from that, and each is enforced here
//! rather than left to the caller:
//!
//! * It is made only behind an [`AdmittedContext`], which only the admission
//!   gate can mint. A judge call without one is a bug, not a request.
//! * It carries **no inbound credential**. Every reserved slot is stripped and
//!   both `SHARED_SLOTS` names are removed unconditionally — not by value, the
//!   way [`ShuntCredentials::strip_consumed_slots`] does for a passthrough
//!   relay, because that one deliberately keeps a caller's genuine upstream
//!   credential and would keep it here too. The call then runs on whatever
//!   credential its own target's route injects, which config validation
//!   guarantees exists.
//! * It is bounded end to end. The deadline wraps the whole
//!   dispatch-and-collect future rather than the transport's `.send()`: a
//!   `.send()` timeout stops at headers, so a `200` that then stalls forever
//!   would never fail open. Dropping that future is also what cancels the
//!   upstream request, which is why it is awaited in place and never spawned.
//!
//! Everything else about a chat-model call is deliberately the same as client
//! traffic: the same `[[upstreams]]` failover chain, the same adapters, the
//! same account pools, and the same `shunt.requests` / `shunt.latency` series,
//! separated only by `caller = "router"`. A decision-service call
//! ([`decision`]) is the exception, with no chain, adapter or pool, and not in
//! those series.

pub(crate) mod bounds;
pub(crate) mod decision;
pub(crate) mod gated;
mod overflow;

use std::future::ready;
use std::sync::Mutex;

use axum::http::{HeaderMap, Uri};
use switchyard_libsy::{Call, CallModel, LibsyError};
use switchyard_protocol::{text_response, LlmClientError, LlmResponse, ModelId, Response};
use switchyard_translation::{TranslationEngine, TranslationPolicy, WireFormat};

use crate::auth::slots::{ShuntCredentials, SHARED_SLOTS};
use crate::config::CallBounds;
use crate::proxy::failover::{
    chain::{run_chain, ChainRequest},
    skip_refused_routes, InboundContext,
};
use crate::routing;
use crate::server::AppState;

/// Why a judge call did not produce a verdict, as the closed label set
/// `shunt.router.judge_calls{outcome}` reports (ADR-0005 §7).
///
/// Recorded by the call that failed and read by the drive that wraps it:
/// libsy's `RoutingOutcome` says only that no verdict was available, so the
/// *reason* has to be carried out of band or the metric would have one
/// `fail_open` bucket for five different operational faults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JudgeFailure {
    /// `judge_timeout_ms` elapsed, headers or body.
    Timeout,
    /// The reply passed `judge_max_response_bytes`.
    Oversized,
    /// The chain answered, or failed, with a non-success status — or its body
    /// stream broke part-way through a reply it had already begun, or the
    /// adapter marked the reply `UpstreamTruncated`, which is a failed upstream
    /// rather than a malformed answer. A decision service whose key is unset or
    /// unusable counts here too, although no request is sent.
    UpstreamStatus,
    /// The reply was not JSON, or was not a Messages response. A decision
    /// reply without a usable answer counts here too.
    InvalidReply,
    /// The neutral request could not be encoded, or the reply decoded.
    Translation,
}

impl JudgeFailure {
    /// The metric label. A closed set, documented on
    /// [`crate::routing::judge::JudgeOutcome`] beside the one label that is not
    /// a failure of the call itself.
    pub(crate) fn as_label(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Oversized => "oversized",
            Self::UpstreamStatus => "upstream_error",
            Self::InvalidReply => "invalid_reply",
            Self::Translation => "translation_failed",
        }
    }
}

/// Proof that the request a judge call rides on has cleared inbound auth and
/// the managed-model policy (ADR-0005 §3).
///
/// Unforgeable by construction: the only constructor takes an
/// [`InboundContext`], and the only place one exists is the success path of
/// `check_inbound_auth`. That is the whole point of the type — a judge call
/// spends a gateway-held credential and the judge target's pool quota, so it
/// must be impossible to reach one from a request that was about to be
/// refused. A judge call without an `AdmittedContext` is a bug, not a request.
pub(crate) struct AdmittedContext<'a> {
    /// The advertised id the client asked for. Stamped onto the judge call's
    /// routes as `Route.model` so the adapter renders the id the caller knows.
    router_id: &'a str,
    /// The caller's headers, stripped of every credential slot before they are
    /// sent (see [`judge_headers`]).
    headers: &'a HeaderMap,
    /// The admission that produced this context: it keeps the borrow from
    /// outliving it, and it names the principal a side call is billed to.
    inbound: &'a InboundContext,
}

impl<'a> AdmittedContext<'a> {
    /// Minted only by the admission gate: `inbound` exists only on
    /// `check_inbound_auth`'s success path.
    pub(crate) fn mint(
        inbound: &'a InboundContext,
        headers: &'a HeaderMap,
        router_id: &'a str,
    ) -> Self {
        Self {
            router_id,
            headers,
            inbound,
        }
    }

    /// The requesting principal, whose spend a side call made for this
    /// request lands on. `None` when the request is unmetered.
    pub(crate) fn spend_principal(&self) -> Option<&str> {
        self.inbound.spend_principal()
    }

    /// The advertised id, for the routes this call is dispatched on.
    pub(crate) fn router_id(&self) -> &str {
        self.router_id
    }
}

pub(crate) fn model_call(call: Call) -> switchyard_libsy::Result<CallModel> {
    match call {
        Call::Model(call) => Ok(*call),
        Call::Decision(_) => Err(LibsyError::AlgorithmError {
            message: "this call path serves no decision-service calls".to_string(),
        }),
    }
}

/// Serve one `Step::CallModel` from libsy's driven lane.
///
/// Always answers the call — with the verdict on success and with the typed
/// failure otherwise. What a failure then does is the algorithm's choice,
/// stated on `CallModel::recover_errors`: recovered, it reaches the algorithm's
/// own fallback; not recovered (a custom classifier's judge), `respond` returns
/// it here and `drive` ends with it, and the caller serves the entry's
/// fail-open target.
pub(crate) async fn judge_call(
    state: AppState,
    admitted: &AdmittedContext<'_>,
    call: CallModel,
    bounds: CallBounds,
    failure: &Mutex<Option<JudgeFailure>>,
) -> switchyard_libsy::Result<()> {
    let Some(target) = call.models.first().cloned() else {
        return call.respond(ready(Err(LibsyError::NoTargets))).await;
    };
    let result = dispatch(&state, admitted, &call, &target, bounds, failure).await;
    call.respond(ready(result)).await
}

/// [`judge_call`] for a turn libsy must keep counting when its judge fails: the
/// failure is recorded as usual, but libsy is answered with [`no_verdict`].
///
/// libsy writes an escalated session's strong-turn count only after the judge
/// answered, and an `Err` ends the drive before that. A session whose judge is
/// down would then never reach `strong_max_calls`.
pub(crate) async fn judge_call_or_no_verdict(
    state: AppState,
    admitted: &AdmittedContext<'_>,
    call: CallModel,
    bounds: CallBounds,
    failure: &Mutex<Option<JudgeFailure>>,
) -> switchyard_libsy::Result<()> {
    let Some(target) = call.models.first().cloned() else {
        return call.respond(ready(Err(LibsyError::NoTargets))).await;
    };
    let result = dispatch(&state, admitted, &call, &target, bounds, failure).await;
    call.respond(ready(Ok(result.unwrap_or_else(|_| no_verdict()))))
        .await
}

/// A reply that holds no verdict, standing in for a call that failed or was
/// never made. libsy reads it as an ambiguous judgement, never as a release.
pub(crate) fn no_verdict() -> Response {
    Response {
        llm_response: LlmResponse::Agg(text_response(None, "no verdict")),
        metadata: None,
        upstream_headers: HeaderMap::new(),
    }
}

/// Everything between the promise and its answer, so `judge_call` above is
/// just "fulfil whatever this returns".
async fn dispatch(
    state: &AppState,
    admitted: &AdmittedContext<'_>,
    call: &CallModel,
    target: &ModelId,
    bounds: CallBounds,
    failure: &Mutex<Option<JudgeFailure>>,
) -> switchyard_libsy::Result<Response> {
    let engine = TranslationEngine::default();
    let policy = TranslationPolicy::default();
    let mut body = match judge_body(&engine, &policy, call) {
        Ok(body) => body,
        Err(message) => {
            return Err(client_call(
                target,
                failure,
                JudgeFailure::Translation,
                LlmClientError::RequestTranslation(message),
            ))
        }
    };
    // The originating turn's `client_kind`, but never `managed`: a judge call
    // is shunt's own traffic, which no client exporter reports, so it belongs
    // on the `managed = "false"` side of the dedupe rule whatever credential
    // the turn it serves presented (`docs/otlp-client-attribution.md`).
    body.set_attribution(crate::client_attribution::ClientAttribution::new(
        admitted.headers,
        false,
    ));
    let mut headers = judge_headers(state, admitted.headers);
    let routes = skip_refused_routes(
        state,
        routing::resolve_target_chain(&state.config, target.as_str(), admitted.router_id),
        &mut headers,
    );
    // `/v1/messages` because the judge request *is* a Messages request: the
    // codec emits that shape and the adapters route on this path exactly as
    // they do for a client turn.
    let uri = Uri::from_static("/v1/messages");
    // The judge call itself rides a principal-less internal context — it is
    // never admitted or enforced on its own — but its cost is the requesting
    // caller's, billed here once the reply is collected.
    let inbound = InboundContext::internal();
    let spend = crate::stream_metrics::SpendTap::for_request(state, admitted.spend_principal());
    // The deadline wraps dispatch *and* collection. Awaited in place, never
    // spawned: dropping this future on elapse is what cancels the upstream
    // request, and a spawned task would keep running with nothing to answer.
    let collected = tokio::time::timeout(bounds.judge_timeout, async {
        let outcome = run_chain(ChainRequest {
            state: state.clone(),
            routes,
            uri: &uri,
            base_headers: &headers,
            inbound: &inbound,
            body,
            requested_model: admitted.router_id,
            router_stamp: None,
            caller: "router",
            // The cap, at the point the adapter would otherwise buffer the
            // whole reply to rewrite its `model`. `collect_bounded` below
            // stays as defence in depth: it bounds the relayed stream, which
            // is the path an adapter that buffers nothing takes. No idle gap:
            // the whole judge call is already under `judge_timeout_ms`.
            response_bounds: crate::adapters::ResponseBounds {
                max_bytes: Some(bounds.judge_max_response_bytes),
                idle: None,
            },
        })
        .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            // An upstream body the adapter refused *before* buffering it is
            // the byte cap biting, not a failed upstream: it has to report the
            // bound the operator wrote, exactly as the collector below does for
            // a reply that reached this far.
            Err(error) => {
                return Err(match error.body_too_large() {
                    Some(too_large) => (
                        JudgeFailure::Oversized,
                        LlmClientError::InvalidResponse {
                            source: Box::new(too_large),
                        },
                    ),
                    None => (
                        JudgeFailure::UpstreamStatus,
                        LlmClientError::UpstreamHttp {
                            status: error.status(),
                            body: error.message().to_string(),
                            headers: Box::default(),
                        },
                    ),
                })
            }
        };
        if let Some(tap) = &spend {
            tap.set_target(&outcome.target);
        }
        // A Responses target answers an upstream that ended before
        // `response.completed` with a whole-looking message, marked. The bytes
        // parse, so without the mark a cut reply is accepted as a verdict —
        // or, when the verdict itself was cut, recorded as `invalid_reply`
        // for what was a dropped connection (issue #635). It is the same
        // transport fault a body broken mid-read is below.
        if outcome
            .response
            .extensions()
            .get::<crate::stream_metrics::UpstreamTruncated>()
            .is_some()
        {
            return Err((
                JudgeFailure::UpstreamStatus,
                LlmClientError::Transport {
                    source: Box::new(std::io::Error::other(
                        "the judge reply ended before its terminal event",
                    )),
                },
            ));
        }
        let status = outcome.status;
        let bytes = bounds::collect_bounded(
            outcome.response.into_body(),
            bounds.judge_max_response_bytes,
        )
        .await
        .map_err(|error| match error {
            bounds::CollectError::Oversized(oversized) => (
                JudgeFailure::Oversized,
                LlmClientError::InvalidResponse {
                    source: Box::new(oversized),
                },
            ),
            // The connection broke part-way through the reply. Recording it
            // as `InvalidReply` — which is what the truncated bytes would
            // have produced once their JSON parse failed — would name the
            // judge's answer as malformed when the transport is what failed,
            // and leave an operator reading `invalid_reply` in the metric for
            // a network fault.
            bounds::CollectError::Transport(source) => (
                JudgeFailure::UpstreamStatus,
                LlmClientError::Transport {
                    source: Box::new(source),
                },
            ),
        })?;
        if let Some(tap) = &spend {
            tap.bill_json(status, &bytes);
        }
        if !status.is_success() {
            // Collected first, and under the same cap: the error body is what
            // makes an upstream refusal diagnosable, and it is no more trusted
            // than a success body.
            return Err((
                JudgeFailure::UpstreamStatus,
                LlmClientError::UpstreamHttp {
                    status,
                    body: String::from_utf8_lossy(&bytes).into_owned(),
                    headers: Box::default(),
                },
            ));
        }
        Ok(bytes)
    })
    .await;
    let bytes = match collected {
        Ok(Ok(bytes)) => bytes,
        Ok(Err((kind, error))) => return Err(client_call(target, failure, kind, error)),
        Err(elapsed) => {
            return Err(client_call(
                target,
                failure,
                JudgeFailure::Timeout,
                LlmClientError::Timeout {
                    source: Box::new(elapsed),
                },
            ))
        }
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return Err(client_call(
                target,
                failure,
                JudgeFailure::InvalidReply,
                LlmClientError::InvalidResponse {
                    source: Box::new(error),
                },
            ))
        }
    };
    let decoded = engine.decode_response(WireFormat::AnthropicMessages, &value, &policy);
    let aggregate = match decoded {
        Ok(decoded) => decoded.response,
        Err(error) => {
            return Err(client_call(
                target,
                failure,
                JudgeFailure::Translation,
                LlmClientError::ResponseTranslation(error.to_string()),
            ))
        }
    };
    Ok(Response {
        llm_response: LlmResponse::Agg(aggregate),
        metadata: None,
        // Deliberately empty: the judge's upstream headers are shunt's own
        // exchange with the judge provider and belong to no client response.
        upstream_headers: HeaderMap::new(),
    })
}

/// Encode the neutral request libsy handed over as an Anthropic Messages body.
///
/// Forces `stream` off. The codec does not set it, but the field is the one
/// difference between a reply this path can parse and a stream it cannot: a
/// judge answer is collected whole, and ADR-0005 §3 says judge calls are
/// non-streaming.
fn judge_body(
    engine: &TranslationEngine,
    policy: &TranslationPolicy,
    call: &CallModel,
) -> Result<crate::request::RequestBody, String> {
    let encoded = engine
        .encode_request(
            WireFormat::AnthropicMessages,
            &call.request.llm_request,
            policy,
        )
        .map_err(|error| error.to_string())?;
    let mut value = encoded.body;
    if let Some(object) = value.as_object_mut() {
        object.remove("stream");
    }
    let raw = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    let mut body = crate::request::RequestBody::parse(raw).map_err(|error| error.to_string())?;
    // Normalized exactly as a client body is, so the judge request cannot be
    // rejected by a rule client traffic is already held to.
    crate::proxy::normalize_request_body(&mut body);
    Ok(body)
}

/// The caller's headers with every inbound credential slot removed.
///
/// Three removals, and the middle one is the one that is easy to get wrong:
///
/// * [`ShuntCredentials::strip_reserved_slots`] — the fixed `x-shunt-*` names,
///   `cookie`, and the configured `[server.auth]`/`[server.admin]` headers.
/// * Both [`SHARED_SLOTS`] names (`authorization`, `x-api-key`),
///   **unconditionally**. Not `strip_consumed_slots`: that one judges by value
///   so a passthrough relay keeps the caller's genuine upstream credential —
///   exactly the credential that must not travel here, because it was
///   presented for the answer provider's origin and this call goes to the
///   judge's.
/// * `anthropic-beta` and `content-length`. The beta set is the caller's
///   negotiated feature list for their own turn and has nothing to do with the
///   judge's packaged request; the length describes a body that no longer
///   exists.
pub(crate) fn judge_headers(state: &AppState, caller: &HeaderMap) -> HeaderMap {
    let mut headers = caller.clone();
    ShuntCredentials::from_state(state).strip_reserved_slots(&mut headers);
    for slot in SHARED_SLOTS {
        headers.remove(slot);
    }
    headers.remove("anthropic-beta");
    headers.remove("content-length");
    // The compaction mark is the client turn's: judge and advisor calls never
    // carry it, so their handshakes never advance the conversation's window.
    headers.remove(crate::routing::context::CONTEXT_COMPACTED_HEADER);
    headers
}

/// Record the failure kind and wrap the client error as libsy's own.
///
/// One place, so a new error path cannot reach `respond` without also landing
/// in the metric — the label set is closed precisely because every producer
/// goes through here.
fn client_call(
    target: &ModelId,
    failure: &Mutex<Option<JudgeFailure>>,
    kind: JudgeFailure,
    source: LlmClientError,
) -> LibsyError {
    *failure
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(kind);
    LibsyError::ClientCall {
        target: target.clone(),
        source,
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod truncated_judge_tests;
