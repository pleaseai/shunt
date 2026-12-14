//! Helpers shared by the integration test binaries.
//!
//! `mod common;` pulls this in. Each binary compiles its own copy of everything
//! here, which is exactly right for [`EnvVars`]: the hazard it guards is
//! per-process, and the test binaries are separate processes.

// Every binary uses a different part of this module. The rest is not dead code,
// it is code this binary happens not to need.
#![allow(dead_code)]

pub mod codex_jwt;
pub mod jwt;
pub mod log_capture;

/// Serializes every test in a binary that touches the process environment.
///
/// The hazard is not two tests sharing a variable name — it is `setenv` itself.
/// It may reallocate the single global `environ` array, so a write to *any*
/// variable can be observed by a concurrent `getenv` for an *unrelated* one as a
/// missing value. The gateway calls `env::var(token_env)` per request while
/// resolving a `token_env` account (`src/auth/mod.rs`), and `AdminConfig::resolve`
/// reads `tokens_env` as the router is built, so an unsynchronized `set_var` in a
/// sibling test makes that account look unconfigured, the pool run out of
/// candidates, and the request fail with 502 (issue #507).
///
/// So the rule is not "hold this when you touch the refresh env vars"; it is
/// **hold it for the whole body of any test that touches the environment at
/// all** — writers and readers alike, and across the read that resolves the
/// config as well as the cleanup. Holding it for the write alone excludes
/// nothing.
///
/// It also has to be *one* lock. Per-variable-family locks look like
/// serialization and provide none: a writer holding the `SHUNT_CLAUDE_*` lock
/// still reallocates `environ` under a reader holding the `SHUNT_ADMIN_*` one.
/// `tests/admin_surface.rs` had three such locks, so 32 of its tests "held the
/// lock" and none of them were serialized against the other two groups
/// (issue #539).
///
/// A tokio mutex, because it is held across the `.await`s of a request.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Process environment variables owned by one test, restored when it ends.
///
/// Restored, not merely removed: the value each name had before the test is put
/// back, so a variable the surrounding environment had set survives a test that
/// overrode it. For the usual case — a `SHUNT_TEST_*` name nothing else sets —
/// that is a removal.
///
/// The restore is a `Drop`, so it happens when an assertion, an `unwrap`, or
/// the request itself panics — which a cleanup line at the end of a test body
/// cannot do. [`ENV_LOCK`] is released only after it, so no sibling observes the
/// variables on their way out.
///
/// Bind it for the whole test — `let _env = common::set_env(..).await;`. Do not
/// write `let _ = ...`: that drops the guard immediately, releasing the lock and
/// unsetting the variables before the test has done anything.
///
/// The `#[must_use]` below catches only the bare-statement form of that mistake
/// (`common::set_env(..).await;` with no binding at all). It cannot catch
/// `let _ = ...`, which is the idiom rustc itself suggests for *silencing* the
/// lint — so that spelling stays a rule this comment enforces and the compiler
/// does not. `tests/env_lock_coverage.rs` cannot see it either: the call goes
/// through this guard, which is exactly what that gate scans for.
#[must_use = "binding this to `_` drops the guard immediately, releasing the \
              lock and restoring the environment before the test body runs"]
pub struct EnvVars {
    /// Each name this guard has touched, with the value it held beforehand.
    /// First touch wins: a test that sets the same name twice still restores
    /// what was there before *it* ran, not what its own first write left.
    saved: Vec<(String, Option<std::ffi::OsString>)>,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl EnvVars {
    /// Sets one more variable under the lock this guard already holds, for a
    /// value that exists only later in the test — a mock server's URL, say.
    pub fn set(&mut self, name: &str, value: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.remember(name);
        std::env::set_var(name, value.as_ref());
        self
    }

    /// Removes a variable for the rest of the test, for one asserting what
    /// happens when it is *absent*. A removal writes `environ` like any other
    /// write, so it belongs under the lock too — and the name stays on the
    /// cleanup list, which makes a second removal at drop a harmless no-op.
    pub fn unset(&mut self, name: &str) -> &mut Self {
        self.remember(name);
        std::env::remove_var(name);
        self
    }

    fn remember(&mut self, name: &str) {
        if self.saved.iter().any(|(seen, _)| seen == name) {
            return;
        }
        self.saved.push((name.to_string(), std::env::var_os(name)));
    }
}

impl Drop for EnvVars {
    fn drop(&mut self) {
        for (name, previous) in &self.saved {
            match previous {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// A per-process path that is never created. The built-in `grok` provider is
/// an `xai_oauth` account pool, so anything that resolves pools
/// (`/admin/api/pool`, `/usage`, an xAI route) scans its store; every guard
/// points that scan here so no test reads the operator's real
/// `~/.shunt/accounts/xai`. A test that needs a populated store overrides it
/// with [`EnvVars::set`].
fn isolated_xai_store() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "shunt-test-xai-store-{}-absent",
        std::process::id()
    ))
}

/// The legacy single-account twin of [`isolated_xai_store`], also never
/// created. An empty store falls back to `~/.shunt/xai-auth.json`, which the
/// `grok` path would read and refresh, so every guard points that fallback
/// here too; a test that needs a legacy login overrides it with
/// [`EnvVars::set`].
fn isolated_xai_legacy_file() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "shunt-test-xai-auth-{}-absent.json",
        std::process::id()
    ))
}

/// Points both xAI credential sources at [`isolated_xai_store`] and
/// [`isolated_xai_legacy_file`].
fn isolate_xai_credentials(guard: &mut EnvVars) {
    guard.set("SHUNT_XAI_ACCOUNTS_DIR", isolated_xai_store());
    guard.set("SHUNT_XAI_AUTH_FILE", isolated_xai_legacy_file());
}

/// Takes [`ENV_LOCK`] and sets `vars` for the rest of the test body.
pub async fn set_env(vars: &[(&str, &str)]) -> EnvVars {
    let mut guard = EnvVars {
        saved: Vec::with_capacity(vars.len()),
        _lock: ENV_LOCK.lock().await,
    };
    isolate_xai_credentials(&mut guard);
    for (name, value) in vars {
        guard.set(name, value);
    }
    guard
}

/// Takes [`ENV_LOCK`] without setting anything yet, for a test whose values are
/// all computed later. Add them with [`EnvVars::set`].
pub async fn env_lock() -> EnvVars {
    set_env(&[]).await
}

/// [`set_env`] for a `#[test]` with no runtime to await on.
///
/// Panics when called from an async context — that is `blocking_lock`'s own
/// contract, and a `#[tokio::test]` reaching this function is a mistake the
/// panic names immediately.
pub fn set_env_blocking(vars: &[(&str, &str)]) -> EnvVars {
    let mut guard = EnvVars {
        saved: Vec::with_capacity(vars.len()),
        _lock: ENV_LOCK.blocking_lock(),
    };
    isolate_xai_credentials(&mut guard);
    for (name, value) in vars {
        guard.set(name, value);
    }
    guard
}

/// Matches on the forwarded body's `model` field alone.
///
/// The classifier and pool paths also rewrite `system` — and the pool path the
/// account uuid — so pinning the whole body would couple a test to mutations it
/// is not about.
pub struct BodyModelIs(pub &'static str);

impl wiremock::Match for BodyModelIs {
    fn matches(&self, request: &wiremock::Request) -> bool {
        let Ok(body) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
            return false;
        };
        body.get("model").and_then(serde_json::Value::as_str) == Some(self.0)
    }
}

/// An Anthropic error envelope, as the API answers a refused request.
pub fn error_envelope(error_type: &str, message: &str) -> String {
    serde_json::json!({"type": "error", "error": {"type": error_type, "message": message}})
        .to_string()
}

/// The org spend-limit message, which states when access returns.
pub const SPEND_LIMIT_MESSAGE: &str = "You have reached your specified API usage limits. You will regain access on 2026-11-01 at 00:00 UTC.";
/// The exhausted-credit message Anthropic documents.
pub const CREDIT_BALANCE_MESSAGE: &str = "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.";

/// `bytes` gzip-encoded, as an upstream sends a `content-encoding: gzip` body.
pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// A session id whose sticky account is `identities[index]`.
///
/// Production ranks a session's accounts by `shunt::accounts::session_score`
/// of each account's identity, highest first. The identity is the one shunt
/// resolves: the `uuid`; for a ChatGPT account without one, the
/// `chatgpt_account_id` its token or credential file carries; else the name.
pub fn session_id_for_account(index: usize, identities: &[&str]) -> String {
    let identities = identities
        .iter()
        .map(std::slice::from_ref)
        .collect::<Vec<_>>();
    session_id_for_any_identity(index, &identities)
}

/// [`session_id_for_account`] for a pool whose identities the test does not
/// fully fix: each account lists every identity it may resolve to, and the
/// session ranks `identities[index]` first under all of them. A `token_env`
/// account whose variable the test leaves unset is one: it falls back to its
/// name unless an earlier test in the same process already cached the
/// identity of the token under that variable.
pub fn session_id_for_any_identity(index: usize, identities: &[&[&str]]) -> String {
    use shunt::accounts::session_score as score;

    (0..1000)
        .map(|candidate| format!("session-{candidate}"))
        .find(|session_id| {
            let target = identities[index]
                .iter()
                .map(|identity| score(session_id, identity))
                .min()
                .expect("the target account has an identity");
            identities
                .iter()
                .enumerate()
                .filter(|&(slot, _)| slot != index)
                .flat_map(|(_, alternatives)| alternatives.iter())
                .all(|identity| score(session_id, identity) < target)
        })
        .expect("a session id should map to the requested account")
}

/// A session id whose first-choice account is the one at `index` of the
/// pooled provider in `state`'s config: where selection places it while every
/// account is healthy.
///
/// Unlike [`session_id_for_account`], it asks selection itself, so it honours
/// the configured `assignment` strategy (ADR-0008) and resolves identities
/// the way the gateway does. The accounts are resolved exactly as the
/// gateway resolves them, and a fresh pool stands in for "every account
/// healthy and no binding yet". Panics unless exactly one provider configures
/// accounts.
pub async fn session_id_placed_on(state: &shunt::server::AppState, index: usize) -> String {
    let (name, mut accounts) = resolved_pool_accounts(state).await;
    let name = name.as_str();
    // The session's own first choice, whether or not that account can serve:
    // a test may target a disabled account to show it is skipped.
    for account in &mut accounts {
        account.disabled = false;
    }
    assert!(index < accounts.len(), "account index {index} out of range");
    let pool = shunt::accounts::AccountPool::new();
    (0..10_000)
        .map(|candidate| format!("session-{candidate}"))
        .find(|session_id| {
            pool.select_order(
                name,
                &accounts,
                Some(session_id),
                None,
                state.config.server.pool.as_ref(),
            )
            .first()
                == Some(&index)
        })
        .expect("a session id should map to the requested account")
}

/// The one pooled provider in `state`'s config and its accounts, resolved as
/// the gateway resolves them: the keys pool health and bindings are held
/// under. Panics unless exactly one provider configures accounts.
pub async fn resolved_pool_accounts(
    state: &shunt::server::AppState,
) -> (String, Vec<shunt::config::AccountConfig>) {
    let mut pooled = state
        .config
        .providers
        .iter()
        .filter(|(_, provider)| !provider.accounts.is_empty());
    let (name, provider) = pooled.next().expect("a provider with accounts");
    assert!(pooled.next().is_none(), "exactly one pooled provider");
    let accounts = provider
        .resolve_pool_accounts()
        .await
        .expect("pool accounts resolve");
    (name.clone(), accounts)
}

/// The binding ticket a request for `session_id` on `model` would carry now,
/// over `accounts` of `provider`. Selection only reads the binding table, so
/// asking changes nothing.
pub fn binding_ticket(
    state: &shunt::server::AppState,
    provider: &str,
    accounts: &[shunt::config::AccountConfig],
    session_id: &str,
    model: &str,
) -> shunt::accounts::BindingTicket {
    state
        .accounts
        .select_order_with_ticket(
            provider,
            accounts,
            Some(session_id),
            Some(model),
            state.config.server.pool.as_ref(),
        )
        .1
        .expect("a session request carries a binding ticket")
}

/// Index in `accounts` of the account `session_id` is bound to, if any.
pub fn bound_account(
    state: &shunt::server::AppState,
    provider: &str,
    accounts: &[shunt::config::AccountConfig],
    session_id: &str,
    model: &str,
) -> Option<usize> {
    let ticket = binding_ticket(state, provider, accounts, session_id, model);
    accounts
        .iter()
        .position(|account| ticket.is_bound_to(account))
}
