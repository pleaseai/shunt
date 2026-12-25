use std::time::Instant;

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, Uri},
    response::IntoResponse,
};

use crate::{
    adapters::{
        anthropic::AnthropicAdapter, cursor::CursorAdapter, responses::ResponsesAdapter, Adapter,
        AdapterError,
    },
    auth::{gate, inbound::ConsumedBy, slots::ShuntCredentials},
    client_attribution::ClientAttribution,
    config::CountTokens,
    count_tokens,
    error::ShuntError,
    routing::{self, AdapterKind},
    server::AppState,
};

use super::{
    count_tokens_unsupported, is_count_tokens, normalize_request_body, safeguards, spend_gate,
    spend_headers, ForwardError,
};

pub(crate) mod chain;
pub(crate) mod gated;
pub(crate) mod refusal;

// Re-exported at the old path: the adapters and the committed streaming chain
// classify statuses with these, and the split that moved the loop into `chain`
// is not a change to where that rule is spelled.
pub(crate) use chain::{failure_priority, is_advance_status};
pub(crate) use refusal::{
    drop_skipped_routes, record_refusal, skip_refused_routes, AccountRefused,
};

pub(super) async fn forward(
    state: AppState,
    uri: &Uri,
    headers: &HeaderMap,
    body: Body,
    started_at: Instant,
) -> Result<(StatusCode, axum::response::Response), ForwardError> {
    // Set at spend admission, and applied here at the one exit every response
    // path returns through — the ordered chain, the committed stream, the
    // gated replay, and every failure — so no path can carry an upstream's
    // rate-limit values to a capped principal (`spend_headers`).
    let mut rate_limit = spend_headers::Plan::Unchanged;
    match forward_admitted(state, uri, headers, body, started_at, &mut rate_limit).await {
        Ok((status, mut response)) => {
            rate_limit.apply(response.status(), response.headers_mut());
            Ok((status, response))
        }
        Err(mut error) => {
            rate_limit.apply(error.response.status(), error.response.headers_mut());
            Err(error)
        }
    }
}

async fn forward_admitted(
    state: AppState,
    uri: &Uri,
    headers: &HeaderMap,
    body: Body,
    started_at: Instant,
    rate_limit: &mut spend_headers::Plan,
) -> Result<(StatusCode, axum::response::Response), ForwardError> {
    let max_request_bytes = state.config.server.limits.max_request_bytes;
    if crate::http_tuning::content_length_exceeds(headers, max_request_bytes) {
        return Err(ForwardError::refused(
            "request body exceeds the configured limit".to_string(),
            Box::new(crate::http_tuning::request_too_large(false).await),
        ));
    }
    let body = crate::http_tuning::read_body(body, max_request_bytes, false)
        .await
        .map_err(|response| {
            let message = if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
                "request body exceeds the configured limit"
            } else {
                "failed to read request body"
            };
            ForwardError::refused(message.to_string(), response)
        })?;
    // The prompt size a `cache_aware` router keeps beside a call's token counts:
    // the bytes as received, before anything below rewrites the body.
    let prompt_bytes = body.len();
    let mut body = crate::request::RequestBody::parse(body.to_vec())
        .map_err(routing::invalid_routing_request)
        .map_err(|error| {
            ForwardError::refused(
                "failed to route request".to_string(),
                Box::new(error.into_response()),
            )
        })?;
    normalize_request_body(&mut body);
    // The client's one-shot post-compaction hint, decided once per request:
    // the Responses adapter consumes it on the first dispatch that reaches an
    // upstream — either transport — and every later dispatch of the same turn
    // (route failover, the gated lane's capture and REDO, the WS→HTTP
    // fallback) reads the already-advanced window without bumping again.
    // Judge and advisor calls build their own body, so they never see the
    // mark at all; `judge_headers` also drops the header they would clone.
    body.set_compaction_mark(crate::adapters::responses::compact_marked(headers));
    // The same boundary marks the body as the client's own turn: the
    // Responses translation scopes its chatgpt-flavor defaults (the
    // encrypted-reasoning `include`) to client turns, so an internal call to
    // a chatgpt target never requests reasoning blobs it cannot round-trip.
    body.mark_client_turn();
    // Claude Code's auto mode asks the API to classify the session's own tool
    // uses server-side (`safeguards` + the `dangerous-tool-use-…` beta). Only
    // api.anthropic.com answers it, and a completed response carrying no
    // `safeguard_results` at all makes the client retire the server classifier
    // for the rest of the session — so the requested types travel to the
    // response side, where the answer is synthesized if the upstream gave none.
    // Empty for every request that did not ask, which wraps nothing.
    //
    // Read before `apply_handoff_note` below may rewrite the system prompt: the
    // types are what the *client* asked to have classified, and a gateway-added
    // block is not part of that request.
    let requested_safeguards = safeguards::requested_types(body.json());
    // Context for a `[models.router]` entry, should the requested id turn
    // out to be one. Built unconditionally because construction is a handful of
    // field moves — the headers are borrowed, not read; the `x-claude-code-*`
    // hints are parsed inside `stage::select`, which only a `[[models]]` entry
    // that configures a router ever reaches.
    let stage = routing::stage::StageContext {
        store: &state.stage_router,
        request: body.json(),
        prompt_bytes,
        prices: &state.spend_prices,
        skips: state.accounts.upstream_skips(),
        headers,
        // A count_tokens probe is decided from the same session state as the
        // turn it measures, but records nothing: Claude Code sends those with a
        // history one turn behind, so a committing probe would let the stale
        // history drive the session's pin. `StageContext::read_only` says when
        // the turn can still land on another tier.
        read_only: is_count_tokens(uri),
        now: started_at,
        pending: std::cell::Cell::new(None),
        decided: std::cell::Cell::new(None),
        consult: std::cell::Cell::new(None),
        drive_prefill: std::cell::Cell::new(false),
        probe: std::cell::Cell::new(None),
    };
    let (mut routes, requested_model) =
        routing::resolve_request_chain_value(&state.config, body.json(), Some(&stage)).map_err(
            |error| {
                ForwardError::refused(
                    "failed to route request".to_string(),
                    Box::new(error.into_response()),
                )
            },
        )?;
    crate::observability::record_requested_model(&requested_model);
    let model_key = routing::strip_context_window_hint(&requested_model);
    // A `count_tokens` probe never consults a judge (ADR-0005 §3): it is
    // answered from the session's pin or the algorithm's no-model-call
    // decision, makes zero judge calls, and keeps today's first-route-only gate
    // and dispatch. `None` here is what excludes it, before an envelope is even
    // computed. The prefill lane is the one driven algorithm a probe *does*
    // enter — it makes no model call, and its affinity is what holds a probe
    // to the target of the turn it measures — so that exclusion is spelled
    // against `drive_prefill` separately below rather than here.
    let driven = (!is_count_tokens(uri))
        .then(|| state.config.driven_stage(model_key))
        .flatten();
    // A probe on a driven router or overlay resolves to the session's retained
    // target — what the entry's real turns last observably left libsy holding
    // — rather than to the provisional fail-open default `resolve_chain`
    // answered with (ADR-0005 §3, issue #647). Read here, before admission and
    // the first-route truncation below, because the probe is gated and
    // dispatched against that target's first route. A pure read of the
    // entry's shadow record: libsy's own state is never asked, since every
    // completed drive writes it, so no drive runs, no judge is called, and
    // nothing is written for a caller who may yet be refused.
    let probe_retained = stage.probe.take().and_then(|kind| {
        let entry = match kind {
            routing::stage::ConsultKind::Router => state.driven_routers.router(model_key),
            routing::stage::ConsultKind::Overlay => state.driven_routers.overlay(model_key),
            routing::stage::ConsultKind::StageClassifier => None,
        }?;
        entry.retained(
            &routing::context::RouterContext::from_headers(headers),
            started_at,
        )
    });
    if let Some(retained) = &probe_retained {
        routes = routing::resolve_target_chain(&state.config, &retained.target, model_key);
    }
    if is_count_tokens(uri) {
        // count_tokens answers from the first chain element only, so gate and
        // dispatch against just that element: a later credential-injecting
        // fallback must not force inbound auth on an otherwise-passthrough
        // count_tokens request.
        routes.truncate(1);
    }
    // Taken here rather than with the other stage outputs below, because these
    // are the facts that decide which chain the request is admitted against.
    let consult = stage.consult.take();
    // A `prefill_router` turn is driven on *every* request, probes included
    // — the affinity is what keeps a probe on the turn's target — so it is
    // always gated against the envelope, `count_tokens` included (#633).
    //
    // That deliberately overrides the first-route-only gate above for this one
    // lane, because a probe here asks a second question. The truncation answers
    // "may this caller receive this dispatch?", for which a member's
    // credential-injecting fallback is irrelevant. A probe that drives also
    // asks "may this caller cause inference and an affinity write?", and the
    // answer to that has to cover every target the drive could pick — none of
    // which it has picked yet. Gate a driving probe on its first route alone
    // and a caller whose turn would be refused can still seed an affinity for
    // a session id it never proved it owns, by sending the probe instead. The
    // gate is therefore wider than the dispatch, which is fail-closed; the
    // dispatch stays first-route-only after the drive.
    let drive_prefill = stage.drive_prefill.get();
    // A turn that will consult a judge is gated against the entry's whole
    // dependency envelope rather than against the chain its router happened to
    // pick: the judge has not run yet, and it must not run for a caller who is
    // about to be refused. So a passthrough answer tier paired with a
    // credential-injecting judge demands `[server.auth]` — it is not a
    // passthrough entry.
    //
    // The consultation, not the entry's static shape, is what selects it. An
    // entry can be driven and still resolve this particular turn without a
    // judge: a `[models.subagents]` overlay answers a delegated turn before the
    // router runs at all (`routing::resolve_chain`), and a decisive turn is
    // settled by the signals. Gating those against the envelope would demand a
    // token for a credential the request cannot reach — which is a refusal the
    // caller cannot act on, since the chain they were actually routed to
    // injects nothing. Every other request gates against the chain it already
    // resolved and allocates nothing here.
    //
    // Which envelope depends on *what* decides: the entry's own router names
    // the targets and judge a `Router`/`StageClassifier` turn can reach, while
    // an `Overlay` turn is decided before the router is consulted at all and
    // must be gated on the overlay's list instead (`routing::envelope`).
    //
    // The prefill lane is the second case, with local inference in place of
    // the judge call: the chain resolved above names only the entry's default
    // target, and the drive that picks the real one has not run yet — it
    // must not, for a caller who is about to be refused, since upstream's
    // algorithm writes a session affinity as it decides. So the request is
    // admitted against every target the entry can name (#633).
    let envelope;
    let admission: &[routing::Route] = match consult.map(|consult| consult.kind) {
        Some(
            routing::stage::ConsultKind::StageClassifier | routing::stage::ConsultKind::Router,
        ) => {
            envelope = routing::envelope::dependency_envelope(&state.config, model_key);
            &envelope
        }
        Some(routing::stage::ConsultKind::Overlay) => {
            envelope = routing::envelope::overlay_envelope(&state.config, model_key);
            &envelope
        }
        None if drive_prefill => {
            envelope = routing::envelope::dependency_envelope(&state.config, model_key);
            &envelope
        }
        None => &routes,
    };
    let (base_headers, inbound) = check_inbound_auth(&state, admission, headers)
        .await
        .map_err(|error| *error)?;
    // Built from the *original* inbound headers, not `base_headers`: the gate
    // above has already stripped shunt's own credential slots, and the client
    // markers this classifies (`x-app`, `originator`, `user-agent`) must be
    // read as the client sent them. `managed` is a statement about the
    // credential — a gateway-issued JWT — not about telemetry configuration;
    // an external-IdP JWT authenticates as a static client, never into
    // `gateway_claims`, so it is `false` (`docs/otlp-client-attribution.md`).
    let attribution = attribution_for(headers, &inbound);
    crate::observability::record_client_attribution(attribution);
    enforce_managed_model_policy(&state, inbound.gateway_claims.as_ref(), &requested_model)
        .map_err(|error| *error)?;
    // Spend admission. After both gates above (a caller who is refused for
    // auth or policy never learns their spend state) and before anything that
    // can reach an upstream, the router judge included.
    *rate_limit = spend_gate::enforce(&state, inbound.spend_principal(), is_count_tokens(uri))
        .map_err(|error| *error)?;
    // The request is admitted, so the tier it was routed at may be recorded —
    // and, for a driven entry, a judge may now be consulted. Both gates above
    // rejected before this line, and neither had run when the chain was
    // resolved: `check_inbound_auth` needs a chain to decide against, which for
    // a driven entry is the dependency envelope built above.
    // Taken, not committed: a driven entry may still move the tier below, and a
    // pin written before the verdict would record the tier the request was
    // *not* dispatched at. The commit happens once, after the drive.
    let mut pending = stage.pending.take();
    // The same boundary governs the counters: a rejected request is routed but
    // never served, so counting it would report traffic the gateway did not
    // carry. `None` for every request whose id carries no router.
    let mut router_outcome = stage.decided.take();
    // Kept consistent with the retained target the probe was routed to. Never
    // recorded — a probe is `read_only` — but the parked outcome should not
    // name a destination the request was not sent to.
    if let (Some(retained), Some(outcome)) = (probe_retained, router_outcome.as_mut()) {
        outcome.target = retained.target;
        outcome.source = retained.source;
    }
    // `stage` borrows the parsed body, and the handoff note below mutates it.
    // Every output — the pin, the outcome, the consultation — has already been
    // taken, so the borrow has nothing left to serve; it also holds `Cell`s and
    // must not live across the judge's `.await`. `read_only` is copied out
    // rather than re-derived from the URI so the note's exclusion stays tied to
    // the same flag the store decided against.
    let read_only = stage.read_only;
    drop(stage);
    // Armed here, once `stage` no longer borrows the body: every sample of this
    // turn — the chain's, the committed chain stream's, and the ones the
    // adapters take inside the streams they commit — reads it from the body.
    // A judge call builds its own body and sets its own (`routing::serve`).
    body.set_attribution(attribution);
    // The drive. Between admission and the pin commit, because both boundaries
    // matter: a refused caller must spend no judge call, and the pin must
    // record the tier the turn was actually dispatched at.
    if let (Some((stage_cfg, classifier)), Some(consult), Some(outcome)) = (
        driven,
        consult.filter(|consult| consult.kind == routing::stage::ConsultKind::StageClassifier),
        router_outcome.as_mut(),
    ) {
        let bounds = stage_cfg.bounds();
        // Reserved here, at dispatch, and the reservation is the check: one
        // lock acquisition with no `.await` before the call, so concurrent turns
        // of one session admit exactly as many calls as the budget has left.
        // The count lives beside the pins, not on this turn's pending pin, so
        // it publishes no tier and nothing refunds it if the pin later loses
        // its `commit` race (issue #634). A refused turn made no call.
        let reserved = state.stage_router.try_charge_judge(
            consult.budget.as_ref(),
            bounds.max_judge_calls,
            started_at,
        );
        let verdict = if !reserved {
            routing::judge::JudgeOutcome::FailOpen("budget_exhausted")
        } else {
            // Cloned so the mint's borrow is of a local, leaving `outcome`
            // free to be rewritten by the verdict below.
            let router_id = outcome.model.clone();
            let admitted =
                crate::routing::serve::AdmittedContext::mint(&inbound, headers, &router_id);
            routing::judge::consult(&state, &admitted, stage_cfg, classifier, body.json()).await
        };
        // The outcome label only — never the verdict text, the `crux`, or any
        // message content: this line rides into every log sink the operator
        // configured, and the judge is reading the caller's transcript.
        tracing::info!(
            router = %outcome.model,
            judge = %classifier.target,
            outcome = verdict.label(),
            "consulted the stage-router judge"
        );
        // Recorded on every outcome, including the budget-exhausted one that
        // made no call at all — so the series totals to "turns that wanted a
        // judge", which is the number an operator tunes `max_judge_calls`
        // against.
        crate::metrics::record_judge_call(
            &outcome.model,
            routing::judge::ALGORITHM,
            verdict.label(),
        );
        if let routing::judge::JudgeOutcome::Decided(tier) = verdict {
            // A `cache_aware` router asks of the verdict what it asks of the
            // scorer: is the move worth the prompt cache it loses? The body and
            // the clock are the ones the scorer's check used.
            let kept = pending
                .as_ref()
                .filter(|pin| {
                    stage_cfg.cache_aware
                        && state.stage_router.verdict_costs_too_much(
                            pin,
                            tier,
                            &routing::stage::CacheCheck {
                                config: &state.config,
                                router: stage_cfg,
                                prices: &state.spend_prices,
                                request: body.json(),
                                skips: state.accounts.upstream_skips(),
                                model: &outcome.model,
                                prompt_bytes,
                            },
                            started_at,
                        )
                })
                .map(|pin| pin.tier());
            if let Some(current) = kept {
                // The chain, the target, and the pin already name this tier.
                outcome.source = crate::routing::outcome::RouteSource::Stage(
                    current,
                    crate::routing::stage::StageSource::CacheStay,
                );
            } else {
                let target = tier.target(stage_cfg);
                routes = routing::resolve_target_chain(&state.config, target, &outcome.model);
                outcome.target = target.to_string();
                outcome.source = crate::routing::outcome::RouteSource::Stage(
                    tier,
                    crate::routing::stage::StageSource::Scorer(
                        switchyard_libsy::DecisionSource::LlmClassifier,
                    ),
                );
                if let Some(pin) = pending.as_mut() {
                    pin.set_tier(tier);
                }
            }
        }
    }
    // The driven lane's own drive, on the same two boundaries: after
    // admission, before the answer. Unlike the stage judge above it produces a
    // target rather than a tier, because the algorithm — not shunt — owns both
    // the verdict and the fallback (`routing::driven`). It writes no pin:
    // libsy keeps this entry's session state inside the algorithm instance,
    // which is why that instance is long-lived.
    //
    // A gated entry (`escalation`, `advisor`) is driven by `gated::consult`
    // instead: its first model call is the caller's own turn, retained, so the
    // drive may end with the answer already in hand (`gated_exit`, served after
    // the decision is counted below) rather than with a target to dispatch.
    let mut gated_exit = None;
    if let (Some(kind), Some(outcome)) =
        (consult.map(|consult| consult.kind), router_outcome.as_mut())
    {
        let entry = match kind {
            routing::stage::ConsultKind::Router => state.driven_routers.router(model_key),
            routing::stage::ConsultKind::Overlay => state.driven_routers.overlay(model_key),
            routing::stage::ConsultKind::StageClassifier => None,
        };
        if let Some(entry) = entry.filter(|entry| entry.is_gated()) {
            let turn = gated::GatedTurn {
                state: &state,
                entry,
                uri,
                headers,
                base_headers: &base_headers,
                inbound: &inbound,
                requested_model: &requested_model,
            };
            gated_exit = gated::consult(turn, &mut body, &mut routes, outcome).await;
        } else if let Some(entry) = entry {
            // Cloned so the mint's borrow is of a local, leaving `outcome`
            // free to be rewritten by the decision below.
            let router_id = outcome.model.clone();
            let admitted =
                crate::routing::serve::AdmittedContext::mint(&inbound, headers, &router_id);
            let decision =
                routing::driven::drive(&state, &admitted, entry, body.json(), headers).await;
            routes = routing::resolve_target_chain(&state.config, &decision.target, &router_id);
            outcome.target = decision.target;
            outcome.source = decision.source;
            // Recorded on every outcome, the budget-exhausted one included, so
            // the series totals to "turns that wanted a judge".
            crate::metrics::record_judge_call(
                &router_id,
                entry.algorithm_label(),
                decision.judge_outcome,
            );
            // Labels only — never the verdict text or any message content:
            // this line rides into every log sink the operator configured, and
            // the judge is reading the caller's transcript.
            tracing::info!(
                router = %router_id,
                algorithm = entry.algorithm_label(),
                outcome = decision.judge_outcome,
                source = decision.source.as_label(),
                "drove the router's judge"
            );
        }
    }
    // The prefill drive, on the same side of admission as the judge and for
    // the same reason (#633): inference over the caller's transcript and an
    // affinity write keyed on the caller's session id, neither of which a
    // refused caller may cause. `None` only when the entry was not built,
    // which the runtime state rules out — both are made from one config — so
    // the provisional default-target chain stands in that case. A probe keeps
    // its first-route-only dispatch: the truncation above ran on the
    // provisional chain, and this is the chain that is actually dispatched.
    if let (true, Some(outcome)) = (drive_prefill, router_outcome.as_mut()) {
        if let Some(decision) =
            routing::prefill::decide(&state.prefill_routers, body.json(), headers).await
        {
            routes = routing::prefill::reroute(&state.config, decision, outcome);
            if read_only {
                routes.truncate(1);
            }
        }
    }
    // The write reports the tier change it actually made, which is what the
    // flip counter must count: two concurrent turns of one session decide
    // against the same snapshot, so a flip derived from that snapshot would be
    // counted twice for a session that moved once.
    let routing::stage::store::Committed {
        flip: stage_flip,
        history,
    } = pending
        .map(|pin| state.stage_router.commit(pin, started_at))
        .unwrap_or_default();
    if let Some(outcome) = &router_outcome {
        // `outcome.model`, not `requested_model`: the router was matched on the
        // id with any `[1m]` hint stripped, and the session was keyed on it too,
        // so labelling by the raw id would split one router across two series.
        // `read_only` rather than `is_count_tokens(uri)` again: it is the same
        // value, and reading the flag ties this exclusion to the one the store
        // already decided against instead of re-deriving it here.
        if !read_only {
            // Every algorithm, including stage: one series a reader can total
            // across router types (ADR-0005 §7).
            crate::metrics::record_router_decision(
                &outcome.model,
                outcome.algorithm,
                &outcome.target,
                outcome.source.as_label(),
            );
            // The shipped stage counter, unchanged: `None` for every algorithm
            // that has no tier, so `random` and `noop` traffic never appears in
            // a series a dashboard reads as stage-router decisions.
            if let Some((tier, source)) = outcome.source.stage_labels() {
                crate::metrics::record_stage_decision(&outcome.model, tier, source);
            }
        }
        if let Some((from, to)) = stage_flip {
            crate::metrics::record_stage_flip(&outcome.model, from.as_label(), to.as_label());
        }
    }
    if let Some(exit) = gated_exit {
        return gated::finish(
            exit,
            started_at,
            attribution,
            &requested_safeguards,
            max_request_bytes,
        )
        .await;
    }
    // The handoff note rides the admitted request, so it is applied on the same
    // boundary the counters are: a rejected turn never reaches an upstream and
    // must not have its prompt rewritten on the way to being refused.
    apply_handoff_note(
        &state,
        &mut body,
        router_outcome.as_ref(),
        stage_flip,
        read_only,
    );
    let router_stamp = router_outcome.as_ref().map(|outcome| RouterStamp {
        routed_model: outcome.target.as_str(),
        source: outcome.source.as_label(),
    });
    // The same decision, owned, for the committed streaming chain below: it
    // consumes its request and awaits, so it cannot carry the borrow above.
    let owned_router_stamp = router_outcome.as_ref().map(|outcome| OwnedRouterStamp {
        routed_model: outcome.target.clone(),
        source: outcome.source.as_label(),
    });

    // The tier's own first upstream, read before a skip window can drop it: an
    // answer from any other one says nothing about the tier's cache. `None` for
    // every request without a `cache_aware` stage router's pin.
    let history = history
        .zip(routes.first())
        .and_then(|(recorder, first)| history_tap(&state.config, recorder, prompt_bytes, first));
    // The route list is final here, so an upstream inside a refusal skip
    // window drops out once, before either chain shape is built (#817).
    let mut base_headers = base_headers;
    let routes = skip_refused_routes(&state, routes, &mut base_headers);
    let first_route = routes
        .first()
        .expect("route chains are non-empty after resolution");
    if is_count_tokens(uri) {
        return count_tokens_response(
            state.clone(),
            first_route.clone(),
            uri,
            &base_headers,
            &inbound,
            body,
            &requested_model,
        )
        .await;
    }

    // The served-response usage hook: empty when nothing is metered or
    // recorded. Built after the `count_tokens` return above, which is neither.
    let taps = crate::stream_metrics::UsageTaps {
        spend: crate::stream_metrics::SpendTap::for_request(&state, inbound.spend_principal()),
        history,
    };

    // Kept in `forward` rather than moved into `chain`: the committed streaming
    // chain races its attempts and returns its own response, so it is a
    // different dispatch shape, not a mode of the ordered loop. An internal
    // judge call never takes it — its body is non-streaming, which is what
    // `chain_stream_applies` gates on — so `run_chain` has no need of it.
    if super::chain_stream::chain_stream_applies(&state, &routes, &body) {
        return super::chain_stream::forward_chain_stream(
            super::chain_stream::ChainStreamRequest {
                state: state.clone(),
                primary_origin: chain::primary_origin(&state, &routes),
                routes,
                uri: uri.clone(),
                base_headers,
                inbound,
                body,
                requested_model,
                started_at,
                router_stamp: owned_router_stamp,
                observe_stream: true,
                taps,
            },
        )
        .await;
    }
    let chain = chain::ChainRequest {
        state: state.clone(),
        routes,
        uri,
        base_headers: &base_headers,
        inbound: &inbound,
        body,
        requested_model: &requested_model,
        router_stamp,
        caller: "client",
        // A client turn is never bounded: the reply is bounded by the request
        // the caller made, and a bound here would be a new way for ordinary
        // traffic to fail. Only `routing::serve`'s internal calls set one.
        response_bounds: crate::adapters::ResponseBounds::default(),
    };
    let success = chain::run_chain(chain).await?;
    taps.set_target(&success.target);
    Ok(observe_response(
        success.status,
        success.response,
        ServedBy {
            provider: success.target.provider,
            model: success.target.model,
            taps,
        },
        attribution,
        started_at,
        &requested_safeguards,
        max_request_bytes,
    )
    .await)
}

/// Append the entry's `handoff_notes` text to the forwarded system prompt, on
/// the turns a signal moved the tier.
///
/// `flip` is [`StageContext::commit`]'s return — the transition the write
/// *actually made* — and not a flag the decision computed against the pin it
/// read. Those differ under concurrency, which is the same reason the flip
/// counter above is stamped from it: two admitted turns of one session can both
/// read an efficient pin, both choose capable, and both believe they moved the
/// tier, but only the first commit does. Gating on the commit keeps the second
/// from telling its model it is taking over a conversation that had already
/// changed hands. It also subsumes the sequential cases — a first turn, and a
/// signal that merely re-confirms the pinned tier, both commit no transition.
///
/// Runs after admission, so a rejected turn's prompt is never rewritten, and
/// never for a `count_tokens` probe: a probe measures the turn the client is
/// about to send, and adding a block the real turn may not carry would make the
/// count describe a different request.
///
/// The config is re-read here rather than carried on the outcome because the
/// outcome is deliberately observability-only (ADR-0004 §5) — it holds labels,
/// not policy — and `outcome.model` is already the id validation guarantees
/// uniquely names one `[[models]]` entry.
fn apply_handoff_note(
    state: &AppState,
    body: &mut crate::request::RequestBody,
    outcome: Option<&crate::routing::outcome::RouterOutcome>,
    flip: Option<(
        crate::routing::stage::StageTier,
        crate::routing::stage::StageTier,
    )>,
    read_only: bool,
) {
    if read_only {
        return;
    }
    let Some(outcome) = outcome else {
        return;
    };
    let crate::routing::outcome::RouteSource::Stage(tier, source) = outcome.source else {
        return;
    };
    let Some(notes) = state
        .config
        .models
        .iter()
        .find(|model| model.id == outcome.model)
        .and_then(|model| model.router.as_ref())
        .and_then(crate::config::RouterConfig::stage)
        .and_then(|stage| stage.handoff_notes.as_ref())
    else {
        return;
    };
    let Some(note) = crate::routing::handoff::note_for(notes, tier, source, flip.is_some()) else {
        return;
    };
    let note = note.to_string();
    body.mutate(|request| crate::routing::handoff::append_system_block(request, &note));
}

async fn count_tokens_response(
    state: AppState,
    route: routing::Route,
    uri: &Uri,
    base_headers: &HeaderMap,
    inbound: &InboundContext,
    body: crate::request::RequestBody,
    requested_model: &str,
) -> Result<(StatusCode, axum::response::Response), ForwardError> {
    let provider = route.provider.clone();
    let upstream_model = route.upstream_model.clone();
    let result = if route.adapter == AdapterKind::Noop {
        // A noop entry never calls an upstream, so there is no provider whose
        // `count_tokens` mode could apply and nothing to count: the turn it is
        // probing will carry no content either.
        Ok((
            StatusCode::OK,
            axum::Json(serde_json::json!({ "input_tokens": 0 })).into_response(),
        ))
    } else if matches!(
        route.adapter,
        AdapterKind::Responses
            | AdapterKind::Cursor
            | AdapterKind::Gemini
            | AdapterKind::OpenAiChat
            | AdapterKind::AntigravityCli
    ) {
        let mode = if matches!(route.adapter, AdapterKind::OpenAiChat) {
            // tiktoken counting is calibrated for the Anthropic/Responses
            // tokenizers, and no Chat-specific counter exists yet; the honest
            // answer for this slice is the estimator, not a wrong exact count.
            CountTokens::Estimate
        } else {
            state
                .config
                .provider(&provider)
                .map(|provider| provider.count_tokens)
                .unwrap_or(CountTokens::Estimate)
        };
        Ok(match mode {
            CountTokens::Tiktoken => {
                // Count over the tree the inbound parse already produced instead of
                // re-deserializing the same buffer on the blocking pool. Moving only
                // the `Arc` also keeps the raw bytes out of the task: `spawn_blocking`
                // cannot be cancelled, so a client that disconnects mid-request leaves
                // this encode running to completion, and anything it captured stays
                // resident (up to a 64 MB body) for that whole window.
                let request = body.json_arc();
                let input_tokens = tokio::task::spawn_blocking(move || {
                    count_tokens::count_input_tokens_value(&request)
                })
                .await
                .unwrap_or(0);
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({ "input_tokens": input_tokens })).into_response(),
                )
            }
            CountTokens::Estimate => count_tokens_unsupported(),
        })
    } else {
        // Single element (count_tokens uses only the first chain entry), so it is
        // the primary route — the caller's credential is kept without any origin
        // parsing.
        let headers = headers_for_route(&state, &route, base_headers, inbound, true, None);
        dispatch(
            state,
            route,
            uri,
            &headers,
            body,
            // A `count_tokens` probe never makes an internal model call — the
            // judge lane excludes probes, and the prefill lane, which does
            // drive them, decides from the transcript and its affinity alone
            // — so it is always a client path.
            crate::adapters::ResponseBounds::default(),
        )
        .await
    };
    match result {
        Ok((status, mut response)) => {
            // Deliberately unstamped with the stage pair. A `count_tokens`
            // probe is routed but not recorded, and on a session that is not
            // yet pinned it scores its own one-turn-behind history — so the
            // tier it resolves to is not necessarily the tier the turn it is
            // measuring will get. Reporting it as this session's routed tier
            // would state something the gateway has not decided.
            stamp_gateway_headers(
                &mut response,
                &provider,
                requested_model,
                &upstream_model,
                None,
            );
            crate::observability::record_span_outcome(&provider, status);
            crate::observability::capture_upstream_outcome(&provider, requested_model, status);
            Ok((status, response))
        }
        Err(error) => {
            let mut response = error.response;
            // Deliberately unstamped with the stage pair. A `count_tokens`
            // probe is routed but not recorded, and on a session that is not
            // yet pinned it scores its own one-turn-behind history — so the
            // tier it resolves to is not necessarily the tier the turn it is
            // measuring will get. Reporting it as this session's routed tier
            // would state something the gateway has not decided.
            stamp_gateway_headers(
                &mut response,
                &provider,
                requested_model,
                &upstream_model,
                None,
            );
            let status = response.status();
            crate::observability::record_span_outcome(&provider, status);
            crate::observability::capture_upstream_outcome(&provider, requested_model, status);
            Err(ForwardError::new(error.message, response))
        }
    }
}

async fn dispatch(
    state: AppState,
    route: routing::Route,
    uri: &Uri,
    headers: &HeaderMap,
    body: crate::request::RequestBody,
    bounds: crate::adapters::ResponseBounds,
) -> Result<(StatusCode, axum::response::Response), AdapterError> {
    match route.adapter {
        AdapterKind::Anthropic => {
            AnthropicAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
        AdapterKind::Responses => {
            ResponsesAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
        AdapterKind::Cursor => {
            CursorAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
        AdapterKind::Gemini => {
            crate::adapters::gemini::GeminiAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
        AdapterKind::OpenAiChat => {
            crate::adapters::openai_chat::OpenAiChatAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
        AdapterKind::AntigravityCli => {
            crate::adapters::antigravity::AntigravityAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
        AdapterKind::Noop => {
            crate::adapters::noop::NoopAdapter
                .forward(state, route, uri, headers, body, bounds)
                .await
        }
    }
}

/// The upstream a response is attributed to, and the usage hook that reads it.
pub(super) struct ServedBy {
    pub(super) provider: String,
    pub(super) model: String,
    /// Already pointed at the serving upstream; empty leaves the response
    /// unmetered and unrecorded here.
    pub(super) taps: crate::stream_metrics::UsageTaps,
}

async fn observe_response(
    status: StatusCode,
    response: axum::response::Response,
    served: ServedBy,
    attribution: ClientAttribution,
    started_at: Instant,
    requested_safeguards: &[String],
    max_body_bytes: usize,
) -> (StatusCode, axum::response::Response) {
    // Ahead of the metrics observer so the observer sees what the client will:
    // the synthesis only adds a field to `message_delta`, leaving the frames the
    // observer samples (`stop_reason`, usage, error events) exactly as relayed.
    let response = safeguards::synthesize(response, requested_safeguards, max_body_bytes).await;
    let response = crate::stream_metrics::observe_served(
        response,
        crate::stream_metrics::Protocol::Anthropic,
        std::sync::Arc::new(std::sync::Mutex::new(served.provider)),
        std::sync::Arc::new(std::sync::Mutex::new(served.model)),
        attribution,
        started_at,
        served.taps,
    );
    (status, response)
}

fn enforce_managed_model_policy(
    state: &AppState,
    claims: Option<&crate::gateway::jwt::Claims>,
    requested_model: &str,
) -> Result<(), Box<ForwardError>> {
    let Some((auth, claims)) = state.gateway_auth.as_ref().zip(claims) else {
        return Ok(());
    };
    let Some(available_models) = auth
        .managed_settings(&claims.email)
        .and_then(crate::gateway::managed::available_models)
    else {
        return Ok(());
    };
    let policy_model = routing::strip_context_window_hint(requested_model);
    if available_models
        .iter()
        .any(|model| model.as_str() == Some(policy_model))
    {
        return Ok(());
    }
    let message =
        format!("model \"{requested_model}\" is not permitted by this gateway's managed policy");
    Err(Box::new(ForwardError::refused(
        message.clone(),
        Box::new(
            ShuntError::new(StatusCode::BAD_REQUEST, "invalid_request_error", message)
                .into_response(),
        ),
    )))
}

#[derive(Clone)]
pub(crate) struct InboundContext {
    gateway_claims: Option<crate::gateway::jwt::Claims>,
    client: Option<String>,
    static_client: bool,
    /// Who this request's spend is attributed to; `None` is unmetered. Resolved
    /// once in [`check_inbound_auth`] (see [`spend_gate::principal_for`]) so
    /// that admission and every metering sink read the same value.
    spend_principal: Option<String>,
}

impl InboundContext {
    /// The spend principal, or `None` for a request that is neither enforced
    /// nor metered (an all-passthrough chain).
    pub(crate) fn spend_principal(&self) -> Option<&str> {
        self.spend_principal.as_deref()
    }

    /// The context a gateway-internal call rides on: no gateway claims, no
    /// client, not a static client.
    ///
    /// The judge's own admission is the caller's — it was decided by
    /// [`check_inbound_auth`] against the dependency envelope before the drive
    /// was entered — and the headers this rides carry no caller credential at
    /// all (`routing::serve::judge_headers`). So there is nothing here to
    /// inherit: an inherited `static_client` would stamp
    /// `x-shunt-inbound-client` with the caller's identity on a call the caller
    /// did not make, and inherited claims would re-run a policy that has
    /// already been enforced on the advertised id.
    pub(crate) fn internal() -> Self {
        Self {
            gateway_claims: None,
            client: None,
            static_client: false,
            spend_principal: None,
        }
    }
}

/// The `client_kind`/`managed` attribution of an admitted request: the client
/// classified from its original `headers`, and `managed` exactly when
/// [`check_inbound_auth`] verified a gateway-issued JWT for it.
fn attribution_for(headers: &HeaderMap, inbound: &InboundContext) -> ClientAttribution {
    ClientAttribution::new(headers, inbound.gateway_claims.is_some())
}

/// Authenticate once against the whole route chain. Client credential stripping
/// is deferred to [`headers_for_route`] so a passthrough attempt retains the
/// caller's upstream credential while credential-injecting attempts cannot leak
/// it. On failover, a passthrough attempt keeps the credential only while its
/// origin matches the primary upstream's, so a host-specific token is never
/// replayed to a different origin (a same-origin fallback still carries it).
pub(crate) async fn check_inbound_auth(
    state: &AppState,
    routes: &[routing::Route],
    headers: &HeaderMap,
) -> Result<(HeaderMap, InboundContext), Box<ForwardError>> {
    let mut forwarded = headers.clone();
    // Every slot shunt reserves by *name* — the fixed `x-shunt-*` names plus
    // whatever `[server.auth]`/`[server.admin]` are configured to — goes here,
    // once, through the shared enumeration in `auth::slots`. That module owns
    // why the two configured headers are treated asymmetrically (the static
    // header is removed even when it names a shared slot; the admin header is
    // not, because the shared slots carry the caller's own upstream credential
    // and are cleared by value in `headers_for_route` instead).
    ShuntCredentials::from_state(state).strip_reserved_slots(&mut forwarded);

    let gateway_claims = state
        .gateway_auth
        .as_ref()
        .and_then(|auth| auth.authenticate_bearer(headers));
    // One definition of "passthrough" for both the auth gate and header
    // handling. The inline form this replaced disagreed with the helper on an
    // unknown provider — it treated one as *not* credential-injecting, which
    // skipped `[server.auth]` rather than demanding it. Fail closed instead.
    let injects_credential = routes
        .iter()
        .any(|route| !is_passthrough_route(state, route));
    // Spend admission is narrower than the auth gate: a `noop` route is
    // non-passthrough for auth (fail closed) but never reaches an upstream, so
    // a chain made only of them is a free turn that nothing should meter.
    let meters_spend = routes
        .iter()
        .any(|route| spend_gate::route_meters(state, route));
    if !injects_credential || (state.inbound_auth.is_none() && state.gateway_auth.is_none()) {
        // Unauthenticated, the chain injects the pool's credential for whoever
        // reaches the port, so refuse a page on another site: it can POST a
        // "simple" cross-origin request (`text/plain`, no preflight), and the
        // body is parsed as JSON whatever its `Content-Type`. Same rule as the
        // Codex WebSocket handshake (`crate::headers::same_origin_or_non_browser`).
        if injects_credential && !crate::headers::same_origin_or_non_browser(headers) {
            return Err(Box::new(ForwardError::refused(
                "cross-origin browser request refused without inbound auth".to_string(),
                Box::new(
                    ShuntError::new(
                        StatusCode::FORBIDDEN,
                        "permission_error",
                        "requests from a different browser origin require inbound authentication",
                    )
                    .into_response(),
                ),
            )));
        }
        return Ok((
            forwarded,
            InboundContext {
                gateway_claims,
                client: None,
                static_client: false,
                spend_principal: spend_gate::principal_for(None, meters_spend),
            },
        ));
    }

    let inbound = match &state.inbound_auth {
        Some(auth) => {
            gate::authenticate(auth, &state.inbound_jwks, headers, gate::Slots::Client).await
        }
        None => gate::Outcome::Rejected,
    };
    // An unreachable JWT issuer is shunt's problem, not the caller's: answering
    // `401` here would send an operator hunting a credential that is fine.
    if inbound == gate::Outcome::Unavailable {
        tracing::warn!("inbound auth: cannot verify credential, JWT issuer key set unreachable");
        return Err(Box::new(ForwardError::refused(
            "inbound authentication unavailable".to_string(),
            Box::new(gate::unavailable_response()),
        )));
    }
    let inbound_client = match &inbound {
        gate::Outcome::Authenticated { client, .. } => Some(client.clone()),
        _ => None,
    };
    // `static_client` drives credential handling downstream, not attribution:
    // it means "this caller presented a `[server.auth]` credential", which a
    // verified JWT also is. Both are shunt-owned gate credentials that must be
    // stripped before the request leaves, unlike a passthrough caller's own
    // upstream credential.
    let static_client = inbound_client.is_some();
    if inbound_client.is_some() || gateway_claims.is_some() {
        let client = inbound_client
            .or_else(|| gateway_claims.as_ref().map(|claims| claims.email.clone()))
            .expect("one composed authentication branch matched");
        tracing::info!(client = %client, "inbound client authenticated for route chain");
        return Ok((
            forwarded,
            InboundContext {
                gateway_claims,
                spend_principal: spend_gate::principal_for(Some(&client), meters_spend),
                client: Some(client),
                static_client,
            },
        ));
    }

    tracing::warn!("inbound auth failed: missing or invalid client credential");
    let message = if let Some(auth) = &state.inbound_auth {
        format!(
            "missing or invalid credential: this gateway requires a client token (via {}, Authorization: Bearer, or x-api-key) or gateway login",
            auth.header()
        )
    } else {
        "missing or invalid credential: sign in to this gateway and send the issued bearer token"
            .to_string()
    };
    Err(Box::new(ForwardError::refused(
        "inbound authentication failed".to_string(),
        Box::new(
            ShuntError::new(StatusCode::UNAUTHORIZED, "authentication_error", message)
                .into_response(),
        ),
    )))
}

pub(crate) fn headers_for_route(
    state: &AppState,
    route: &routing::Route,
    base: &HeaderMap,
    inbound: &InboundContext,
    is_primary: bool,
    primary_origin: Option<&str>,
) -> HeaderMap {
    let injects_credential = !is_passthrough_route(state, route);
    if !injects_credential {
        // Passthrough forwards the caller's own upstream credential. That
        // credential is origin-specific to the primary upstream, so a slot is
        // kept only while the destination origin matches the primary's: a
        // failover attempt to a *different* origin strips both `authorization`
        // and `x-api-key` and fails closed rather than replay a host-specific
        // token off-origin. A same-origin failover (e.g. two passthrough
        // entries on one host) keeps a slot that holds the caller's own
        // upstream credential; the primary route is the origin the credential
        // was presented for, so it is kept without parsing any URL (the
        // single-upstream hot path).
        //
        // Within a same-origin attempt, each retained slot is also checked *by
        // value*, independently, against all three of shunt's own inbound
        // credentials — the gateway JWT, a configured static `[server.auth]`
        // token, and a `[server.admin]` credential — and stripped only if it
        // holds one, never
        // both slots just because one of them does. `authorization` and
        // `x-api-key` are the two slots an `apiKeyHelper` can fill (it fills
        // both), so any of shunt's own credentials can land in either or
        // both, beside a genuine upstream credential in the other slot that
        // must keep flowing. `check_inbound_auth`'s auth gate authenticates
        // once for the whole route chain, so a chain mixing mapped and
        // passthrough routes can still reach this branch same-origin with a
        // shunt-owned credential in one of these slots. An admin credential
        // reaches these slots because the admin surface accepts one in
        // `x-api-key` beside its own header, and it is the highest-value of
        // the three: it can provision upstream accounts. A dedicated
        // `x-shunt-token` header remains a good operational habit — it keeps
        // `authorization`/`x-api-key` free for the caller's real credential
        // without needing this per-value check at all (`docs/m4-inbound-auth.md`
        // §2) — but it is no longer the only thing standing between a static
        // token and the upstream: `ShuntCredentials::strip_consumed_slots`
        // (shared with `discovery/upstream.rs`, and enumerated once in
        // `auth::slots`) is applied to both slots for every credential kind, so
        // a static token delivered through a rotating-credential mechanism like
        // `apiKeyHelper` is stripped here too.
        let mut headers = base.clone();
        let same_origin = is_primary
            || matches!(
                (primary_origin, provider_origin(state, &route.provider).as_deref()),
                (Some(primary), Some(this)) if primary == this
            );
        if !same_origin {
            headers.remove("authorization");
            headers.remove("x-api-key");
            tracing::debug!(
                provider = %route.provider,
                "stripped passthrough credential slots: off_origin"
            );
            return headers;
        }
        for (slot, reason) in ShuntCredentials::from_state(state).strip_consumed_slots(&mut headers)
        {
            tracing::debug!(
                provider = %route.provider,
                slot,
                reason = reason_label(reason),
                "stripped passthrough credential slot"
            );
        }
        return headers;
    }

    let mut headers = base.clone();
    headers.remove("authorization");
    headers.remove("x-api-key");
    if inbound.static_client {
        if let Some(client) = inbound
            .client
            .as_deref()
            .and_then(|value| value.parse().ok())
        {
            headers.insert("x-shunt-inbound-client", client);
        }
    }
    headers
}

/// Whether a route's provider forwards the caller's own upstream credential
/// rather than injecting a gateway-held one.
///
/// One line, because the rule itself lives on
/// [`crate::config::Config::route_is_passthrough`]: config validation needs the
/// same predicate to reject a passthrough judge target (ADR-0005 §3) and has no
/// `AppState` to ask. Two copies would be two definitions of "passthrough", and
/// the failure mode of that drift is a config that validates and then cannot be
/// served.
fn is_passthrough_route(state: &AppState, route: &routing::Route) -> bool {
    state.config.route_is_passthrough(route)
}

/// The origin (scheme + host + port) of a provider's `base_url`, used to decide
/// whether a passthrough failover attempt targets the same origin the caller's
/// credential was presented for. `None` when the provider is unknown, its
/// `base_url` cannot be parsed, or the URL has an opaque origin — callers treat
/// that as "origin changed" and strip the credential (fail closed).
fn provider_origin(state: &AppState, provider: &str) -> Option<String> {
    let base_url = state.config.provider(provider)?.base_url.as_str();
    let origin = reqwest::Url::parse(base_url)
        .ok()?
        .origin()
        .ascii_serialization();
    (origin != "null").then_some(origin)
}

/// Label for a [`ConsumedBy`] match used only in a `tracing::debug!` reason
/// field — never the token value itself.
fn reason_label(reason: ConsumedBy) -> &'static str {
    match reason {
        ConsumedBy::GatewayJwt => "gateway_jwt",
        ConsumedBy::StaticToken => "static_token",
        ConsumedBy::InboundJwt => "inbound_jwt",
        ConsumedBy::AdminCredential => "admin_credential",
        ConsumedBy::ExchangeToken => "exchange_token",
    }
}

pub(crate) fn stamp_gateway_model_header(response: &mut axum::response::Response, model: &str) {
    if let Ok(value) = HeaderValue::from_str(model) {
        response.headers_mut().insert("x-gateway-model", value);
    }
}

/// [`RouterStamp`] with the model id owned.
///
/// The committed streaming chain (`chain_stream`) takes its inputs by value and
/// awaits, so it cannot hold the borrow the synchronous paths use.
pub(super) struct OwnedRouterStamp {
    pub(super) routed_model: String,
    pub(super) source: &'static str,
}

/// Stamp only the router pair, for the committed streaming chain.
///
/// Both values come from the router decision, which is made before any upstream
/// is contacted — so unlike `x-gateway-upstream` and `x-gateway-upstream-model`,
/// they do not depend on which attempt wins the race and are correct on this
/// path too.
pub(super) fn stamp_router_headers(
    response: &mut axum::response::Response,
    stamp: &OwnedRouterStamp,
) {
    for (name, value) in [
        ("x-gateway-routed-model", stamp.routed_model.as_str()),
        ("x-gateway-route-source", stamp.source),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(name, value);
        }
    }
}

/// What a router decided, for the two headers that report it.
///
/// Absent for every request whose model id carries no `[models.router]` table,
/// which is why both headers are omitted rather than sent empty: a client
/// cannot otherwise tell "routed to the efficient tier" from "not routed by a
/// router at all".
#[derive(Clone, Copy)]
pub(crate) struct RouterStamp<'a> {
    /// The configured model id the chosen tier routes to. Distinct from
    /// `x-gateway-upstream-model`, which is the name sent upstream — for a
    /// router these differ whenever the target maps its own `upstream_model`.
    pub(crate) routed_model: &'a str,
    pub(crate) source: &'static str,
}

fn stamp_gateway_headers(
    response: &mut axum::response::Response,
    upstream: &str,
    model: &str,
    upstream_model: &str,
    stage: Option<RouterStamp<'_>>,
) {
    for (name, value) in [
        ("x-gateway-upstream", upstream),
        ("x-gateway-model", model),
        ("x-gateway-upstream-model", upstream_model),
    ]
    .into_iter()
    .chain(stage.into_iter().flat_map(|stage| {
        [
            ("x-gateway-routed-model", stage.routed_model),
            ("x-gateway-route-source", stage.source),
        ]
    })) {
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(name, value);
        }
    }
}

/// The recorder of a turn whose tier starts at `first`. `None` for a Cursor
/// upstream: its adapter reads no token counts from Cursor and fills in constants.
fn history_tap(
    config: &crate::config::Config,
    recorder: routing::stage::store::HistoryRecorder,
    prompt_bytes: usize,
    first: &routing::Route,
) -> Option<crate::stream_metrics::HistoryTap> {
    let cursor = config
        .provider(&first.provider)
        .is_some_and(|provider| provider.kind == crate::config::ProviderKind::Cursor);
    (!cursor).then(|| crate::stream_metrics::HistoryTap::new(recorder, prompt_bytes, first))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod gated_tests;

#[cfg(test)]
mod cache_history_tests;

#[cfg(all(test, feature = "prefill-router"))]
mod prefill_tests;
