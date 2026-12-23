use std::{path::PathBuf, time::Duration, time::Instant};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Response, StatusCode, Uri},
    response::IntoResponse,
};
use futures_util::StreamExt;

use crate::{
    accounts::{self, CountAttempt, FailoverAction},
    adapters::{session_commit::SessionCommit, Adapter, AdapterError, AdapterFuture},
    auth::{
        self, claude::auth::ClaudeAuthStore, resolve_claude_account_classified, resolve_credential,
        resolve_kimi_account, Credential,
    },
    config::{ApiKeyHeader, AuthMode},
    error::UpstreamError,
    headers, keepalive,
    request::RequestBody,
    routing::Route,
    server::AppState,
};

mod account_refusal;
mod auto_mode_classifier;
mod deferral;
mod model_rewrite;
mod safeguards;
mod sse_data;
mod thinking;
mod thinking_wrap;

pub(crate) use auto_mode_classifier::is_classifier_request;

/// The model `route` puts on the wire for `request`: the provider's
/// `classifier_model` for an auto-mode classifier request, otherwise the
/// route's own `upstream_model`. The one rule spend pricing reads, so the
/// price follows the model the adapter actually sends.
pub(crate) fn effective_upstream_model(
    config: &crate::config::Config,
    route: &Route,
    request: &serde_json::Value,
) -> String {
    config
        .provider(&route.provider)
        .and_then(|provider| auto_mode_classifier::classifier_upstream_model(provider, request))
        .map_or_else(|| route.upstream_model.clone(), str::to_string)
}

pub struct AnthropicAdapter;

impl Adapter for AnthropicAdapter {
    fn forward<'a>(
        &'a self,
        state: AppState,
        route: Route,
        uri: &'a Uri,
        headers: &'a HeaderMap,
        body: RequestBody,
        bounds: crate::adapters::ResponseBounds,
    ) -> AdapterFuture<'a> {
        Box::pin(async move { forward(state, route, uri, headers, body, bounds).await })
    }
}

async fn forward(
    state: AppState,
    route: Route,
    uri: &Uri,
    headers: &HeaderMap,
    mut body: RequestBody,
    bounds: crate::adapters::ResponseBounds,
) -> Result<(StatusCode, axum::response::Response), AdapterError> {
    let provider = state
        .config
        .provider(&route.provider)
        .expect("route provider was validated");
    // Applied once, at the adapter's entry, so every path below — pool
    // selection, fable detection, the body's `model` normalization, deferral
    // stripping, the upstream URL — reads the same `upstream_model`. Doing it
    // per path would leave one of them deciding on the model the client asked
    // for while the wire carried another.
    let mut route = route;
    if let Some(classifier_model) =
        auto_mode_classifier::classifier_upstream_model(provider, body.json())
    {
        auto_mode_classifier::log_pin(classifier_model);
        route.upstream_model = classifier_model.to_string();
    }
    let route = route;
    if provider.auth == AuthMode::ClaudeOauth {
        return forward_claude_oauth(state, route, uri, headers, body, bounds).await;
    }
    if provider.auth == AuthMode::KimiOauth {
        return forward_kimi_oauth(state, route, uri, headers, body, bounds).await;
    }

    let credential = resolve_credential(&state.config, &route, &state.http_client).await?;
    let mut request_headers = outbound_headers(headers, &credential);
    safeguards::strip_safeguard_betas(&mut request_headers, &provider.base_url);
    thinking_wrap::request_identity_encoding(&mut request_headers, provider);
    let oauth_client = bearer_is_subscription_oauth(&request_headers);
    // Only a subscription-OAuth bearer faces the client-shape gate; an API-key
    // Anthropic-compatible provider keeps byte-for-byte passthrough except for
    // deferred-tool fields that the upstream model cannot accept (OpenRouter
    // stealth slugs, Kimi, …) and thinking blocks carrying a signature shunt
    // minted rather than Anthropic — that one is unconditional, since such a
    // signature is no more valid to an Anthropic-compatible host than to
    // Anthropic itself. `count_tokens` faces no such gate — measured: a
    // marker-less count is answered 200 — so a repair there would only inflate
    // the count the client reads back.
    if oauth_client && !crate::proxy::is_count_tokens(uri) {
        auto_mode_classifier::restore_claude_code_identity(&mut body, headers);
    }
    normalize_upstream_model_request(&mut body, &route.upstream_model);
    deferral::strip_unsupported_deferral(&mut body, &route.upstream_model);
    safeguards::strip_unsupported_safeguards(&mut body, &provider.base_url);
    // A third-party provider gets its own wrapped signatures back; every
    // envelope naming anyone else is dropped.
    thinking_wrap::prepare_thinking(&mut body, provider);
    let body = body.into_raw();
    // Bounded transient retry (issue #48) for this single-credential path. Kept
    // off `count_tokens`, which passes through here for Anthropic-kind providers
    // — a token count is cheap for the client to re-issue and never worth a
    // gateway-side backoff.
    let policy = if crate::proxy::is_count_tokens(uri) {
        crate::retry::RetryPolicy::DISABLED
    } else {
        provider.retry.policy()
    };
    let url = upstream_url(&state, &route, uri);
    // `Bytes` clones the body as a cheap refcount bump for the safe,
    // pre-acceptance transport retry.
    let body = bytes::Bytes::from(body);
    let client = state.http_client.clone();
    let upstream = crate::retry::send_with_retry_with_safety(
        policy,
        &route.provider,
        crate::retry::RetrySafety::NonIdempotentPost,
        || {
            crate::upstream_timeout::wait(
                state.config.server.timeouts.upstream_ttfb_ms,
                client
                    .post(url.as_str())
                    .headers(request_headers.clone())
                    .body(body.clone())
                    .send(),
            )
        },
    )
    .await
    .map_err(|error| error.into_adapter_error(upstream_error))?;
    let status = upstream.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        tracing::warn!(
            provider = %route.provider,
            model = %route.model,
            upstream_model = %route.upstream_model,
            rate_limit_kind = rate_limit_kind(upstream.headers(), oauth_client),
            "upstream returned 429"
        );
    }
    // An account-level refusal is judged here, on the one 400/402/403 body read,
    // and handed to the chain as a marker so it advances (#817).
    // The non-pooled path builds its response exactly like the pooled path's
    // relay_response (header filtering, SSE keepalive, status passthrough), so
    // it reuses it with no account attribution instead of duplicating that logic.
    relay_judged(&state, &route, upstream, bounds, |status, refusal| {
        account_refusal::note(&state, &route, status, refusal);
    })
    .await
}

/// Judge `upstream` for an account-level refusal, relay it with no account
/// attribution, and mark the relayed response [`AccountRefused`] when it was
/// one, after `on_refused` recorded the refusal.
///
/// [`AccountRefused`]: crate::proxy::failover::AccountRefused
async fn relay_judged(
    state: &AppState,
    route: &Route,
    upstream: reqwest::Response,
    bounds: crate::adapters::ResponseBounds,
    on_refused: impl FnOnce(StatusCode, account_refusal::AccountRefusal),
) -> Result<(StatusCode, axum::response::Response), AdapterError> {
    let (upstream, refused) = account_refusal::judge(upstream, bounds).await?;
    let (status, mut response) = relay_response(state, route, upstream, None, bounds).await?;
    if let Some(refusal) = refused {
        on_refused(status, refusal);
        response
            .extensions_mut()
            .insert(crate::proxy::failover::AccountRefused);
    }
    Ok((status, response))
}

/// Name the pool account behind a client error the pool relays as final, so
/// an operator can tell which account a `4xx` came from. Only the account's
/// configured `name` is logged, as every other pool log line does; that is the
/// operator's own label (which they may have set to the login's email
/// address), never the account's uuid or token. A success or
/// a rotation logs elsewhere (or not at all), so this covers the one relayed
/// answer that otherwise leaves no account in the log.
fn warn_relayed_client_error(
    route: &Route,
    account: &crate::config::AccountConfig,
    status: StatusCode,
) {
    if status.is_client_error() {
        tracing::warn!(
            provider = %route.provider,
            model = %route.model,
            account = %account.name,
            status = status.as_u16(),
            "Claude OAuth account answered with a client error; relaying it"
        );
    }
}

async fn forward_claude_oauth(
    state: AppState,
    route: Route,
    uri: &Uri,
    headers: &HeaderMap,
    mut body: RequestBody,
    bounds: crate::adapters::ResponseBounds,
) -> Result<(StatusCode, axum::response::Response), AdapterError> {
    let provider = state
        .config
        .provider(&route.provider)
        .expect("route provider was validated");
    let accounts = auth::shared::resolve_pool_accounts(
        "Claude",
        &provider.accounts,
        &provider.account_scope,
        crate::accounts::StoreFamily::Claude,
        auth::claude::store::default_accounts_dir(),
        auth::claude::store::scan_accounts,
    )
    .await
    .map_err(auth::auth_error)?;
    if accounts.is_empty() {
        return Err(auth::auth_error(format!(
            "provider '{}' uses claude_oauth but has no accounts; run `shunt login claude --name <name>` or configure [[providers.{}.accounts]]",
            route.provider, route.provider
        )));
    }
    // Distinguish an all-`disabled` pool from a genuine upstream outage: with
    // every account disabled, select_order returns an empty order and the loop
    // below would otherwise fall through to the generic "all accounts failed"
    // error, misdirecting an operator who disabled every account by mistake.
    if accounts.iter().all(|account| account.disabled) {
        tracing::warn!(
            provider = %route.provider,
            accounts = accounts.len(),
            "all accounts for provider are disabled; none are selectable"
        );
        return Err(auth::auth_error(format!(
            "provider '{}' has {} account(s) but all are `disabled = true`; none are selectable",
            route.provider,
            accounts.len()
        )));
    }

    let session_id = headers
        .get("x-claude-code-session-id")
        .and_then(|value| value.to_str().ok());
    let is_fable = accounts::is_fable_model(Some(route.upstream_model.as_str()));
    let (order, cap, ticket) = state.accounts.select_order_with_cap_and_ticket(
        &route.provider,
        &accounts,
        session_id,
        Some(route.upstream_model.as_str()),
        state.config.server.pool.as_ref(),
    );
    // Committed once, at the account that finally serves a success (ADR-0008).
    let session_commit = SessionCommit::for_route(ticket, &route, provider.auth);
    let url = upstream_url(&state, &route, uri);
    normalize_upstream_model_request(&mut body, &route.upstream_model);
    deferral::strip_unsupported_deferral(&mut body, &route.upstream_model);
    safeguards::strip_unsupported_safeguards(&mut body, &provider.base_url);
    thinking::strip_foreign_thinking(&mut body);
    let base_body = body;
    let ramp_initial = state.config.storm_ramp_initial();
    let candidates = order.len();
    let mut last_response = None;

    for (position, index) in order.into_iter().enumerate() {
        let account = &accounts[index];

        // Storm control (issue #195, `AccountPool::admit_candidate`): a
        // saturated identity rotates to the next candidate. On a relayed
        // success the guard moves into the response body (`with_admission`),
        // so the slot stays held until the stream actually finishes; on
        // rotation it drops with the iteration.
        let admission = match state.accounts.admit_candidate(
            &route.provider,
            account,
            ramp_initial,
            position,
            candidates,
        ) {
            Some(admission) => admission,
            None => continue,
        };
        session_commit.attempting(account);
        // The per-account refresh_lock serializes only credential refreshes for
        // one account: resolve_claude_account can refresh-on-read and write the
        // token back, and the explicit force_refresh in the RefreshRetry branch
        // below. Hold it only around those two points — never across the upstream
        // POSTs or the PauseSame back-off sleep — so concurrent same-account
        // requests are not serialized behind an unrelated 429 retry-after wait.
        let refresh_lock = state.accounts.refresh_lock(&route.provider, account);

        let credential = {
            let _guard = refresh_lock.lock().await;
            match resolve_claude_account_classified(account, &state.http_client).await {
                Ok(credential) => credential,
                Err(failure) => {
                    state.accounts.cooldown(
                        &route.provider,
                        account,
                        Duration::from_secs(5 * 60),
                        "auth",
                    );
                    // The dominant steady state for a dead account: once its
                    // access token expires, the refresh is rejected here rather
                    // than after a 401, so the mark has to be set on this path
                    // too or the account cycles through this cooldown forever
                    // with nothing durable for an operator to see.
                    if failure.terminal {
                        state.accounts.mark_needs_relogin(
                            &route.provider,
                            account,
                            accounts::ReloginCause::RefreshGrant,
                        );
                    }
                    tracing::warn!(
                        provider = %route.provider,
                        account = %account.name,
                        error = %failure.detail,
                        terminal = failure.terminal,
                        "failed to resolve Claude OAuth account"
                    );
                    continue;
                }
            }
        };
        let account_uuid = match &credential {
            Credential::ClaudeOauth { account_uuid, .. } => account_uuid.as_deref(),
            _ => None,
        };
        let mut request_body = base_body.clone();
        rewrite_account_uuid_request(&mut request_body, account_uuid);
        let mut request_headers = outbound_headers(headers, &credential);
        safeguards::strip_safeguard_betas(&mut request_headers, &provider.base_url);
        // Gate on the bearer that actually goes out rather than on the pool's
        // shape. Every account here resolves to `Credential::ClaudeOauth`, but
        // the `token_env` branch of `resolve_claude_account` wraps whatever the
        // variable holds without checking it is a subscription token — so an
        // account pointed at an `sk-ant-api…` key would otherwise have its body
        // rewritten despite facing no client-shape gate.
        if bearer_is_subscription_oauth(&request_headers) && !crate::proxy::is_count_tokens(uri) {
            auto_mode_classifier::restore_claude_code_identity(&mut request_body, headers);
        }
        let request_body = request_body.into_raw();

        let Some(upstream) = send_to_account(
            &state,
            &route,
            account,
            &url,
            &request_headers,
            &request_body,
            "Claude OAuth upstream request failed",
        )
        .await?
        else {
            continue;
        };

        state
            .accounts
            .note_quota(&route.provider, account, upstream.headers());
        let status = upstream.status();
        match accounts::classify(status, upstream.headers()) {
            FailoverAction::Relay => {
                // An account-level refusal (#817) is the account's fault, not
                // the request's: cool it and rotate instead of relaying, and
                // before the healthy mark, which would clear that cooldown.
                let Some(upstream) = account_refusal::judge_pool_answer(
                    &state,
                    &route,
                    account,
                    upstream,
                    bounds,
                    &mut last_response,
                )
                .await?
                else {
                    continue;
                };
                // A relayed 4xx still clears the cooldown (the account answered)
                // but only a success grows the storm-control allowance.
                state.accounts.mark_healthy_scoped(
                    &route.provider,
                    account,
                    status.is_success(),
                    is_fable,
                );
                warn_relayed_client_error(&route, account, status);
                return relay_response(&state, &route, upstream, Some(&account.name), bounds)
                    .await
                    .map(|(status, response)| {
                        session_commit.served(&state.accounts, &route.provider, account, status);
                        (
                            status,
                            hold_admission_on_success(status, response, admission),
                        )
                    });
            }
            FailoverAction::Rotate => {
                if status == StatusCode::TOO_MANY_REQUESTS {
                    // A quota rejection is proof the bearer authenticated: the
                    // provider read the credential, then refused on quota. That
                    // disproves any needs-re-login mark left from an earlier 401,
                    // which would otherwise survive until some later non-429
                    // response and tell the operator to re-login over what is
                    // only an exhausted quota. Deliberately narrowed to 429 —
                    // this arm also takes 5xx, which can come from an edge before
                    // the credential is ever read and proves nothing. Only the
                    // mark is cleared; the cooldown below still runs, because
                    // this change adds a signal and must not alter routing.
                    //
                    // A status check suffices *here* because this arm is entered
                    // only for `FailoverAction::Rotate`, and the sole 429 that
                    // classifies as `Rotate` is the quota-rejected one — a
                    // headerless 429 goes to `PauseSame` and never arrives. The
                    // post-refresh arm groups three actions and therefore needs
                    // the classification checked explicitly.
                    state.accounts.clear_needs_relogin(&route.provider, account);
                }
                let cooldown = if status == StatusCode::TOO_MANY_REQUESTS {
                    accounts::retry_after(upstream.headers())
                        .unwrap_or(Duration::from_secs(60))
                        .clamp(Duration::from_secs(1), Duration::from_secs(3600))
                } else {
                    Duration::from_secs(30)
                };
                let scope = quota_cooldown_scope(status, upstream.headers(), is_fable);
                state.accounts.cooldown_scoped(
                    &route.provider,
                    account,
                    cooldown,
                    accounts::rotation_reason(status, upstream.headers()),
                    scope,
                );
                // Log on the way out like every other failover arm in this loop
                // (resolve/post/refresh errors all warn) — this is the most common
                // failover trigger (quota-rejected 429 or any 5xx), so an operator
                // watching logs during an incident sees why traffic shifted.
                tracing::warn!(
                    provider = %route.provider,
                    account = %account.name,
                    status = %status,
                    "Claude OAuth account failed over; cooling down and rotating to the next account"
                );
                last_response = Some(upstream);
            }
            FailoverAction::PauseSame => {
                let delay = accounts::retry_after(upstream.headers())
                    .unwrap_or(Duration::from_secs(1))
                    .min(Duration::from_secs(300));
                tokio::time::sleep(delay).await;
                let Some(retry) = retry_upstream(
                    &state,
                    &route,
                    account,
                    &url,
                    &request_headers,
                    &request_body,
                    "Claude OAuth throttle retry failed",
                )
                .await?
                else {
                    last_response = Some(upstream);
                    continue;
                };
                // Same refusal rule as the Relay arms: the retry may be the
                // account-level refusal the throttle was hiding.
                let Some(retry) = account_refusal::judge_pool_answer(
                    &state,
                    &route,
                    account,
                    retry,
                    bounds,
                    &mut last_response,
                )
                .await?
                else {
                    continue;
                };
                let retry_status = retry.status();
                if retry_status.is_success() {
                    state
                        .accounts
                        .mark_healthy_scoped(&route.provider, account, true, is_fable);
                } else {
                    let cooldown = accounts::retry_after(retry.headers())
                        .unwrap_or(delay)
                        .clamp(Duration::from_secs(1), Duration::from_secs(300));
                    let scope = quota_cooldown_scope(retry_status, retry.headers(), is_fable);
                    state.accounts.cooldown_scoped(
                        &route.provider,
                        account,
                        cooldown,
                        accounts::rotation_reason(retry_status, retry.headers()),
                        scope,
                    );
                    tracing::warn!(
                        provider = %route.provider,
                        account = %account.name,
                        status = %retry_status,
                        "Claude OAuth throttle retry did not succeed; cooling down account"
                    );
                }
                return relay_response(&state, &route, retry, Some(&account.name), bounds)
                    .await
                    .map(|(status, response)| {
                        session_commit.served(&state.accounts, &route.provider, account, status);
                        (
                            status,
                            hold_admission_on_success(status, response, admission),
                        )
                    });
            }
            FailoverAction::RefreshRetry => {
                // account_is_static_store_token() reads the account file from
                // disk; run it on the blocking pool. A join failure defaults to
                // false (treat as refreshable), which is the safe fallback.
                let is_static = {
                    let account = account.clone();
                    tokio::task::spawn_blocking(move || account_is_static_store_token(&account))
                        .await
                        .unwrap_or(false)
                };
                if account.token_env.is_some() || is_static {
                    state.accounts.cooldown(
                        &route.provider,
                        account,
                        Duration::from_secs(5 * 60),
                        "auth",
                    );
                    // A static credential (token_env or a long-lived setup token)
                    // cannot be refreshed, so a 401 here means it is expired or
                    // revoked — terminal by definition, with no grant left to
                    // retry. Mark it so the operator sees a dead account on the
                    // admin dashboard; without the mark it just cycles in and out
                    // of this cooldown indefinitely, indistinguishable from a
                    // quota cooldown that will clear on its own.
                    state.accounts.mark_needs_relogin(
                        &route.provider,
                        account,
                        accounts::ReloginCause::ServedRequest,
                    );
                    tracing::warn!(
                        provider = %route.provider,
                        account = %account.name,
                        "Claude OAuth account returned 401 but its credential is not refreshable (token_env or long-lived setup token); cooling down"
                    );
                    last_response = Some(upstream);
                    continue;
                }

                let failed_access_token = match &credential {
                    Credential::ClaudeOauth { access_token, .. } => access_token.as_str(),
                    // resolve_claude_account only ever yields ClaudeOauth, so this
                    // is unreachable today — but this is a request-handling path in
                    // a failover proxy, so degrade gracefully (log loudly + fail
                    // over to the next account) instead of panicking if a future
                    // refactor ever breaks that invariant.
                    _ => {
                        tracing::error!(
                            provider = %route.provider,
                            account = %account.name,
                            "claude_oauth account resolved a non-OAuth credential"
                        );
                        last_response = Some(upstream);
                        continue;
                    }
                };
                let credentials = account
                    .credentials
                    .as_deref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| auth::claude::store::account_path(&account.name));
                let store = ClaudeAuthStore::new(credentials, state.http_client.clone());
                // Serialize the refresh + credential writeback for this account
                // (see the refresh_lock note at the top of the loop); release the
                // lock again before the retry POST below.
                let access_token = {
                    let _guard = refresh_lock.lock().await;
                    match store
                        .force_refresh_if_access_token(failed_access_token)
                        .await
                    {
                        // A successful refresh grant proves the *refresh token*
                        // is alive, which is not the same as the account being
                        // able to serve traffic: the retry below can still come
                        // back 401 (a revoked subscription, a withdrawn scope),
                        // and that branch cools down and rotates. Clearing the
                        // mark here would unflag an account in exactly that
                        // state, so the clear is deferred to the retry's
                        // `mark_healthy_scoped` on a successful response.
                        Ok(token) => token,
                        Err(error) => {
                            state.accounts.cooldown(
                                &route.provider,
                                account,
                                Duration::from_secs(5 * 60),
                                "auth",
                            );
                            // Only a *terminal* rejection means the account is
                            // dead: the provider will never accept this refresh
                            // token again, so the 5-minute retry loop can only
                            // repeat the same rejected grant forever. A transient
                            // failure (5xx, network, timeout) must not set the
                            // mark — that would report a healthy account as dead
                            // on a momentary provider blip.
                            let terminal = auth::claude::auth::is_terminal_refresh_failure(&error);
                            if terminal {
                                state.accounts.mark_needs_relogin(
                                    &route.provider,
                                    account,
                                    accounts::ReloginCause::RefreshGrant,
                                );
                            }
                            tracing::warn!(
                                provider = %route.provider,
                                account = %account.name,
                                error = %error,
                                terminal,
                                "failed to force-refresh Claude OAuth account"
                            );
                            last_response = Some(upstream);
                            continue;
                        }
                    }
                };
                let refreshed = Credential::ClaudeOauth {
                    access_token,
                    account_uuid: account.uuid.clone(),
                };
                let mut retry_headers = outbound_headers(headers, &refreshed);
                safeguards::strip_safeguard_betas(&mut retry_headers, &provider.base_url);
                let Some(retry) = retry_upstream(
                    &state,
                    &route,
                    account,
                    &url,
                    &retry_headers,
                    &request_body,
                    "Claude OAuth refresh retry failed",
                )
                .await?
                else {
                    last_response = Some(upstream);
                    continue;
                };
                let retry_status = retry.status();
                if retry_status == StatusCode::UNAUTHORIZED {
                    // Refresh succeeded but the credential is still rejected — the
                    // account is genuinely broken. Cool it down longer and rotate
                    // rather than relaying the 401 to the client.
                    state.accounts.cooldown(
                        &route.provider,
                        account,
                        Duration::from_secs(5 * 60),
                        "auth",
                    );
                    // A live refresh grant that yields a bearer the API still
                    // rejects is not something the next attempt can fix: the
                    // account is de-authorized upstream, not momentarily unlucky.
                    // Without the mark it cycles through this cooldown forever,
                    // reported as plain `cooling` — the exact indistinguishable
                    // state this change exists to remove. The mark is deliberately
                    // set *here* rather than kept from before the refresh, because
                    // the refresh itself succeeded and the success path clears on a
                    // served response, never on the grant alone.
                    state.accounts.mark_needs_relogin(
                        &route.provider,
                        account,
                        accounts::ReloginCause::ServedRequest,
                    );
                    last_response = Some(retry);
                    continue;
                }
                // Classify the refreshed retry the same way the initial response is
                // classified, so a non-success outcome fails over to the remaining
                // accounts instead of short-circuiting the pool. A non-429 4xx maps
                // to Relay (a client error, not the account's fault) and goes
                // straight back without a wrongful cooldown.
                match accounts::classify(retry_status, retry.headers()) {
                    FailoverAction::Relay => {
                        // Same refusal rule as the first attempt's Relay arm.
                        let Some(retry) = account_refusal::judge_pool_answer(
                            &state,
                            &route,
                            account,
                            retry,
                            bounds,
                            &mut last_response,
                        )
                        .await?
                        else {
                            continue;
                        };
                        if retry_status.is_success() {
                            state.accounts.mark_healthy_scoped(
                                &route.provider,
                                account,
                                true,
                                is_fable,
                            );
                        } else {
                            // A relayed non-401 4xx is the client's error, not the
                            // account's: auth failures come back 401, so reaching a
                            // validation error proves the refreshed bearer was
                            // accepted. A mark left from an earlier failure is now
                            // stale. Only the mark is cleared — unlike the initial
                            // Relay arm this deliberately leaves the cooldown in
                            // place, because this change adds a signal and must not
                            // alter routing.
                            state.accounts.clear_needs_relogin(&route.provider, account);
                        }
                        warn_relayed_client_error(&route, account, retry_status);
                        return relay_response(&state, &route, retry, Some(&account.name), bounds)
                            .await
                            .map(|(status, response)| {
                                session_commit.served(
                                    &state.accounts,
                                    &route.provider,
                                    account,
                                    status,
                                );
                                (
                                    status,
                                    hold_admission_on_success(status, response, admission),
                                )
                            });
                    }
                    // Exhaustive rather than `_` so a new FailoverAction variant
                    // forces a decision here. RefreshRetry cannot recur (a 401 is
                    // special-cased just above), but listing it keeps this
                    // compiler-checked without a panic-on-invariant-break arm.
                    action @ (FailoverAction::Rotate
                    | FailoverAction::PauseSame
                    | FailoverAction::RefreshRetry) => {
                        if retry_status == StatusCode::TOO_MANY_REQUESTS
                            && matches!(action, FailoverAction::Rotate)
                        {
                            // Same reasoning as the initial Rotate arm: a
                            // *quota-rejected* 429 proves the refreshed bearer
                            // was accepted, so a mark left from before is stale.
                            //
                            // Both halves of the condition are load-bearing here,
                            // where the initial arm needs only one. This arm
                            // groups three actions, so it also takes 5xx (proves
                            // nothing — the response can come from an edge before
                            // the credential is read) and a *headerless* 429,
                            // which `classify` sends to `PauseSame`: a generic
                            // throttle with no account-scoped quota verdict, so
                            // it does not establish that the credential was
                            // identified either. Only the `rejected` quota status
                            // does, and that is exactly what routes to `Rotate`.
                            state.accounts.clear_needs_relogin(&route.provider, account);
                        }
                        let cooldown = if retry_status == StatusCode::TOO_MANY_REQUESTS {
                            accounts::retry_after(retry.headers())
                                .unwrap_or(Duration::from_secs(60))
                                .clamp(Duration::from_secs(1), Duration::from_secs(3600))
                        } else {
                            Duration::from_secs(30)
                        };
                        let scope = quota_cooldown_scope(retry_status, retry.headers(), is_fable);
                        state.accounts.cooldown_scoped(
                            &route.provider,
                            account,
                            cooldown,
                            accounts::rotation_reason(retry_status, retry.headers()),
                            scope,
                        );
                        tracing::warn!(
                            provider = %route.provider,
                            account = %account.name,
                            status = %retry_status,
                            "Claude OAuth refresh retry did not succeed; rotating to the next account"
                        );
                        last_response = Some(retry);
                        continue;
                    }
                }
            }
        }
    }

    if candidates == 0 {
        // An empty order is a pause, a cap, or both; only a cap gets its own
        // error and metric reason. A pause alone keeps the generic exit below.
        if let Some(error) = crate::adapters::cap_exhausted(&route, cap) {
            return Err(error);
        }
    }

    crate::metrics::record_pool_rotation(&route.provider, "exhausted");
    if let Some(response) = last_response {
        // A pool whose last account refused relays that refusal and marks it,
        // so the chain advances past this upstream (#817). The body is already
        // buffered, so this judge does not wait on the network. Each refusal
        // was logged and cooled where it was seen; the pool as a whole is
        // skipped until an account can serve again.
        return relay_judged(&state, &route, response, bounds, |_, _| {
            account_refusal::skip_refused_pool(&state, &route, &accounts);
        })
        .await;
    }

    Err(AdapterError {
        message: "all Claude OAuth accounts failed before receiving an upstream response"
            .to_string(),
        response: Box::new(
            UpstreamError::from_message(
                "all Claude OAuth accounts failed before receiving an upstream response",
            )
            .into_response(),
        ),
        failure: Some(crate::adapters::AdapterFailure::BeforeHeaders),
    })
}

/// Kimi Code OAuth pool: resolves the provider's Kimi accounts, then rotates
/// across them on auth/quota/server/membership failures using the same
/// account pool and storm control as [`forward_claude_oauth`]. Unlike the
/// Claude path, this uses [`accounts::classify_kimi`], which additionally
/// rotates on `402 Payment Required` — a Kimi account with an inactive
/// subscription membership returns 402 on every request, so it must be
/// treated as an account-specific, persistent failure rather than relayed.
///
/// Deliberately simpler than the Claude path in two ways:
/// - No account-UUID rewrite: that mechanism (`metadata.user_id`'s embedded
///   `account_uuid`) is specific to Anthropic's first-party client protocol,
///   not part of the Kimi Code wire protocol — and `outbound_headers` never
///   injects Claude Code's `anthropic-beta: oauth-2025-04-20` for a
///   `Credential::KimiOauth`, which would be equally out of place upstream.
/// - No `PauseSame`/`RefreshRetry` same-account retry: `KimiAuthStore` only
///   exposes `get_valid()` (refresh-on-read, before the request goes out),
///   with no forced-refresh-past-a-rejected-token entry point, unlike
///   `ClaudeAuthStore::force_refresh_if_access_token` and the ChatGPT store's
///   equivalent. So every non-`Relay` classification here — quota rotate,
///   throttle pause, or a 401 that would otherwise trigger a refresh retry —
///   collapses to the same treatment: cool the account down and rotate to the
///   next candidate.
///
/// Also unlike the Claude path, cooldown/health use the unscoped
/// `cooldown`/`mark_healthy` (not `_scoped`): Kimi models are never
/// Fable-scoped, so there is no separate quota window to track.
async fn forward_kimi_oauth(
    state: AppState,
    route: Route,
    uri: &Uri,
    headers: &HeaderMap,
    mut body: RequestBody,
    bounds: crate::adapters::ResponseBounds,
) -> Result<(StatusCode, axum::response::Response), AdapterError> {
    let provider = state
        .config
        .provider(&route.provider)
        .expect("route provider was validated");
    let accounts = auth::shared::resolve_pool_accounts(
        "Kimi",
        &provider.accounts,
        &provider.account_scope,
        crate::accounts::StoreFamily::Kimi,
        auth::kimi::store::default_accounts_dir(),
        auth::kimi::store::scan_accounts,
    )
    .await
    .map_err(auth::auth_error)?;
    if accounts.is_empty() {
        return Err(auth::auth_error(format!(
            "provider '{}' uses kimi_oauth but has no accounts; run `shunt login kimi --name <name>` or configure [[providers.{}.accounts]]",
            route.provider, route.provider
        )));
    }
    // Distinguish an all-`disabled` pool from a genuine upstream outage: with
    // every account disabled, select_order returns an empty order and the loop
    // below would otherwise fall through to the generic "all accounts failed"
    // error, misdirecting an operator who disabled every account by mistake.
    if accounts.iter().all(|account| account.disabled) {
        tracing::warn!(
            provider = %route.provider,
            accounts = accounts.len(),
            "all accounts for provider are disabled; none are selectable"
        );
        return Err(auth::auth_error(format!(
            "provider '{}' has {} account(s) but all are `disabled = true`; none are selectable",
            route.provider,
            accounts.len()
        )));
    }

    let session_id = headers
        .get("x-claude-code-session-id")
        .and_then(|value| value.to_str().ok());
    let (order, cap, ticket) = state.accounts.select_order_with_cap_and_ticket(
        &route.provider,
        &accounts,
        session_id,
        Some(route.upstream_model.as_str()),
        state.config.server.pool.as_ref(),
    );
    // Committed once, at the account that finally serves a success (ADR-0008).
    let session_commit = SessionCommit::for_route(ticket, &route, provider.auth);
    let url = upstream_url(&state, &route, uri);
    normalize_upstream_model_request(&mut body, &route.upstream_model);
    deferral::strip_unsupported_deferral(&mut body, &route.upstream_model);
    safeguards::strip_unsupported_safeguards(&mut body, &provider.base_url);
    // Kimi is a third-party signing host: its own envelopes are restored, as on
    // the API-key path.
    thinking_wrap::prepare_thinking(&mut body, provider);
    let base_body = body;
    let ramp_initial = state.config.storm_ramp_initial();
    let candidates = order.len();
    let mut last_response = None;

    for (position, index) in order.into_iter().enumerate() {
        let account = &accounts[index];

        // Storm control, same as forward_claude_oauth: a saturated identity
        // rotates to the next candidate rather than piling onto it.
        let admission = match state.accounts.admit_candidate(
            &route.provider,
            account,
            ramp_initial,
            position,
            candidates,
        ) {
            Some(admission) => admission,
            None => continue,
        };
        session_commit.attempting(account);
        // Per-account refresh_lock, held only around the credential resolve
        // (which may refresh-on-read and write the token back) — never across
        // the upstream POST — so concurrent same-account requests are not
        // serialized behind an unrelated request.
        let refresh_lock = state.accounts.refresh_lock(&route.provider, account);

        let credential = {
            let _guard = refresh_lock.lock().await;
            match resolve_kimi_account(account, &state.http_client).await {
                Ok(credential) => credential,
                Err(error) => {
                    state.accounts.cooldown(
                        &route.provider,
                        account,
                        Duration::from_secs(5 * 60),
                        "auth",
                    );
                    tracing::warn!(
                        provider = %route.provider,
                        account = %account.name,
                        error = %error.message,
                        "failed to resolve Kimi OAuth account"
                    );
                    continue;
                }
            }
        };
        let mut request_headers = outbound_headers(headers, &credential);
        safeguards::strip_safeguard_betas(&mut request_headers, &provider.base_url);
        thinking_wrap::request_identity_encoding(&mut request_headers, provider);
        let request_body = base_body.clone().into_raw();

        let upstream = match post_upstream(&state, &url, request_headers, request_body)
            .count_attempt(&state.accounts, &route.provider, account)
            .await
        {
            Ok(response) => response,
            Err(error @ crate::upstream_timeout::SendError::Timeout) => {
                return Err(error.into_adapter_error(upstream_error));
            }
            Err(crate::upstream_timeout::SendError::Transport(error)) => {
                state.accounts.cooldown(
                    &route.provider,
                    account,
                    Duration::from_secs(30),
                    "transport",
                );
                tracing::warn!(
                    provider = %route.provider,
                    account = %account.name,
                    error = %error.without_url(),
                    "Kimi OAuth upstream request failed"
                );
                continue;
            }
        };

        state
            .accounts
            .note_quota(&route.provider, account, upstream.headers());
        let status = upstream.status();
        match accounts::classify_kimi(status, upstream.headers()) {
            FailoverAction::Relay => {
                // A relayed 4xx still clears the cooldown (the account answered)
                // but only a success grows the storm-control allowance.
                state
                    .accounts
                    .mark_healthy(&route.provider, account, status.is_success());
                return relay_response(&state, &route, upstream, Some(&account.name), bounds)
                    .await
                    .map(|(status, response)| {
                        session_commit.served(&state.accounts, &route.provider, account, status);
                        (
                            status,
                            hold_admission_on_success(status, response, admission),
                        )
                    });
            }
            // Rotate, PauseSame, and RefreshRetry all collapse to the same
            // cooldown-and-rotate treatment — see the function doc comment for
            // why: `KimiAuthStore` has no same-account forced-refresh path, so
            // there is nothing a same-account retry could accomplish that
            // failing over to the next candidate does not already do at least
            // as well.
            FailoverAction::Rotate | FailoverAction::PauseSame | FailoverAction::RefreshRetry => {
                let cooldown = if status == StatusCode::TOO_MANY_REQUESTS {
                    accounts::retry_after(upstream.headers())
                        .unwrap_or(Duration::from_secs(60))
                        .clamp(Duration::from_secs(1), Duration::from_secs(3600))
                } else {
                    Duration::from_secs(30)
                };
                state.accounts.cooldown(
                    &route.provider,
                    account,
                    cooldown,
                    accounts::rotation_reason(status, upstream.headers()),
                );
                tracing::warn!(
                    provider = %route.provider,
                    account = %account.name,
                    status = %status,
                    "Kimi OAuth account failed over; cooling down and rotating to the next account"
                );
                last_response = Some(upstream);
            }
        }
    }

    // Same cap exit as forward_claude_oauth: Kimi records quota through
    // note_quota, so caps exclude a Kimi account whenever its upstream reports
    // utilization.
    if candidates == 0 {
        if let Some(error) = crate::adapters::cap_exhausted(&route, cap) {
            return Err(error);
        }
    }

    crate::metrics::record_pool_rotation(&route.provider, "exhausted");
    if let Some(response) = last_response {
        return relay_response(&state, &route, response, None, bounds).await;
    }

    Err(AdapterError {
        message: "all Kimi OAuth accounts failed before receiving an upstream response".to_string(),
        response: Box::new(
            UpstreamError::from_message(
                "all Kimi OAuth accounts failed before receiving an upstream response",
            )
            .into_response(),
        ),
        failure: Some(crate::adapters::AdapterFailure::BeforeHeaders),
    })
}

fn quota_cooldown_scope(
    status: StatusCode,
    headers: &HeaderMap,
    is_fable: bool,
) -> accounts::CooldownScope {
    if status == StatusCode::TOO_MANY_REQUESTS
        && is_fable
        && accounts::is_fable_scoped_rejection(headers)
    {
        accounts::CooldownScope::Fable
    } else {
        accounts::CooldownScope::Account
    }
}

fn account_is_static_store_token(account: &crate::config::AccountConfig) -> bool {
    if account.credentials.is_some() || account.token_env.is_some() {
        return false;
    }
    let path = auth::claude::store::account_path(&account.name);
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| {
            value
                .pointer("/claudeAiOauth/shuntCredentialKind")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .as_deref()
        == Some(auth::claude::store::SETUP_TOKEN_KIND)
}

async fn post_upstream(
    state: &AppState,
    url: &str,
    headers: HeaderMap,
    body: Vec<u8>,
) -> Result<reqwest::Response, crate::upstream_timeout::SendError<reqwest::Error>> {
    crate::upstream_timeout::wait(
        state.config.server.timeouts.upstream_ttfb_ms,
        state
            .http_client
            .post(url)
            .headers(headers)
            .body(body)
            .send(),
    )
    .await
}

/// Send one Claude OAuth POST to `account`. A transport failure (a TLS record
/// error or reset on a reused connection) says nothing about the account, so
/// it gets one immediate resend before rotating. Rotating straight away hands
/// the request to the next candidate, which in a pool where every other
/// account is quota-exhausted relays that account's 429 instead of the answer
/// the healthy account would have given on a second send. Every transport
/// failure logs `fail_msg` with a `retrying` field; only a repeated one cools
/// the account down for 30s and returns `None` so the caller fails over to the
/// next account. A TTFB timeout
/// is returned directly as a 504 instead of being classified as transport
/// failover.
async fn send_to_account(
    state: &AppState,
    route: &Route,
    account: &crate::config::AccountConfig,
    url: &str,
    headers: &HeaderMap,
    body: &[u8],
    fail_msg: &str,
) -> Result<Option<reqwest::Response>, AdapterError> {
    let mut transport_retry_left = true;
    loop {
        match post_upstream(state, url, headers.clone(), body.to_vec())
            .count_attempt(&state.accounts, &route.provider, account)
            .await
        {
            Ok(response) => return Ok(Some(response)),
            Err(error @ crate::upstream_timeout::SendError::Timeout) => {
                return Err(error.into_adapter_error(upstream_error));
            }
            Err(crate::upstream_timeout::SendError::Transport(error)) => {
                let retrying = std::mem::take(&mut transport_retry_left);
                tracing::warn!(
                    provider = %route.provider,
                    account = %account.name,
                    retrying,
                    error = %error.without_url(),
                    "{}",
                    fail_msg
                );
                if retrying {
                    continue;
                }
                state.accounts.cooldown(
                    &route.provider,
                    account,
                    Duration::from_secs(30),
                    "transport",
                );
                return Ok(None);
            }
        }
    }
}

/// Send a per-account retry POST through [`send_to_account`], noting quota
/// headers on success. Shared by the throttle-retry and refresh-retry arms.
async fn retry_upstream(
    state: &AppState,
    route: &Route,
    account: &crate::config::AccountConfig,
    url: &str,
    headers: &HeaderMap,
    body: &[u8],
    fail_msg: &str,
) -> Result<Option<reqwest::Response>, AdapterError> {
    let response = send_to_account(state, route, account, url, headers, body, fail_msg).await?;
    if let Some(response) = &response {
        state
            .accounts
            .note_quota(&route.provider, account, response.headers());
    }
    Ok(response)
}

fn hold_admission_on_success(
    status: StatusCode,
    response: axum::response::Response,
    admission: Option<crate::accounts::AdmissionGuard>,
) -> axum::response::Response {
    if status.is_success() {
        crate::adapters::with_admission(response, admission)
    } else {
        response
    }
}

async fn relay_response(
    state: &AppState,
    route: &Route,
    upstream: reqwest::Response,
    account_name: Option<&str>,
    bounds: crate::adapters::ResponseBounds,
) -> Result<(StatusCode, axum::response::Response), AdapterError> {
    let upstream = crate::response_coding::normalize(upstream);
    let coding = upstream
        .extensions()
        .get::<crate::response_coding::UpstreamCoding>()
        .copied();
    let status = upstream.status();
    let response_headers = headers::filtered(upstream.headers());
    // The media type alone, lowercased: it is case-insensitive on the wire.
    let media_type = upstream
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            let media = value.split(';').next().unwrap_or_default();
            media.trim().to_ascii_lowercase()
        });
    let is_sse = media_type.as_deref() == Some("text/event-stream");
    // A missing content-type counts as JSON: a compat upstream may omit it on
    // a perfectly ordinary Messages reply, and leaving that body unwrapped is
    // the leak the wrap exists to close.
    let is_json = media_type
        .as_deref()
        .is_none_or(|media| media == "application/json" || media.ends_with("+json"));

    // Restore the client-facing model alias on the return path. A discovery
    // alias route (`route.model != route.upstream_model`) sends `upstream_model`
    // outbound, and the upstream — possibly several hops away — reports its own
    // model id back in `message_start` / the JSON body. Without this the raw id
    // leaks to Claude Code and breaks `--resume` model restoration (issue #172).
    let alias = (route.model != route.upstream_model).then(|| route.model.clone());
    // Wrap a third-party upstream's thinking signatures so a later turn routed
    // to Anthropic drops them instead of failing on them (issue #783). `None`
    // for first-party and `claude_oauth` providers, whose bodies are not
    // wrapped. Only a successful JSON (or untyped) body is
    // read whole to be rewritten: an error body, or one declared as any other
    // type, carries no thinking block, so it keeps streaming through.
    let signing_key = state
        .config
        .provider(&route.provider)
        .and_then(thinking_wrap::signing_key);
    let wrap_buffered = signing_key.is_some() && status.is_success() && is_json;

    let mut builder = Response::builder().status(status);
    if let Some(coding) = coding {
        builder = builder.extension(coding);
    }
    for (name, value) in response_headers {
        if let Some(name) = name {
            // A pool response carries its own label alone. One the upstream
            // sent (a chained shunt, say) would otherwise come first, and a
            // reader of the first value, the `proxied request` log line
            // among them, would name the wrong account.
            if account_name.is_some() && name == "x-shunt-account" {
                continue;
            }
            builder = builder.header(name, value);
        }
    }
    if let Some(account_name) = account_name {
        if let Ok(value) = HeaderValue::from_str(account_name) {
            builder = builder.header("x-shunt-account", value);
        }
    }

    let body = if is_sse {
        // Keepalive pings apply only to SSE relays; the model rewrite scans just
        // the first frame and then passes through (a no-op when `alias` is None).
        //
        // The scan runs under the caller's cap when that is the smaller number.
        // A judge target is not supposed to reach this branch at all —
        // `routing::serve` strips `stream` — but a nonconforming upstream can
        // answer `text/event-stream` anyway, and judge routes carry an alias,
        // so without this a cap below 64 KiB would bound only the refusal in
        // `collect_bounded` and not the buffering that precedes it.
        let max_first_frame = model_rewrite::first_frame_ceiling(bounds.max_bytes);
        let stream = model_rewrite::rewrite_first_model_stream(
            upstream.bytes_stream(),
            alias,
            max_first_frame,
        );
        // The signature wrap holds at most one unsigned incomplete frame, under
        // the same ceiling, and withholds signature bytes under a separate
        // one, also capped by the caller's: a signature can be far larger than
        // a frame. It sits inside the pings so they still land only between
        // the frames it emits.
        let stream = thinking_wrap::wrap_signature_stream(
            stream,
            signing_key.clone(),
            max_first_frame,
            thinking_wrap::signature_ceiling(bounds.max_bytes),
        );
        Body::from_stream(keepalive::with_pings(
            stream,
            Duration::from_secs(state.config.server.sse_keepalive_seconds),
        ))
    } else if alias.is_some() || wrap_buffered {
        // Non-streaming JSON: the client asked for a buffered response, so
        // reading it whole to rewrite the top-level `model` or the thinking
        // signatures respects the "don't buffer SSE unless non-streaming" rule.
        //
        // `bounds` is what keeps that read from being unbounded on an internal
        // call. A judge or gated target is an alias route by construction —
        // `routing::resolve_target_chain` stamps the advertised router id onto
        // `route.model` while `upstream_model` stays the target's own — so this
        // is the branch every non-streaming internal reply takes, and reading
        // it whole before any later cap is applied is spending the memory the
        // cap exists to deny. The idle gap bites here for the same reason: this
        // read finishes before `run_chain` returns, so a gated turn whose
        // upstream commits its headers and stalls would otherwise wait out
        // `gated_max_duration_ms` before `routing::serve`'s collector — and its
        // idle timer — ever saw the body. The default on the client path keeps
        // `reqwest`'s own `bytes()`.
        match crate::adapters::collect_upstream_body(upstream, bounds.max_bytes, bounds.idle).await
        {
            Ok(mut bytes) => {
                if let Some(alias) = &alias {
                    bytes = model_rewrite::rewrite_response_model(bytes, alias);
                }
                if let Some(key) = signing_key.as_deref().filter(|_| wrap_buffered) {
                    bytes = thinking_wrap::wrap_response_signatures(bytes, key);
                }
                Body::from(bytes)
            }
            // A successful reply cut mid-body is a turn that ended before its
            // terminal marker; a relayed refusal cut mid-body stays a refusal.
            Err(crate::adapters::UpstreamBodyError::Transport(error)) => {
                let error = post_header_error(error);
                return Err(if status.is_success() {
                    crate::adapters::mark_body_broke(error)
                } else {
                    error
                });
            }
            Err(crate::adapters::UpstreamBodyError::TooLarge(too_large)) => {
                return Err(crate::adapters::too_large_error(too_large))
            }
            // A refusal that stalls is cut exactly like a success that does:
            // the gated collector would have cut either at the same gap.
            Err(crate::adapters::UpstreamBodyError::Idle(idle)) => {
                return Err(crate::adapters::idle_error(idle))
            }
        }
    } else {
        Body::from_stream(upstream.bytes_stream())
    };
    let response = builder
        .body(body)
        .expect("response builder uses valid upstream status and headers")
        .into_response();
    Ok((status, response))
}

/// Classify an upstream 429 for the request log. A genuine quota rate limit
/// carries `retry-after` and/or `anthropic-ratelimit-*` response headers.
/// api.anthropic.com additionally rejects a subscription-OAuth request that
/// does not look like Claude Code as a bare `rate_limit_error` carrying none
/// of those headers — but that gate only exists for OAuth bearers, so a
/// headerless 429 on any other credential (an api-key Anthropic-compatible
/// provider such as Kimi or DeepSeek, or key-based passthrough) is labeled
/// `no-ratelimit-headers` instead of being blamed on client shape. Triage
/// guidance lives in the site troubleshooting page.
fn rate_limit_kind(headers: &HeaderMap, oauth_client: bool) -> &'static str {
    let has_quota_signal = headers.contains_key("retry-after")
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("anthropic-ratelimit-"));
    if has_quota_signal {
        "quota"
    } else if oauth_client {
        "client-shape-rejection"
    } else {
        "no-ratelimit-headers"
    }
}

/// Rewrite the outbound request body's `model` to the routed `upstream_model`
/// when they differ. The passthrough adapter forwards the client body verbatim,
/// so without this two things leak to the provider: a `[1m]` context-window hint
/// (which `routing::strip_context_window_hint` removes from the routing key but
/// not from the body — and api.anthropic.com does not recognize a `[1m]`-suffixed
/// model id), and an explicit `[[routes]]` `upstream_model` remap (otherwise
/// ignored for an Anthropic-provider route). The common case — body model already
/// equal to `upstream_model` — mutates nothing, so [`RequestBody`] refreshes no raw
/// bytes and preserves byte-for-byte passthrough. A changed model mutates the
/// parsed request in place and refreshes the raw bytes once.
fn normalize_upstream_model_request(body: &mut RequestBody, upstream_model: &str) {
    if body.json().get("model").and_then(serde_json::Value::as_str) == Some(upstream_model) {
        return;
    }
    body.mutate(|request| {
        let Some(model) = request.get_mut("model") else {
            return false;
        };
        let Some(current_model) = model.as_str() else {
            return false;
        };
        if current_model == upstream_model {
            return false;
        }
        *model = serde_json::Value::String(upstream_model.to_string());
        true
    });
}

fn rewrite_account_uuid_request(body: &mut RequestBody, account_uuid: Option<&str>) {
    let Some(account_uuid) = account_uuid else {
        return;
    };
    // Do the whole rewrite read-only first, and enter `mutate` only to install the
    // finished string. Two costs drive that split, both paid per pool candidate:
    // `RequestBody::mutate` runs `Arc::make_mut` before the closure can report "no
    // change", and the pool loop keeps `base_body` alive while cloning it per
    // candidate — so the tree is always shared here and entering `mutate` at all
    // costs a full deep clone of the request. Bailing out before it saves that clone
    // for a body with nothing to rewrite. Preparing the value here rather than inside
    // the closure also keeps `metadata.user_id` parsed exactly once: it is
    // client-controlled and bounded only by the inbound body limit, so parsing it in
    // both a pre-check and the closure would add a full parse of it per candidate.
    let Some(rewritten_user_id) = body
        .json()
        .pointer("/metadata/user_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|user_id| serde_json::from_str::<serde_json::Value>(user_id).ok())
        .and_then(|mut inner| {
            // Only an `account_uuid` that is already present is rewritten; this never
            // introduces one.
            let existing = inner.as_object_mut()?.get_mut("account_uuid")?;
            *existing = serde_json::Value::String(account_uuid.to_string());
            serde_json::to_string(&inner).ok()
        })
    else {
        return;
    };
    body.mutate(|outer| {
        // The pre-check above resolved this same path on the same tree, so the `else`
        // is unreachable; returning `false` there would simply leave the body as the
        // client sent it.
        let Some(user_id) = outer
            .get_mut("metadata")
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|metadata| metadata.get_mut("user_id"))
        else {
            return false;
        };
        *user_id = serde_json::Value::String(rewritten_user_id);
        true
    });
}

/// Test wrapper for the raw-byte contract at the adapter boundary.
#[cfg(test)]
fn normalize_upstream_model(body: Vec<u8>, upstream_model: &str) -> Vec<u8> {
    let Ok(mut request) = RequestBody::parse(body.clone()) else {
        return body;
    };
    normalize_upstream_model_request(&mut request, upstream_model);
    request.into_raw()
}

/// Test wrapper for the raw-byte contract at the adapter boundary.
#[cfg(test)]
fn rewrite_account_uuid(body: Vec<u8>, account_uuid: Option<&str>) -> Vec<u8> {
    let Ok(mut request) = RequestBody::parse(body.clone()) else {
        return body;
    };
    rewrite_account_uuid_request(&mut request, account_uuid);
    request.into_raw()
}

/// Build the headers sent upstream. For a passthrough provider (api.anthropic.com)
/// the client's own credential is forwarded unchanged. For an api-key provider
/// (Kimi, DeepSeek, Z.ai, OpenRouter, Vercel, …) the client's auth headers are
/// stripped and replaced with the provider's key in its configured header.
fn outbound_headers(headers: &HeaderMap, credential: &Credential) -> HeaderMap {
    let mut out = headers::filtered(headers);
    headers::strip_browser_context(&mut out);
    crate::response_coding::filter_accept_encoding(&mut out);
    match credential {
        Credential::ApiKey { value, header } => {
            out.remove("authorization");
            out.remove("x-api-key");
            match header {
                ApiKeyHeader::Bearer => {
                    if let Ok(value) = HeaderValue::from_str(&format!("Bearer {value}")) {
                        out.insert("authorization", value);
                    }
                }
                ApiKeyHeader::XApiKey => {
                    if let Ok(value) = HeaderValue::from_str(value) {
                        out.insert("x-api-key", value);
                    }
                }
            }
        }
        Credential::ClaudeOauth { access_token, .. } => {
            out.remove("authorization");
            out.remove("x-api-key");
            if let Ok(value) = HeaderValue::from_str(&format!("Bearer {access_token}")) {
                out.insert("authorization", value);
            }

            const OAUTH_BETA: &str = "oauth-2025-04-20";
            // Read every `anthropic-beta` field line: `headers::filtered` keeps
            // repeated lines, and a client may spread its betas across several.
            // Compare bytes rather than `to_str`, which rejects opaque values.
            let has_oauth_beta = out
                .get_all("anthropic-beta")
                .iter()
                .flat_map(|value| value.as_bytes().split(|&byte| byte == b','))
                .any(|token| token.trim_ascii() == OAUTH_BETA.as_bytes());
            if !has_oauth_beta {
                // `insert` replaces every existing line, so fold the readable
                // lines into the one value it writes rather than only the first.
                // An opaque line goes back as its own field line: merged in, it
                // would hide the whole value from the `to_str`-based
                // `safeguards::strip_safeguard_betas` that runs next.
                let mut merged = String::new();
                let mut opaque = Vec::new();
                for value in out.get_all("anthropic-beta") {
                    match value.to_str() {
                        Ok(line) if !line.trim().is_empty() => {
                            merged.push_str(line);
                            merged.push(',');
                        }
                        Ok(_) => {}
                        Err(_) => opaque.push(value.clone()),
                    }
                }
                merged.push_str(OAUTH_BETA);
                if let Ok(value) = HeaderValue::from_str(&merged) {
                    out.insert("anthropic-beta", value);
                    for line in opaque {
                        out.append("anthropic-beta", line);
                    }
                }
            }
        }
        Credential::KimiOauth {
            access_token,
            device_id,
        } => {
            out.remove("authorization");
            out.remove("x-api-key");
            if let Ok(value) = HeaderValue::from_str(&format!("Bearer {access_token}")) {
                out.insert("authorization", value);
            }
            // `device_id` is normally the account's stable, persisted
            // `X-Msh-Device-Id` (see `kimi::auth::msh_headers`). A
            // `token_env`-backed credential has no account file to persist one
            // in, so fall back to this process's id rather than omitting a
            // header Kimi requires on every call — a per-request id would
            // present one account to Kimi as a new device on every request.
            let device_id: &str = match device_id.as_deref() {
                Some(device_id) => device_id,
                None => crate::auth::kimi::auth::process_device_id(),
            };
            for (name, value) in crate::auth::kimi::auth::msh_headers(device_id) {
                if let Ok(value) = HeaderValue::from_str(&value) {
                    out.insert(name, value);
                }
            }
        }
        // Passthrough forwards the client's own credential unchanged — with one
        // fix-up. Claude Code's `apiKeyHelper` is an API-key mechanism: it sends
        // its output in *both* `x-api-key` and `Authorization: Bearer`. When that
        // output is a Claude *subscription OAuth* token (`sk-ant-oat…`, e.g. from
        // `shunt token`), the copy in `x-api-key` makes api.anthropic.com reject
        // the request — an OAuth token authenticates only as a bearer. Drop the
        // duplicated `x-api-key` so the bearer stands alone. A real API key in
        // `x-api-key` (the `ANTHROPIC_API_KEY` path, which sends no bearer) is
        // left untouched.
        Credential::Passthrough => strip_duplicate_oauth_api_key(&mut out),
        _ => {}
    }
    out
}

/// api.anthropic.com authenticates a subscription OAuth token only via the
/// `Authorization: Bearer` header; the same token echoed in `x-api-key` is
/// rejected as an invalid API key. When the forwarded bearer is an OAuth token
/// (`sk-ant-oat…`), remove any `x-api-key` so a client that sends both — Claude
/// Code's `apiKeyHelper` — still authenticates on passthrough.
pub(crate) fn strip_duplicate_oauth_api_key(headers: &mut HeaderMap) {
    if bearer_is_subscription_oauth(headers) {
        headers.remove("x-api-key");
    }
}

/// True when the outbound `Authorization` header carries a Claude subscription
/// OAuth token (`sk-ant-oat…`). The `Bearer` scheme is case-insensitive
/// (RFC 6750): match it without regard to case, and tolerate surrounding
/// whitespace, so an OAuth token is recognized regardless of how the client
/// spells the scheme.
pub(crate) fn bearer_is_subscription_oauth(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().split_once(' '))
        .and_then(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer").then_some(token))
        .map(|token| token.trim().starts_with("sk-ant-oat"))
        .unwrap_or(false)
}

fn upstream_url(state: &AppState, route: &Route, uri: &Uri) -> String {
    let base = state
        .config
        .provider(&route.provider)
        .map(|provider| provider.base_url.as_str())
        .unwrap_or("https://api.anthropic.com")
        .trim_end_matches('/');
    let path_and_query = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or(uri.path());
    format!("{base}{path_and_query}")
}

fn post_header_error(error: reqwest::Error) -> AdapterError {
    let message = error.to_string();
    AdapterError {
        message,
        response: Box::new(UpstreamError::from_reqwest(error).into_response()),
        failure: None,
    }
}

fn upstream_error(error: reqwest::Error) -> AdapterError {
    let message = error.to_string();
    AdapterError {
        message,
        response: Box::new(UpstreamError::from_reqwest(error).into_response()),
        failure: Some(crate::adapters::AdapterFailure::BeforeHeaders),
    }
}

/// One Anthropic-kind attempt for the multi-upstream streaming chain
/// (`proxy::chain_stream`): resolve the credential, normalize the request, and
/// run the bounded-retry send inside the committed stream. A winner relays its
/// own SSE — `message_start` included, so no synthetic start is needed — and a
/// failure hands back the client-facing error envelope plus the status for the
/// chain to classify. A pre-terminal mid-relay body failure becomes the
/// chain's terminal error event; one after the winner's `message_stop` relayed
/// ends the stream silently (the chain's post-terminal rule).
pub(crate) async fn chain_attempt(
    state: &AppState,
    route: &Route,
    uri: &Uri,
    headers: &HeaderMap,
    mut body: crate::request::RequestBody,
) -> crate::proxy::chain_stream::Attempt {
    let provider = state
        .config
        .provider(&route.provider)
        .expect("route provider was validated");
    // The same pin `forward` applies at its own entry, for the same reason:
    // this is the chain's Anthropic entry point, so without it a streaming
    // classifier request on a mixed chain would reach upstream on the model the
    // client asked for while the single-upstream path pinned it.
    let pinned;
    let route = match auto_mode_classifier::classifier_upstream_model(provider, body.json()) {
        Some(classifier_model) => {
            auto_mode_classifier::log_pin(classifier_model);
            pinned = Route {
                upstream_model: classifier_model.to_string(),
                ..route.clone()
            };
            &pinned
        }
        None => route,
    };
    let credential = match resolve_credential(&state.config, route, &state.http_client).await {
        Ok(credential) => credential,
        Err(error) => {
            // Capture before the error is consumed: the envelope the stream
            // emits is the credential error's own (a missing key is a 401),
            // and the chain must classify the attempt with that status, not
            // a gateway-synthesized 502.
            let status = error.response.status();
            let envelope = crate::error::error_body_value(*error.response).await;
            return crate::proxy::chain_stream::Attempt::Failed {
                advance: false,
                remember: false,
                envelope: crate::proxy::chain_stream::LazyEnvelope::Ready(envelope),
                status,
                retry_after: None,
                refused: false,
            };
        }
    };
    let mut request_headers = outbound_headers(headers, &credential);
    safeguards::strip_safeguard_betas(&mut request_headers, &provider.base_url);
    thinking_wrap::request_identity_encoding(&mut request_headers, provider);
    let oauth_client = bearer_is_subscription_oauth(&request_headers);
    if oauth_client && !crate::proxy::is_count_tokens(uri) {
        auto_mode_classifier::restore_claude_code_identity(&mut body, headers);
    }
    normalize_upstream_model_request(&mut body, &route.upstream_model);
    deferral::strip_unsupported_deferral(&mut body, &route.upstream_model);
    safeguards::strip_unsupported_safeguards(&mut body, &provider.base_url);
    // This path wraps a third-party winner's signatures like `relay_response`
    // does, so it has to restore them for that same upstream too, or a turn
    // served here twice running would hand the host its own signature wrapped.
    // Foreign signatures are stripped as on every other path.
    thinking_wrap::prepare_thinking(&mut body, provider);
    let body = bytes::Bytes::from(body.into_raw());
    let policy = provider.retry.policy();
    let url = upstream_url(state, route, uri);
    let client = state.http_client.clone();
    let (upstream, headers_at) = match crate::retry::send_with_retry_with_safety(
        policy,
        &route.provider,
        crate::retry::RetrySafety::NonIdempotentPost,
        || {
            crate::upstream_timeout::wait(
                state.config.server.timeouts.upstream_ttfb_ms,
                client
                    .post(url.as_str())
                    .headers(request_headers.clone())
                    .body(body.clone())
                    .send(),
            )
        },
    )
    .await
    {
        // The send resolves when the upstream's headers arrive; the frame
        // mapping below is post-header work and must not inflate the
        // header-latency sample the chain records.
        Ok(response) => (response, Instant::now()),
        Err(error) => {
            let is_timeout = matches!(error, crate::upstream_timeout::SendError::Timeout);
            let envelope = crate::error::error_body_value(
                *error
                    .into_adapter_error(|error| upstream_error(error.without_url()))
                    .response,
            )
            .await;
            return crate::proxy::chain_stream::Attempt::Failed {
                // A TTFB timeout is the configured 504 answer, not a
                // transport failure: terminal, never advanced.
                advance: !is_timeout,
                remember: false,
                envelope: crate::proxy::chain_stream::LazyEnvelope::Ready(envelope),
                status: if is_timeout {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::BAD_GATEWAY
                },
                retry_after: None,
                refused: false,
            };
        }
    };
    let status = upstream.status();
    if !status.is_success() {
        // The single-route path relays a non-2xx upstream response as the HTTP
        // response; inside the committed stream it becomes the terminal error
        // event carrying the upstream's own error body when that body is JSON
        // (the usual Anthropic error shape). The chain decides whether the
        // status advances (mirroring the loop's relayed-429 advance). Every
        // relayed status defers its body read (the pre-commit loop's
        // lazy-body rule): the fallback must not wait on a slow or
        // non-terminating error body when the status alone suffices to
        // advance, and the chain's latency sample lands at header arrival
        // instead of after the budgeted read — mirroring the Responses arm.
        // The single-route path relays the upstream's headers with its
        // status; the one the committed stream keeps is `retry-after`.
        let retry_after = upstream
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .cloned();
        // The one exception to the deferred read: a 400, 402 or 403 body is peeked
        // briefly, because an account-level refusal advances although its
        // status is terminal (#817). An exhausted chain relays the refusal's
        // own envelope. A body that is no refusal, or that the peek could not
        // finish, keeps the deferred terminal answer below.
        let upstream = match account_refusal::peek(upstream).await {
            Ok((_, Some((refusal, body)))) => {
                account_refusal::note(state, route, status, refusal);
                return crate::proxy::chain_stream::Attempt::Failed {
                    advance: true,
                    remember: true,
                    envelope: crate::proxy::chain_stream::LazyEnvelope::Ready(
                        error_envelope_from_body(status, Some(&body)),
                    ),
                    status,
                    retry_after,
                    refused: true,
                };
            }
            Ok((upstream, None)) => upstream,
            // Unreachable without an idle clock; terminal if it ever happens.
            Err(error) => {
                return crate::proxy::chain_stream::Attempt::Failed {
                    advance: false,
                    remember: true,
                    envelope: crate::proxy::chain_stream::LazyEnvelope::Ready(
                        crate::error::error_body_value(*error.response).await,
                    ),
                    status,
                    retry_after,
                    refused: false,
                };
            }
        };
        // After the peek, which needs the declared length `normalize` drops.
        let upstream = crate::response_coding::normalize(upstream);
        let envelope = crate::proxy::chain_stream::LazyEnvelope::Deferred(Box::pin(
            mapped_error_envelope(status, upstream),
        ));
        return crate::proxy::chain_stream::Attempt::Failed {
            advance: crate::proxy::failover::is_advance_status(status),
            remember: true,
            envelope,
            status,
            retry_after,
            refused: false,
        };
    }
    let upstream = crate::response_coding::normalize(upstream);
    let is_sse = upstream
        .headers()
        .get("content-type")
        .is_some_and(crate::stream_metrics::content_type_is_event_stream);
    if !is_sse {
        // The committed response is already `text/event-stream`; a non-SSE
        // success body cannot be relayed inside it (the pre-commit loop
        // relays it verbatim — a deviation the committed shape forces, see
        // `docs/upstreams-failover.md` §6). One terminal error event
        // instead.
        let envelope = crate::proxy::chain_stream::LazyEnvelope::Ready(
            crate::error::error_body_value(
                crate::error::ShuntError::bad_gateway(
                    "upstream answered the streaming request with a non-SSE response",
                )
                .into_response(),
            )
            .await,
        );
        return crate::proxy::chain_stream::Attempt::Failed {
            advance: false,
            remember: false,
            envelope,
            status: StatusCode::BAD_GATEWAY,
            retry_after: None,
            refused: false,
        };
    }
    let alias = (route.model != route.upstream_model).then(|| route.model.clone());
    // The client streaming chain carries no cap of its own, so both the frame
    // and the withheld-signature ceilings are the constants.
    let ceiling = model_rewrite::first_frame_ceiling(None);
    let frames = model_rewrite::rewrite_first_model_stream(upstream.bytes_stream(), alias, ceiling);
    let frames = thinking_wrap::wrap_signature_stream(
        frames,
        thinking_wrap::signing_key(provider),
        ceiling,
        thinking_wrap::signature_ceiling(None),
    )
    .map(|chunk| {
        chunk.map_err(|error| {
            // A pre-terminal mid-relay body failure becomes the terminal
            // SSE error event (the chain records the failure), never a
            // silently truncated stream; once the terminal frame has
            // relayed, the chain ends the relay silently.
            serde_json::json!({
                "type": "error",
                "error": {
                    "type": "api_error",
                    "message": error.without_url().to_string()
                }
            })
        })
    })
    .boxed();
    crate::proxy::chain_stream::Attempt::Winner {
        headers_at,
        relay: crate::proxy::chain_stream::RelayBuild::Ready {
            start: None,
            frames,
        },
    }
}

/// The mapped envelope for an upstream error status: the upstream's own JSON
/// error body when it parses to the Anthropic error envelope shape
/// (`type: "error"` with an object-valued `error`), else a generic
/// `api_error` naming the status. An arbitrary JSON body must never relay as
/// terminal error data a client parses as an envelope. The body read happens
/// on demand, so an advance-worthy status can move the chain on before it.
pub(crate) async fn mapped_error_envelope(
    status: StatusCode,
    upstream: reqwest::Response,
) -> serde_json::Value {
    // Budgeted: the terminal error event must not stall on a body the
    // upstream keeps open, and a huge body must not be buffered whole.
    let bytes = crate::error::bounded_upstream_text(
        upstream,
        crate::error::ERROR_ENVELOPE_BUDGET,
        crate::error::ERROR_ENVELOPE_BYTES,
    )
    .await;
    error_envelope_from_body(status, bytes.as_deref().map(str::as_bytes))
}

/// [`mapped_error_envelope`]'s shape rule on a body already read: `body` when
/// it parses to the Anthropic error envelope, else the generic `api_error`
/// naming `status` (also for `None`, a body that could not be read).
fn error_envelope_from_body(status: StatusCode, body: Option<&[u8]>) -> serde_json::Value {
    body.and_then(|body| serde_json::from_slice::<serde_json::Value>(body).ok())
        .filter(|value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some("error")
                && value.get("error").is_some_and(serde_json::Value::is_object)
        })
        .unwrap_or_else(|| {
            serde_json::json!({
                "type": "error",
                "error": {
                    "type": "api_error",
                    "message": format!("upstream returned {status}")
                }
            })
        })
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)] // Intentional cross-module test serialization.
mod binding_tests;

#[cfg(test)]
#[allow(clippy::await_holding_lock)] // Intentional cross-module test serialization.
mod tests {
    use axum::{
        body::Body,
        http::{HeaderMap, HeaderValue, StatusCode},
    };

    use crate::{accounts::CooldownScope, config::ApiKeyHeader};

    use super::{
        hold_admission_on_success, normalize_upstream_model, outbound_headers,
        quota_cooldown_scope, rate_limit_kind, rewrite_account_uuid, Credential,
    };

    fn client_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer client-token".parse().unwrap());
        headers.insert("anthropic-version", "2023-06-01".parse().unwrap());
        headers
    }

    // Build an `Authorization` value from parts so no contiguous
    // `Bearer <token>` string literal appears in the test fixtures — secret
    // scanners (e.g. Sonar S8217) flag such literals as hardcoded credentials,
    // and these are throwaway fakes.
    fn auth(scheme: &str, token: &str) -> String {
        format!("{scheme} {token}")
    }

    fn claude_route() -> super::Route {
        super::Route {
            provider: "claude".to_string(),
            adapter: crate::routing::AdapterKind::Anthropic,
            model: "claude-test".to_string(),
            upstream_model: "claude-test".to_string(),
            effort: None,
            service_tier: None,
        }
    }

    fn claude_account() -> crate::config::AccountConfig {
        crate::config::AccountConfig {
            name: "acct".to_string(),
            ..Default::default()
        }
    }

    fn quota_headers(values: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for &(name, value) in values {
            headers.insert(name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn fable_only_rejection_scopes_fable_429_cooldown() {
        let headers = quota_headers(&[("anthropic-ratelimit-unified-7d_oi-status", "rejected")]);

        assert_eq!(
            quota_cooldown_scope(StatusCode::TOO_MANY_REQUESTS, &headers, true),
            CooldownScope::Fable
        );
    }

    #[test]
    fn fable_only_rejection_on_non_fable_request_is_account_wide() {
        let headers = quota_headers(&[("anthropic-ratelimit-unified-7d_oi-status", "rejected")]);

        assert_eq!(
            quota_cooldown_scope(StatusCode::TOO_MANY_REQUESTS, &headers, false),
            CooldownScope::Account
        );
    }

    #[test]
    fn shared_rejection_keeps_fable_429_cooldown_account_wide() {
        for shared_status in [
            "anthropic-ratelimit-unified-5h-status",
            "anthropic-ratelimit-unified-7d-status",
        ] {
            let headers = quota_headers(&[
                ("anthropic-ratelimit-unified-7d_oi-status", "rejected"),
                (shared_status, "rejected"),
            ]);

            assert_eq!(
                quota_cooldown_scope(StatusCode::TOO_MANY_REQUESTS, &headers, true),
                CooldownScope::Account,
                "{shared_status} must make the cooldown account-wide"
            );
        }
    }

    #[test]
    fn fable_rejection_does_not_scope_non_429_cooldown() {
        let headers = quota_headers(&[("anthropic-ratelimit-unified-7d_oi-status", "rejected")]);

        assert_eq!(
            quota_cooldown_scope(StatusCode::INTERNAL_SERVER_ERROR, &headers, true),
            CooldownScope::Account
        );
    }

    #[test]
    fn plain_fable_429_cooldown_is_account_wide() {
        assert_eq!(
            quota_cooldown_scope(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), true),
            CooldownScope::Account
        );
    }

    #[tokio::test]
    async fn relayed_non_success_releases_admission_immediately() {
        let pool = std::sync::Arc::new(crate::accounts::AccountPool::new());
        let account = claude_account();
        let admission = pool
            .clone()
            .try_admit("claude", &account, 1, false)
            .expect("first admission");
        let response = axum::response::Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("not found"))
            .unwrap();

        let response = hold_admission_on_success(StatusCode::NOT_FOUND, response, Some(admission));

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(
            pool.try_admit("claude", &account, 1, false).is_some(),
            "a relayed error must release the storm-control slot before its body is consumed"
        );
    }

    #[tokio::test]
    async fn retry_upstream_returns_response_on_success() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let state =
            super::AppState::new(crate::config::Config::default(), reqwest::Client::new()).unwrap();

        let response = super::retry_upstream(
            &state,
            &claude_route(),
            &claude_account(),
            &server.uri(),
            &HeaderMap::new(),
            &[],
            "retry failed",
        )
        .await
        .expect("a 200 send should not fail")
        .expect("a 200 upstream should be handed back to the caller");
        assert!(response.status().is_success());
    }

    /// A credential resolution failure keeps the credential's own status:
    /// the terminal envelope is a 401 authentication error, so the chain
    /// must classify the attempt as 401 — a 502 would misreport the
    /// emitted envelope in `shunt.requests` and the request span.
    #[tokio::test]
    async fn chain_attempt_keeps_the_credential_failure_status() {
        let mut config = crate::config::Config::default();
        // Deterministic 401 with no env or store reads: an api-key provider
        // whose key env var is absent.
        let anthropic = config
            .providers
            .get_mut("anthropic")
            .expect("built-in anthropic provider");
        anthropic.auth = crate::config::AuthMode::ApiKey;
        anthropic.api_key_env = Some("SHUNT_CHAIN_TEST_API_KEY_MISSING".to_string());
        let state = super::AppState::new(config, reqwest::Client::new()).unwrap();
        let route = super::Route {
            provider: "anthropic".to_string(),
            adapter: crate::routing::AdapterKind::Anthropic,
            model: "claude-test".to_string(),
            upstream_model: "claude-test".to_string(),
            effort: None,
            service_tier: None,
        };
        let uri: axum::http::Uri = "https://api.example.invalid/v1/messages".parse().unwrap();
        let body = crate::request::RequestBody::parse(
            b"{\"model\":\"claude-test\",\"max_tokens\":16,\"messages\":[]}".to_vec(),
        )
        .unwrap();
        let attempt = super::chain_attempt(&state, &route, &uri, &client_headers(), body).await;
        match attempt {
            crate::proxy::chain_stream::Attempt::Failed { status, .. } => {
                assert_eq!(status, StatusCode::UNAUTHORIZED);
            }
            _ => panic!("expected a failed attempt, got a winner"),
        }
    }

    /// The classifier pin is applied at `forward`'s entry, but the multi-upstream
    /// streaming chain enters this adapter through `chain_attempt` instead. That
    /// path has to pin the model too, or a streaming classifier request on a
    /// mixed chain reaches upstream on the model the client asked for while the
    /// single-upstream path pins it (PR #608 review).
    #[tokio::test]
    async fn chain_attempt_pins_the_classifier_request_to_the_configured_model() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(BodyModelIs("claude-sonnet-5"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"ok":true}"#))
            .expect(1)
            .mount(&upstream)
            .await;

        let mut config = crate::config::Config::default();
        let anthropic = config
            .providers
            .get_mut("anthropic")
            .expect("built-in anthropic provider");
        // Default `passthrough` auth: the credential is the client's own header,
        // so the attempt resolves without reading the environment or a store.
        anthropic.base_url = upstream.uri();
        anthropic.classifier_model = Some("claude-sonnet-5".to_string());
        let state = super::AppState::new(config, reqwest::Client::new()).unwrap();

        let route = super::Route {
            provider: "anthropic".to_string(),
            adapter: crate::routing::AdapterKind::Anthropic,
            model: "claude-opus-5".to_string(),
            upstream_model: "claude-opus-5".to_string(),
            effort: None,
            service_tier: None,
        };
        let uri: axum::http::Uri = "/v1/messages".parse().unwrap();
        let body = crate::request::RequestBody::parse(
            serde_json::to_vec(&serde_json::json!({
                "model": "claude-opus-5",
                "max_tokens": 16,
                "system": [{
                    "type": "text",
                    "text": "You are a security monitor for autonomous AI coding agents.",
                }],
                "messages": [],
            }))
            .unwrap(),
        )
        .unwrap();

        let _ = super::chain_attempt(&state, &route, &uri, &client_headers(), body).await;

        // The mock's `.expect(1)` is what asserts the pin: it only matches a
        // forwarded body whose `model` is the configured classifier model, so a
        // `chain_attempt` that normalized on `route.upstream_model` fails here.
        upstream.verify().await;
    }

    /// Matches on the forwarded body's `model` field alone — the classifier path
    /// also rewrites `system`, so pinning the whole body would couple this test
    /// to a mutation it is not about.
    struct BodyModelIs(&'static str);

    impl wiremock::Match for BodyModelIs {
        fn matches(&self, request: &wiremock::Request) -> bool {
            let Ok(body) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
                return false;
            };
            body.get("model").and_then(serde_json::Value::as_str) == Some(self.0)
        }
    }

    /// An upstream body that parses but is not an Anthropic error envelope
    /// must not relay verbatim as the terminal error data: clients parse the
    /// data field as an envelope, and an arbitrary object would break them.
    #[tokio::test]
    async fn mapped_error_envelope_rejects_a_non_envelope_json_body() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(500).set_body_string(r#"{"foo": "not an envelope"}"#),
            )
            .mount(&server)
            .await;
        let upstream = reqwest::Client::new()
            .get(format!("{}/e", server.uri()))
            .send()
            .await
            .unwrap();

        let envelope =
            super::mapped_error_envelope(StatusCode::INTERNAL_SERVER_ERROR, upstream).await;

        assert_eq!(envelope["error"]["type"], "api_error");
        assert!(
            envelope["error"]["message"]
                .as_str()
                .unwrap()
                .contains("500"),
            "the fallback names the upstream status, got: {envelope}"
        );
    }

    /// A body in the real Anthropic error shape relays as-is: the upstream's
    /// own error type and message are the diagnosis the client sees.
    #[tokio::test]
    async fn mapped_error_envelope_relays_a_valid_envelope() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(529).set_body_string(
                r#"{"type":"error","error":{"type":"overloaded_error","message":"try later"}}"#,
            ))
            .mount(&server)
            .await;
        let upstream = reqwest::Client::new()
            .get(format!("{}/e", server.uri()))
            .send()
            .await
            .unwrap();

        let envelope =
            super::mapped_error_envelope(StatusCode::SERVICE_UNAVAILABLE, upstream).await;

        assert_eq!(envelope["error"]["type"], "overloaded_error");
        assert_eq!(envelope["error"]["message"], "try later");
    }

    #[tokio::test]
    async fn retry_upstream_signals_failover_on_transport_error() {
        let state =
            super::AppState::new(crate::config::Config::default(), reqwest::Client::new()).unwrap();

        // Port 1 refuses immediately, so the send and its one resend both return a
        // transport error and the helper must cool the account down and return
        // None (fail over).
        let outcome = super::retry_upstream(
            &state,
            &claude_route(),
            &claude_account(),
            "http://127.0.0.1:1/v1/messages",
            &HeaderMap::new(),
            &[],
            "retry failed",
        )
        .await
        .expect("a transport failure should be handled as failover");
        assert!(
            outcome.is_none(),
            "a transport error should signal fail-over"
        );
    }

    #[test]
    fn passthrough_forwards_client_credential_unchanged() {
        let out = outbound_headers(&client_headers(), &Credential::Passthrough);
        assert_eq!(out.get("authorization").unwrap(), "Bearer client-token");
        assert_eq!(out.get("anthropic-version").unwrap(), "2023-06-01");
    }

    #[test]
    fn passthrough_drops_duplicate_x_api_key_for_oauth_bearer() {
        // Claude Code's `apiKeyHelper` sends its OAuth token in BOTH headers;
        // the copy in `x-api-key` would make api.anthropic.com reject the token.
        let oauth = auth("Bearer", "sk-ant-oat01-abc");
        let mut headers = HeaderMap::new();
        headers.insert("authorization", oauth.parse().unwrap());
        headers.insert("x-api-key", "sk-ant-oat01-abc".parse().unwrap());
        headers.insert("anthropic-version", "2023-06-01".parse().unwrap());

        let out = outbound_headers(&headers, &Credential::Passthrough);
        // Bearer OAuth token survives; the poisoned x-api-key is removed.
        assert_eq!(out.get("authorization").unwrap(), oauth.as_str());
        assert!(out.get("x-api-key").is_none());
        assert_eq!(out.get("anthropic-version").unwrap(), "2023-06-01");
    }

    #[test]
    fn passthrough_keeps_real_api_key_in_x_api_key() {
        // The `ANTHROPIC_API_KEY` path sends a real key in x-api-key and no
        // bearer — it must be forwarded untouched.
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "sk-ant-api03-realkey".parse().unwrap());
        headers.insert("anthropic-version", "2023-06-01".parse().unwrap());

        let out = outbound_headers(&headers, &Credential::Passthrough);
        assert_eq!(out.get("x-api-key").unwrap(), "sk-ant-api03-realkey");
        assert!(out.get("authorization").is_none());
    }

    #[test]
    fn passthrough_keeps_x_api_key_when_bearer_is_not_oauth() {
        // A non-OAuth bearer (e.g. a real API key returned by apiKeyHelper, which
        // Anthropic reads from x-api-key) leaves x-api-key in place.
        let api_bearer = auth("Bearer", "sk-ant-api03-key");
        let mut headers = HeaderMap::new();
        headers.insert("authorization", api_bearer.parse().unwrap());
        headers.insert("x-api-key", "sk-ant-api03-key".parse().unwrap());

        let out = outbound_headers(&headers, &Credential::Passthrough);
        assert_eq!(out.get("x-api-key").unwrap(), "sk-ant-api03-key");
        assert_eq!(out.get("authorization").unwrap(), api_bearer.as_str());
    }

    #[test]
    fn passthrough_drops_duplicate_x_api_key_for_lowercase_bearer_oauth() {
        // The scheme is matched case-insensitively (`Bearer ` / `bearer `); a
        // lowercase-prefixed OAuth token must still get its duplicate stripped.
        let oauth = auth("bearer", "sk-ant-oat01-abc");
        let mut headers = HeaderMap::new();
        headers.insert("authorization", oauth.parse().unwrap());
        headers.insert("x-api-key", "sk-ant-oat01-abc".parse().unwrap());

        let out = outbound_headers(&headers, &Credential::Passthrough);
        assert_eq!(out.get("authorization").unwrap(), oauth.as_str());
        assert!(out.get("x-api-key").is_none());
    }

    #[test]
    fn passthrough_drops_duplicate_x_api_key_for_uppercase_bearer_oauth() {
        // The `Bearer` scheme is case-insensitive (RFC 6750/7235); an
        // upper-cased scheme must still strip the duplicate.
        let oauth = auth("BEARER", "sk-ant-oat01-abc");
        let mut headers = HeaderMap::new();
        headers.insert("authorization", oauth.parse().unwrap());
        headers.insert("x-api-key", "sk-ant-oat01-abc".parse().unwrap());

        let out = outbound_headers(&headers, &Credential::Passthrough);
        assert_eq!(out.get("authorization").unwrap(), oauth.as_str());
        assert!(out.get("x-api-key").is_none());
    }

    #[test]
    fn api_key_bearer_replaces_client_credential() {
        let out = outbound_headers(
            &client_headers(),
            &Credential::ApiKey {
                value: "provider-key".to_string(),
                header: ApiKeyHeader::Bearer,
            },
        );
        assert_eq!(out.get("authorization").unwrap(), "Bearer provider-key");
        assert!(out.get("x-api-key").is_none());
        // Non-auth client headers still pass through.
        assert_eq!(out.get("anthropic-version").unwrap(), "2023-06-01");
    }

    #[test]
    fn api_key_x_api_key_replaces_client_credential() {
        let out = outbound_headers(
            &client_headers(),
            &Credential::ApiKey {
                value: "provider-key".to_string(),
                header: ApiKeyHeader::XApiKey,
            },
        );
        assert_eq!(out.get("x-api-key").unwrap(), "provider-key");
        assert!(out.get("authorization").is_none());
    }

    #[test]
    fn claude_oauth_sets_bearer_strips_client_auth_and_adds_beta() {
        let mut headers = client_headers();
        headers.insert("x-api-key", "client-key".parse().unwrap());
        let out = outbound_headers(
            &headers,
            &Credential::ClaudeOauth {
                access_token: "oauth-token".to_string(),
                account_uuid: None,
            },
        );
        assert_eq!(out.get("authorization").unwrap(), "Bearer oauth-token");
        assert!(out.get("x-api-key").is_none());
        assert_eq!(out.get("anthropic-beta").unwrap(), "oauth-2025-04-20");
    }

    #[test]
    fn claude_oauth_appends_beta_without_duplication() {
        let credential = Credential::ClaudeOauth {
            access_token: "oauth-token".to_string(),
            account_uuid: None,
        };
        let mut headers = client_headers();
        headers.insert("anthropic-beta", "feature-a".parse().unwrap());
        let appended = outbound_headers(&headers, &credential);
        assert_eq!(
            appended.get("anthropic-beta").unwrap(),
            "feature-a,oauth-2025-04-20"
        );

        headers.insert(
            "anthropic-beta",
            "feature-a, oauth-2025-04-20".parse().unwrap(),
        );
        let unchanged = outbound_headers(&headers, &credential);
        assert_eq!(
            unchanged.get("anthropic-beta").unwrap(),
            "feature-a, oauth-2025-04-20"
        );
    }

    fn beta_lines(headers: &HeaderMap) -> Vec<&str> {
        headers
            .get_all("anthropic-beta")
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect()
    }

    #[test]
    fn claude_oauth_keeps_every_beta_line_when_adding_the_oauth_beta() {
        let credential = Credential::ClaudeOauth {
            access_token: "oauth-token".to_string(),
            account_uuid: None,
        };
        let mut headers = client_headers();
        headers.append("anthropic-beta", "feature-a".parse().unwrap());
        headers.append("anthropic-beta", "feature-b,feature-c".parse().unwrap());
        let out = outbound_headers(&headers, &credential);
        assert_eq!(
            beta_lines(&out),
            ["feature-a,feature-b,feature-c,oauth-2025-04-20"]
        );
    }

    #[test]
    fn claude_oauth_leaves_beta_lines_alone_when_a_later_line_has_the_oauth_beta() {
        let credential = Credential::ClaudeOauth {
            access_token: "oauth-token".to_string(),
            account_uuid: None,
        };
        let mut headers = client_headers();
        headers.append("anthropic-beta", "feature-a".parse().unwrap());
        headers.append(
            "anthropic-beta",
            "oauth-2025-04-20,feature-b".parse().unwrap(),
        );
        let out = outbound_headers(&headers, &credential);
        assert_eq!(
            beta_lines(&out),
            ["feature-a", "oauth-2025-04-20,feature-b"]
        );
    }

    #[test]
    fn claude_oauth_reads_opaque_beta_lines_as_bytes() {
        let credential = Credential::ClaudeOauth {
            access_token: "oauth-token".to_string(),
            account_uuid: None,
        };
        // A non-ASCII line that already carries the OAuth beta: left alone.
        let mut headers = client_headers();
        headers.append("anthropic-beta", "feature-a".parse().unwrap());
        headers.append(
            "anthropic-beta",
            HeaderValue::from_bytes(b"\xff,oauth-2025-04-20").unwrap(),
        );
        let out = outbound_headers(&headers, &credential);
        assert_eq!(
            beta_bytes(&out),
            [&b"feature-a"[..], &b"\xff,oauth-2025-04-20"[..]]
        );

        // A non-ASCII line without it: kept byte for byte, as its own line
        // after the merged readable ones.
        let mut headers = client_headers();
        headers.append("anthropic-beta", "feature-a".parse().unwrap());
        headers.append("anthropic-beta", HeaderValue::from_bytes(b"\xff").unwrap());
        let out = outbound_headers(&headers, &credential);
        assert_eq!(
            beta_bytes(&out),
            [&b"feature-a,oauth-2025-04-20"[..], &b"\xff"[..]]
        );
    }

    fn beta_bytes(headers: &HeaderMap) -> Vec<&[u8]> {
        headers
            .get_all("anthropic-beta")
            .iter()
            .map(HeaderValue::as_bytes)
            .collect()
    }

    /// The merge must leave the readable betas readable for the safeguard
    /// strip that runs right after it on a non-first-party host: an opaque line
    /// beside a `dangerous-tool-use-*` beta must not shield that beta.
    #[test]
    fn claude_oauth_merge_keeps_safeguard_betas_strippable_next_to_an_opaque_line() {
        let credential = Credential::ClaudeOauth {
            access_token: "oauth-token".to_string(),
            account_uuid: None,
        };
        let mut headers = client_headers();
        headers.append(
            "anthropic-beta",
            "dangerous-tool-use-2026-09-03,feature-a".parse().unwrap(),
        );
        headers.append("anthropic-beta", HeaderValue::from_bytes(b"\xff").unwrap());
        let mut out = outbound_headers(&headers, &credential);
        super::safeguards::strip_safeguard_betas(&mut out, "http://127.0.0.1:9");
        let readable = out
            .get_all("anthropic-beta")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            !readable.contains("dangerous-tool-use-"),
            "the safeguard beta must be stripped, got {readable:?}"
        );
        assert!(readable.contains("feature-a") && readable.contains("oauth-2025-04-20"));
    }

    #[test]
    fn kimi_oauth_sets_bearer_strips_client_auth_and_adds_msh_headers() {
        let mut headers = client_headers();
        headers.insert("x-api-key", "client-key".parse().unwrap());
        let out = outbound_headers(
            &headers,
            &Credential::KimiOauth {
                access_token: "kimi-token".to_string(),
                device_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
            },
        );
        assert_eq!(out.get("authorization").unwrap(), "Bearer kimi-token");
        assert!(out.get("x-api-key").is_none());
        assert_eq!(out.get("x-msh-platform").unwrap(), "shunt");
        assert_eq!(out.get("x-msh-version").unwrap(), env!("CARGO_PKG_VERSION"));
        assert_eq!(
            out.get("x-msh-device-id").unwrap(),
            "11111111-1111-1111-1111-111111111111"
        );
        assert!(!out.get("x-msh-device-name").unwrap().is_empty());
        assert!(!out.get("x-msh-device-model").unwrap().is_empty());
    }

    #[test]
    fn kimi_oauth_without_a_stored_device_id_reuses_one_id_across_requests() {
        // A `token_env`-backed credential has no account file to persist a
        // device id in. outbound_headers must still send every X-Msh-* header
        // Kimi requires, and the fallback id must be stable across requests:
        // minting a fresh one per call would present a single account to Kimi
        // as a different device on every request.
        let credential = Credential::KimiOauth {
            access_token: "kimi-token".to_string(),
            device_id: None,
        };
        let first = outbound_headers(&client_headers(), &credential);
        let second = outbound_headers(&client_headers(), &credential);

        assert_eq!(first.get("authorization").unwrap(), "Bearer kimi-token");
        let first_id = first.get("x-msh-device-id").unwrap();
        assert!(!first_id.is_empty());
        assert_eq!(first_id, second.get("x-msh-device-id").unwrap());
        // ...and it must not silently collide with a stored account's id.
        let stored = outbound_headers(
            &client_headers(),
            &Credential::KimiOauth {
                access_token: "kimi-token".to_string(),
                device_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
            },
        );
        assert_ne!(first_id, stored.get("x-msh-device-id").unwrap());
    }

    #[test]
    fn rewrite_account_uuid_replaces_stringified_inner_field() {
        let inner = serde_json::json!({"account_uuid":"old","device":"cli"}).to_string();
        let body = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4-6",
            "metadata": {"user_id": inner}
        }))
        .unwrap();
        let out = rewrite_account_uuid(body, Some("selected"));
        let outer: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let inner: serde_json::Value =
            serde_json::from_str(outer["metadata"]["user_id"].as_str().unwrap()).unwrap();
        assert_eq!(inner["account_uuid"], "selected");
        assert_eq!(inner["device"], "cli");
    }

    /// Every shape the rewrite must decline. The bodies carry non-canonical spacing
    /// on purpose: `RequestBody::mutate` re-serializes the whole request, so if any
    /// of these wrongly entered it the output would come back canonicalized even
    /// though nothing changed.
    #[test]
    fn rewrite_account_uuid_leaves_unusable_bodies_untouched() {
        for (body, uuid) in [
            (br#"{"model":"claude-sonnet-4-6"}"#.to_vec(), Some("new")),
            (b"not json".to_vec(), Some("new")),
            (
                br#"{"metadata":{"user_id":"{\"account_uuid\":\"old\"}"}}"#.to_vec(),
                None,
            ),
            // `metadata` is not an object.
            (br#"{ "metadata": "not-an-object" }"#.to_vec(), Some("new")),
            (br#"{ "metadata": [1, 2] }"#.to_vec(), Some("new")),
            (br#"{ "metadata": null }"#.to_vec(), Some("new")),
            // `metadata.user_id` is not a string.
            (
                br#"{ "metadata": { "user_id": 42 } }"#.to_vec(),
                Some("new"),
            ),
            (
                br#"{ "metadata": { "user_id": {"account_uuid": "old"} } }"#.to_vec(),
                Some("new"),
            ),
            // `metadata.user_id` is a string but not parseable JSON.
            (
                br#"{ "metadata": { "user_id": "not json" } }"#.to_vec(),
                Some("new"),
            ),
            // The inner blob parses but is not an object.
            (
                br#"{ "metadata": { "user_id": "[1, 2]" } }"#.to_vec(),
                Some("new"),
            ),
            // The inner object has no `account_uuid` to replace — one is never added.
            (
                br#"{ "metadata": { "user_id": "{\"device\":\"cli\"}" } }"#.to_vec(),
                Some("new"),
            ),
        ] {
            let original = body.clone();
            assert_eq!(
                rewrite_account_uuid(body, uuid),
                original,
                "body was modified: {}",
                String::from_utf8_lossy(&original)
            );
        }
    }

    /// A present `account_uuid` is replaced whatever its current JSON type, so the
    /// early return must not mistake a null or numeric one for "nothing to rewrite".
    #[test]
    fn rewrite_account_uuid_replaces_a_non_string_inner_value() {
        for existing in ["null", "42", r#"{"nested":true}"#] {
            let inner = format!(r#"{{"account_uuid":{existing},"device":"cli"}}"#);
            let body = serde_json::to_vec(&serde_json::json!({
                "metadata": {"user_id": inner}
            }))
            .unwrap();

            let out = rewrite_account_uuid(body, Some("selected"));

            let outer: serde_json::Value = serde_json::from_slice(&out).unwrap();
            let inner: serde_json::Value =
                serde_json::from_str(outer["metadata"]["user_id"].as_str().unwrap()).unwrap();
            assert_eq!(inner["account_uuid"], "selected", "existing was {existing}");
            assert_eq!(inner["device"], "cli");
        }
    }

    #[test]
    fn rate_limit_with_retry_after_is_quota() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "7".parse().unwrap());
        assert_eq!(rate_limit_kind(&headers, true), "quota");
        assert_eq!(rate_limit_kind(&headers, false), "quota");
    }

    #[test]
    fn rate_limit_with_anthropic_ratelimit_headers_is_quota() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "anthropic-ratelimit-unified-status",
            "allowed_warning".parse().unwrap(),
        );
        assert_eq!(rate_limit_kind(&headers, true), "quota");
    }

    #[test]
    fn headerless_rate_limit_on_oauth_is_client_shape_rejection() {
        // The OAuth "must look like Claude Code" gate returns a bare 429 with
        // neither retry-after nor any anthropic-ratelimit-* header.
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("request-id", "req_123".parse().unwrap());
        assert_eq!(rate_limit_kind(&headers, true), "client-shape-rejection");
    }

    #[test]
    fn headerless_rate_limit_on_non_oauth_is_not_blamed_on_client_shape() {
        // The gate only exists for subscription OAuth bearers; an api-key
        // Anthropic-compatible provider (Kimi, DeepSeek, …) answering 429
        // without rate-limit headers is a real rate limit, not a shape issue.
        let headers = HeaderMap::new();
        assert_eq!(rate_limit_kind(&headers, false), "no-ratelimit-headers");
    }

    #[test]
    fn normalize_rewrites_model_when_upstream_differs() {
        // A `[1m]` context-window hint must not reach the provider verbatim.
        let body = br#"{"model":"claude-sonnet-4-6[1m]","max_tokens":1}"#.to_vec();
        let out = normalize_upstream_model(body, "claude-sonnet-4-6");
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["model"], "claude-sonnet-4-6");
        // The rest of the body survives the rewrite.
        assert_eq!(value["max_tokens"], 1);
    }

    #[test]
    fn normalize_leaves_body_untouched_when_model_matches() {
        // Common case: byte-for-byte passthrough, no re-serialization.
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":1}"#.to_vec();
        let original = body.clone();
        let out = normalize_upstream_model(body, "claude-sonnet-4-6");
        assert_eq!(out, original);
    }

    #[test]
    fn normalize_leaves_non_json_body_untouched() {
        let body = b"not json".to_vec();
        let original = body.clone();
        let out = normalize_upstream_model(body, "claude-sonnet-4-6");
        assert_eq!(out, original);
    }

    /// A terminal non-advance status defers its error-body read like the
    /// Responses arm: the chain records the latency sample when the attempt
    /// returns at header arrival, never after the (budgeted) body read.
    #[tokio::test]
    async fn chain_attempt_defers_the_terminal_status_body_read() {
        let _env_lock = crate::config::test_env_lock();
        let stalled = crate::testutil::StalledBody::start(StatusCode::BAD_REQUEST, "{", "}").await;
        let mut config = crate::config::Config::default();
        let anthropic = config
            .providers
            .get_mut("anthropic")
            .expect("built-in anthropic provider");
        anthropic.auth = crate::config::AuthMode::ApiKey;
        anthropic.api_key_env = Some("SHUNT_CHAIN_STALLED_400_KEY".to_string());
        anthropic.base_url = stalled.base_url.clone();
        std::env::set_var("SHUNT_CHAIN_STALLED_400_KEY", "stalled-400-probe");
        let state = super::AppState::new(config, reqwest::Client::new()).unwrap();
        let route = super::Route {
            provider: "anthropic".to_string(),
            adapter: crate::routing::AdapterKind::Anthropic,
            model: "claude-test".to_string(),
            upstream_model: "claude-test".to_string(),
            effort: None,
            service_tier: None,
        };
        let uri: axum::http::Uri = "https://api.example.invalid/v1/messages".parse().unwrap();
        let body = crate::request::RequestBody::parse(
            b"{\"model\":\"claude-test\",\"max_tokens\":16,\"messages\":[]}".to_vec(),
        )
        .unwrap();
        let attempt = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::chain_attempt(&state, &route, &uri, &client_headers(), body),
        )
        .await
        .expect(
            "the classified failure returns at header arrival, before the stalled body resolves",
        );
        let envelope = match attempt {
            crate::proxy::chain_stream::Attempt::Failed {
                advance,
                remember,
                envelope,
                status,
                ..
            } => {
                assert!(!advance, "a 400 is terminal");
                assert!(remember, "a relayed status is remembered");
                assert_eq!(status, StatusCode::BAD_REQUEST);
                envelope
            }
            _ => panic!("expected a failed attempt, got a winner"),
        };
        let (resolved, _) = tokio::join!(async { envelope.resolve().await }, stalled.release());
        assert!(
            resolved.get("error").is_some(),
            "the envelope maps the 400, got {resolved:?}"
        );
        std::env::remove_var("SHUNT_CHAIN_STALLED_400_KEY");
    }

    /// Run one committed-chain attempt against a mock answering `status` with
    /// `body`, on an `api_key` provider so no client credential is needed.
    /// Also hands back the state the attempt ran on, for a test that reads
    /// what the attempt recorded there.
    async fn chain_attempt_answered_with_state(
        status: u16,
        body: &'static str,
    ) -> (crate::proxy::chain_stream::Attempt, super::AppState) {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _env_lock = crate::config::test_env_lock();
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
            .mount(&upstream)
            .await;
        let mut config = crate::config::Config::default();
        let anthropic = config
            .providers
            .get_mut("anthropic")
            .expect("built-in anthropic provider");
        anthropic.auth = crate::config::AuthMode::ApiKey;
        anthropic.api_key_env = Some("SHUNT_CHAIN_REFUSAL_KEY".to_string());
        anthropic.base_url = upstream.uri();
        std::env::set_var("SHUNT_CHAIN_REFUSAL_KEY", "refusal-probe");
        let state = super::AppState::new(config, reqwest::Client::new()).unwrap();
        let route = super::Route {
            provider: "anthropic".to_string(),
            adapter: crate::routing::AdapterKind::Anthropic,
            model: "claude-test".to_string(),
            upstream_model: "claude-test".to_string(),
            effort: None,
            service_tier: None,
        };
        let uri: axum::http::Uri = "/v1/messages".parse().unwrap();
        let request = crate::request::RequestBody::parse(
            b"{\"model\":\"claude-test\",\"max_tokens\":16,\"messages\":[]}".to_vec(),
        )
        .unwrap();
        let attempt = super::chain_attempt(&state, &route, &uri, &client_headers(), request).await;
        std::env::remove_var("SHUNT_CHAIN_REFUSAL_KEY");
        (attempt, state)
    }

    const SPEND_LIMIT_400: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"You have reached your specified API usage limits. You will regain access on 2026-11-01 at 00:00 UTC."}}"#;
    const BILLING_402: &str =
        r#"{"type":"error","error":{"type":"billing_error","message":"Payment required."}}"#;

    /// A refusal on the committed streaming chain advances although its status
    /// is terminal, and carries the upstream's own envelope for an exhausted
    /// chain to relay (#817).
    #[tokio::test]
    async fn chain_attempt_advances_on_an_account_refusal() {
        for (status, body) in [(400, SPEND_LIMIT_400), (402, BILLING_402)] {
            match chain_attempt_answered_with_state(status, body).await.0 {
                crate::proxy::chain_stream::Attempt::Failed {
                    advance,
                    remember,
                    envelope,
                    status: failed,
                    ..
                } => {
                    assert!(advance, "a {status} refusal advances");
                    assert!(remember, "a relayed refusal is remembered");
                    assert_eq!(failed.as_u16(), status);
                    let expected: serde_json::Value = serde_json::from_str(body).unwrap();
                    assert_eq!(envelope.resolve().await, expected, "status {status}");
                }
                _ => panic!("expected a failed attempt, got a winner"),
            }
        }
    }

    /// A refusal on the committed chain starts the `api_key` upstream's skip
    /// window where it is classified, as the ordered chain's does (#817).
    #[tokio::test]
    async fn chain_attempt_skips_an_api_key_upstream_that_refused() {
        let (_, state) = chain_attempt_answered_with_state(400, SPEND_LIMIT_400).await;
        assert!(state.accounts.upstream_skips().is_skipped("anthropic"));
    }

    /// The positive twin: a validation 400 is read but stays terminal, with
    /// the upstream's envelope still deferred to the terminal event.
    #[tokio::test]
    async fn chain_attempt_keeps_a_validation_400_terminal() {
        let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages: field required"}}"#;
        match chain_attempt_answered_with_state(400, body).await.0 {
            crate::proxy::chain_stream::Attempt::Failed {
                advance,
                remember,
                envelope,
                status,
                ..
            } => {
                assert!(!advance, "a validation 400 is terminal");
                assert!(remember);
                assert_eq!(status, StatusCode::BAD_REQUEST);
                let expected: serde_json::Value = serde_json::from_str(body).unwrap();
                assert_eq!(envelope.resolve().await, expected);
            }
            _ => panic!("expected a failed attempt, got a winner"),
        }
    }

    /// An alias route's non-streaming `200` whose body breaks after its headers
    /// is a turn cut before `message_stop`, and carries the marker
    /// `routing::serve` reads back; a relayed refusal cut the same way does not.
    #[tokio::test]
    async fn a_broken_alias_body_is_marked_only_on_a_success() {
        let state =
            super::AppState::new(crate::config::Config::default(), reqwest::Client::new()).unwrap();
        let route = super::Route {
            model: "alias".to_string(),
            ..claude_route()
        };
        for (status, marked) in [(200, true), (500, false)] {
            let chunks = futures_util::stream::iter([
                Ok(bytes::Bytes::from_static(b"{\"id\":\"msg_1\"")),
                Err(std::io::Error::other("connection reset")),
            ]);
            let upstream = reqwest::Response::from(
                axum::http::Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(reqwest::Body::wrap_stream(chunks))
                    .unwrap(),
            );
            let error = super::relay_response(
                &state,
                &route,
                upstream,
                None,
                crate::adapters::ResponseBounds {
                    max_bytes: Some(1 << 20),
                    idle: None,
                },
            )
            .await
            .expect_err("a broken body is an error");
            assert!(error.failure.is_none());
            assert_eq!(
                error
                    .response
                    .extensions()
                    .get::<crate::adapters::UpstreamBodyBroke>()
                    .is_some(),
                marked,
                "status {status}"
            );
        }
    }
}
