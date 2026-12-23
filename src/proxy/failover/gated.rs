//! The request side of buffer-and-replay: running a gated drive inside
//! `forward` and turning its decision into a response (ADR-0005 §4, issue
//! #596).
//!
//! Split out of `failover.rs` so the client path reads the same as before: a
//! gated entry's turn enters [`consult`] where an ungated one enters
//! `routing::driven::drive`, and leaves with one of three things. A
//! [`routing::driven::GatedDecision::Dispatch`] rewrites the chain (and, for a
//! REDO, the body) and the ordinary dispatch below `forward` carries on,
//! router headers and all. A replay or a failure is answered from here, by
//! [`finish`], *after* `forward` has recorded the router decision — the
//! counters describe what the turn was served as, and a replayed turn is a
//! served turn.
//!
//! Every response built here carries both router headers. On a replay they are
//! the only way a client can tell a retained turn from a live one
//! (`escalation_weak`, `advisor_approve`, …), and a `gated_error` names why the
//! turn it asked for never arrived.

use std::time::Instant;

use axum::http::{header::CONTENT_LENGTH, HeaderMap, StatusCode, Uri};
use serde_json::Value;

use super::{observe_response, stamp_router_headers, InboundContext, OwnedRouterStamp, ServedBy};
use crate::proxy::{spend_gate::ServedTarget, ForwardError};
use crate::request::RequestBody;
use crate::routing::{
    self,
    driven::{DrivenEntry, GatedDecision},
    outcome::RouterOutcome,
    serve::{
        gated::{GatedRequest, RetainedTurn},
        AdmittedContext,
    },
    Route,
};
use crate::server::AppState;

/// The admitted request a gated drive rides on, borrowed from `forward`.
pub(super) struct GatedTurn<'a> {
    pub(super) state: &'a AppState,
    pub(super) entry: &'a DrivenEntry,
    pub(super) uri: &'a Uri,
    /// The caller's original headers: the session metadata libsy keys on, and
    /// what [`AdmittedContext`] strips for a judge call.
    pub(super) headers: &'a HeaderMap,
    /// Post-admission headers and context: what the gated call dispatches on.
    pub(super) base_headers: &'a HeaderMap,
    pub(super) inbound: &'a InboundContext,
    pub(super) requested_model: &'a str,
}

/// A gated turn that is answered without a live dispatch.
pub(super) enum GatedExit {
    Replay {
        turn: RetainedTurn,
        stamp: OwnedRouterStamp,
    },
    Fail {
        response: axum::response::Response,
        message: String,
        relayed_status: bool,
        stamp: OwnedRouterStamp,
    },
}

/// Drive a gated entry and apply its decision to the request.
///
/// `outcome` is rewritten to the verdict so the router-decision counter and
/// both headers report it; `routes` and `body` are rewritten only for a live
/// dispatch. `None` means `forward` dispatches as usual.
pub(super) async fn consult(
    turn: GatedTurn<'_>,
    body: &mut RequestBody,
    routes: &mut Vec<Route>,
    outcome: &mut RouterOutcome,
) -> Option<GatedExit> {
    let router_id = outcome.model.clone();
    let admitted = AdmittedContext::mint(turn.inbound, turn.headers, &router_id);
    let request = GatedRequest {
        state: turn.state,
        uri: turn.uri,
        base_headers: turn.base_headers,
        inbound: turn.inbound,
        body: &*body,
        requested_model: turn.requested_model,
        router_id: &router_id,
    };
    let decision =
        routing::driven::drive_gated(turn.state, &admitted, turn.entry, &request, turn.headers)
            .await;
    let (target, source, judge_outcome) = match &decision {
        GatedDecision::Replay {
            target,
            source,
            judge_outcome,
            ..
        }
        | GatedDecision::Dispatch {
            target,
            source,
            judge_outcome,
            ..
        } => (target.clone(), *source, *judge_outcome),
        GatedDecision::Fail {
            target,
            source,
            judge_outcome,
            ..
        } => (target.clone(), *source, *judge_outcome),
    };
    outcome.target.clone_from(&target);
    outcome.source = source;
    // Recorded only when a judge was actually asked (or an earlier verdict
    // held): a turn the algorithm served without a review is not a judge call,
    // and counting it would inflate the series `max_judge_calls` is tuned by.
    if let Some(judge_outcome) = judge_outcome {
        crate::metrics::record_judge_call(&router_id, turn.entry.algorithm_label(), judge_outcome);
    }
    // Labels only — never the verdict text or any message content.
    tracing::info!(
        router = %router_id,
        algorithm = turn.entry.algorithm_label(),
        outcome = judge_outcome.unwrap_or("none"),
        source = source.as_label(),
        "drove the router's gated turn"
    );
    let stamp = OwnedRouterStamp {
        routed_model: target,
        source: source.as_label(),
    };
    match decision {
        GatedDecision::Replay { turn, .. } => Some(GatedExit::Replay { turn, stamp }),
        GatedDecision::Fail {
            response,
            message,
            relayed_status,
            ..
        } => Some(GatedExit::Fail {
            response,
            message,
            relayed_status,
            stamp,
        }),
        GatedDecision::Dispatch { target, append, .. } => {
            *routes = routing::resolve_target_chain(&turn.state.config, &target, &router_id);
            if !append.is_empty() {
                // The REDO turn: the caller's own messages with the discarded
                // turn's echo and the advisor's plan appended. It is a live
                // dispatch whose headers are the first the client sees — the
                // discarded turn was never sent.
                body.mutate(|request| append_messages(request, append));
            }
            None
        }
    }
}

/// Answer a replayed or failed gated turn.
pub(super) async fn finish(
    exit: GatedExit,
    started_at: Instant,
    attribution: crate::client_attribution::ClientAttribution,
    requested_safeguards: &[String],
    max_body_bytes: usize,
) -> Result<(StatusCode, axum::response::Response), ForwardError> {
    match exit {
        GatedExit::Replay { turn, stamp } => {
            let mut response = axum::response::Response::new(axum::body::Body::from(turn.body));
            *response.status_mut() = turn.status;
            *response.headers_mut() = turn.headers;
            if let Some(coding) = turn.coding {
                response.extensions_mut().insert(coding);
            }
            // The retained bytes are served whole, so the length is the
            // body's own; an upstream length describing a different encoding
            // of the same turn would contradict them.
            response.headers_mut().remove(CONTENT_LENGTH);
            stamp_router_headers(&mut response, &stamp);
            if turn.synthesized {
                // Captured through the committed streaming chain, which ran
                // the safeguard synthesis inside its own stream, so the
                // retained bytes already carry it; a second pass would add it
                // twice. The stream observer did not run there — the caller
                // might never have received the turn — so it runs here, on
                // the replay, like every other one.
                let response = crate::stream_metrics::observe_response(
                    response,
                    crate::stream_metrics::Protocol::Anthropic,
                    turn.provider,
                    turn.model,
                    attribution,
                    started_at,
                );
                return Ok((turn.status, response));
            }
            // The same observers a live turn passes through: safeguard
            // synthesis and the stream metrics see the replay exactly as they
            // would have seen the frames live.
            Ok(observe_response(
                turn.status,
                response,
                ServedBy {
                    provider: turn.provider,
                    model: turn.model,
                    // Unmetered here: a gated turn is billed at its capture
                    // (issue #728, T004), which also covers a captured turn
                    // that is discarded rather than replayed.
                    taps: crate::stream_metrics::UsageTaps::default(),
                },
                attribution,
                started_at,
                requested_safeguards,
                max_body_bytes,
            )
            .await)
        }
        GatedExit::Fail {
            mut response,
            message,
            relayed_status,
            stamp,
        } => {
            stamp_router_headers(&mut response, &stamp);
            if relayed_status {
                Ok((response.status(), response))
            } else {
                Err(ForwardError::new(message, Box::new(response)))
            }
        }
    }
}

/// The committed streaming chain for a gated capture, when the live path
/// would take it: a streaming turn on a multi-route chain with an HTTP
/// Responses route (`super::super::chain_stream::chain_stream_applies`).
///
/// The Responses adapter commits a synthetic `200` before it sends, so under
/// the ordered loop of `chain::run_chain` a first route that fails before its
/// headers surfaces only as an in-stream `error` frame, the chain never
/// advances, and the capture reads a cut turn. Live, `forward` sends that
/// shape through `forward_chain_stream`, which runs the failover inside the
/// committed stream; the gated turn is the same answer dispatch (ADR-0005
/// §3), so it takes the same path. `None` means the ordered loop applies.
///
/// The turn this returns has passed through the chain stream's own safeguard
/// synthesis but not its stream observer, which runs on the replay instead
/// (see [`finish`]). The winning upstream is known only once the body has
/// been read, from the [`crate::proxy::chain_stream::ChainStreamWinner`]
/// extension on the response.
pub(crate) async fn committed_stream(
    request: &GatedRequest<'_>,
    routes: &[Route],
) -> Option<Result<super::chain::ChainSuccess, ForwardError>> {
    if !crate::proxy::chain_stream::chain_stream_applies(request.state, routes, request.body) {
        return None;
    }
    let first = routes.first()?;
    let outcome = crate::proxy::chain_stream::forward_chain_stream(
        crate::proxy::chain_stream::ChainStreamRequest {
            state: request.state.clone(),
            primary_origin: super::chain::primary_origin(request.state, routes),
            routes: routes.to_vec(),
            uri: request.uri.clone(),
            base_headers: request.base_headers.clone(),
            inbound: request.inbound.clone(),
            body: request.body.clone(),
            requested_model: request.requested_model.to_string(),
            started_at: Instant::now(),
            // Stamped when the verdict is known, as on every gated turn.
            router_stamp: None,
            observe_stream: false,
            taps: crate::stream_metrics::UsageTaps::default(),
        },
    )
    .await;
    Some(outcome.map(|(status, response)| {
        // The first route's target, as `forward_chain_stream` seeded it:
        // the committed stream's real winner is on its
        // `ChainStreamWinner` extension once drained.
        let target = response
            .extensions()
            .get::<crate::proxy::chain_stream::ChainStreamWinner>()
            .map_or_else(
                || ServedTarget::of(request.state, first, request.body.json()),
                |winner| winner.served(),
            );
        super::chain::ChainSuccess {
            status,
            response,
            target,
        }
    }))
}

/// Append `messages` to the request's `messages` array. `false` — nothing
/// changed — when the request has no such array. The drive's decoder does not
/// require one (a body without `messages` decodes to an empty conversation),
/// but a REDO follows only an executor turn the upstream answered `2xx`, and a
/// Messages upstream refuses a body without `messages`, so the case is left to
/// that refusal rather than handled here.
fn append_messages(request: &mut Value, messages: Vec<Value>) -> bool {
    let Some(existing) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    existing.extend(messages);
    true
}
