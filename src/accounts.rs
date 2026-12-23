use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{header::HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;

use crate::config::{AccountConfig, PoolConfig};

mod assignment;
#[cfg(test)]
mod binding_selection_tests;
mod request_stats;
mod session_binding;
mod upstream_skip;

pub use assignment::{BindingCommit, BindingTicket, SwitchReason};
pub use request_stats::AttemptOutcome;
pub(crate) use request_stats::CountAttempt;
use request_stats::RequestStats;
#[cfg(test)]
pub(crate) use session_binding::persisted_last_used as persisted_last_used_for_tests;
#[cfg(feature = "bench")]
pub(crate) use session_binding::MAX_BINDINGS;
use session_binding::{hash_session_key, CommitOutcome, SessionBindings};
pub(crate) use session_binding::{thinking_bound, BindingRow};
#[cfg(test)]
pub(crate) use upstream_skip::no_skips_for_tests;
pub(crate) use upstream_skip::UpstreamSkips;

/// Credential-store namespace. Stable account ids only coalesce inside their
/// own store family, so a Claude UUID can never collide with a ChatGPT account id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreFamily {
    Claude,
    Chatgpt,
    Kimi,
    Antigravity,
    Xai,
    ChatgptPlan,
}

/// Stable physical-account identity used by every runtime state map.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum AccountStateIdentity {
    Verified { id: String },
    StoreEntry { name: String },
    UpstreamInline { upstream: String, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct AccountKey {
    pub(crate) store_family: StoreFamily,
    pub(crate) identity: AccountStateIdentity,
}

/// One store account as the admin paths know it: a store family plus the name
/// and uuid its credential file carries. This is *not* an [`AccountKey`] — it
/// is the pair the admin routes actually have (`POST
/// /admin/api/accounts/claude/{name}/refresh` knows a name and, when the file
/// carries one, a `shuntAccountUuid`), and deliberately stays outside the key
/// space so nothing here has to invent an [`AccountKey`] the selection path
/// never produced.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StoreAccountRef {
    store_family: StoreFamily,
    name: String,
    uuid: Option<String>,
}

impl StoreAccountRef {
    /// Build a ref with the store's blank-uuid normalization applied: a
    /// whitespace-only uuid means the same as a missing one, matching
    /// `read_account_uuid`, [`account_identity`] and the `snapshot` reader.
    ///
    /// Normalized here rather than at each call site so a later caller cannot
    /// skip it. Today every caller sources its uuid from the store, which
    /// already filters, but a ref carrying `Some("")` would cross-match a
    /// *different* blank-uuid account through the uuid arm of
    /// [`store_relogin_ref_matches`] — the set is the only place such a ref
    /// would persist to be compared against later.
    fn new(store_family: StoreFamily, name: &str, uuid: Option<&str>) -> Self {
        Self {
            store_family,
            name: name.to_string(),
            uuid: uuid
                .filter(|uuid| !uuid.trim().is_empty())
                .map(str::to_string),
        }
    }

    /// Whether one pool entry is backed by this store account. The three
    /// [`AccountStateIdentity`] variants are keyed differently and a store
    /// account can land in any of them, so a `Verified` entry is matched on the
    /// uuid while the two name-keyed variants are matched on the name — all
    /// [`AccountKey`] carries there.
    ///
    /// This is the single copy of the predicate every path that matches a *pool
    /// entry* uses ([`AccountPool::set_needs_relogin_for_store_account`],
    /// [`AccountPool::store_account_needs_relogin`], and
    /// [`AccountPool::clear_grant_relogin_for_store_account`]), so a set and its
    /// mirroring clear can never drift.
    ///
    /// Not used where an [`AccountConfig`] is in hand — the snapshot's
    /// side-table lookup and [`purge_store_relogin`] go through
    /// [`store_relogin_ref_matches`] instead. An [`AccountKey`] keeps no name on
    /// its `Verified` variant, so matching through the key alone is uuid-only
    /// there; the account carries both, and using it keeps those two paths as
    /// wide as the set that recorded the verdict.
    fn matches(&self, key: &AccountKey) -> bool {
        self.store_family == key.store_family
            && match &key.identity {
                AccountStateIdentity::Verified { id } => self.uuid.as_deref() == Some(id.as_str()),
                AccountStateIdentity::StoreEntry { name }
                | AccountStateIdentity::UpstreamInline { name, .. } => name == &self.name,
            }
    }
}

type RefreshLock = Arc<AsyncMutex<()>>;

/// Legacy hard threshold, used verbatim when `[server.pool]` is not
/// configured so selection behaves exactly as it did before issue #135.
const SWITCH_THRESHOLD: f64 = 0.98;

/// Window lengths are hardcoded because the quota headers carry only the
/// reset instant, never the window size (issue #135).
const WINDOW_5H_SECS: u64 = 5 * 60 * 60;
const WINDOW_7D_SECS: u64 = 7 * 24 * 60 * 60;

/// Default opportunistic-reprobe interval when `[server.pool]` is configured
/// but `reprobe_seconds` is unset. See [`reprobe_interval`].
const REPROBE_DEFAULT_SECS: u64 = 900;
/// Minimum positive opportunistic-reprobe interval.
pub(crate) const REPROBE_FLOOR_SECS: u64 = 60;

/// The effective opportunistic-reprobe interval, or `None` when re-probing is
/// disabled. Disabled when `[server.pool]` itself is absent (preserves the
/// documented pre-#135 behavior: no pool config, no probing), or when
/// `reprobe_seconds` is explicitly `0`. Unset with a pool present defaults to
/// [`REPROBE_DEFAULT_SECS`]. The outbound Responses pool separately suppresses
/// re-probing when WebSocket transport is enabled for the provider.
fn reprobe_interval(pool: Option<&PoolConfig>) -> Option<Duration> {
    match pool?.reprobe_seconds {
        Some(0) => None,
        // Positive values below 60 are clamped up to a 60-second floor, same
        // as `usage_refresh_seconds`. This is the single read site for
        // `reprobe_seconds` (`select_order_deferred_with_cap` calls this on HTTP pool
        // requests); the operator-facing warning is emitted once after a
        // successful config load.
        Some(seconds) => Some(Duration::from_secs(seconds.max(REPROBE_FLOOR_SECS))),
        None => Some(Duration::from_secs(REPROBE_DEFAULT_SECS)),
    }
}

/// One quota window for per-window threshold resolution. `Weekly` is the
/// shared `7d` bucket; `Fable` is the fable-only `7d_oi` bucket.
#[derive(Debug, Clone, Copy)]
enum QuotaWindow {
    FiveHour,
    Weekly,
    Fable,
}

/// Dashboard bucket for one Codex rate-limit window. Codex identifies these by
/// duration, not by the primary/secondary header position.
///
/// `pub(crate)`: also the bucket type `crate::auth::codex::usage`'s wham/usage
/// parser resolves via [`codex_window_bucket`], so the JSON poller's window
/// identification cannot drift from the header parser's.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CodexWindow {
    FiveHour,
    Weekly,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization_5h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_5h: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization_7d: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_7d: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization_7d_oi: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_7d_oi: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_5h: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_7d: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_7d_oi: Option<String>,
    /// Unix time this window's utilization was last recorded. Bounds a
    /// reset-less utilization lifetime when no reset instant is available.
    /// Never feeds `window_headroom` or `assess_quota`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_5h: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_7d: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_7d_oi: Option<u64>,
    /// Unix time this window's per-window status was last recorded. Status
    /// freshness is independent from utilization freshness because usage
    /// polling does not report upstream rejection status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_status_5h: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_status_7d: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_status_7d_oi: Option<u64>,
    /// Reset boundary captured when the matching per-window status was
    /// observed. Later usage or reset-only updates must not extend that
    /// status's lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_status_5h: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_status_7d: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_status_7d_oi: Option<u64>,
    /// Reset boundary captured from `anthropic-ratelimit-unified-reset` when
    /// the aggregate `status` was observed. The aggregate status expires at
    /// this boundary or at its observation-time cap, whichever comes first.
    /// A source without an aggregate reset (Codex) leaves it unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_status: Option<u64>,
    /// Unix time the aggregate `status` was last recorded. Stamped
    /// independently of the per-window `observed_at_*` fields: aggregate
    /// `status` is the only signal `assess_quota`'s `has_window_status`
    /// fallback reads when no per-window status is present, so it needs its
    /// own unconditional lifetime cap in `expire_stale_quota` — otherwise a
    /// window signal kept fresh by something else (e.g. a usage poller that
    /// never touches `status`) could keep a stale aggregate rejection from
    /// ever expiring on its own. A value recorded at runtime is a real
    /// aggregate-status observation time. A value persisted in v3 may instead
    /// be the synthetic deadline encoding produced by an earlier v2 migration;
    /// normal v3 import must preserve it rather than reinterpret reset
    /// metadata. Normal import still normalizes orphan metadata, expires
    /// elapsed signals, clamps future timestamps to boot time, and supplies
    /// boot time when a surviving aggregate is unstamped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_status: Option<u64>,
}

impl QuotaState {
    /// Whether any persisted quota field carries a recorded signal. Utilization,
    /// reset metadata, and aggregate or per-window status all affect selection or
    /// diagnostics, so only an entirely default quota is omitted from persistence.
    /// The `observed_at_*` fields are deliberately not checked here: normally
    /// each is cleared alongside the window or aggregate signal it stamps (see
    /// `expire_stale_quota`). Import can briefly leave a clamped future stamp
    /// as the sole live field on a signal-free quota; that account is
    /// intentionally omitted from persistence.
    pub(crate) fn has_signal(&self) -> bool {
        self.utilization_5h.is_some()
            || self.reset_5h.is_some()
            || self.utilization_7d.is_some()
            || self.reset_7d.is_some()
            || self.utilization_7d_oi.is_some()
            || self.reset_7d_oi.is_some()
            || self.status.is_some()
            || self.status_5h.is_some()
            || self.status_7d.is_some()
            || self.status_7d_oi.is_some()
    }
}

/// One rate-limit window's authoritative usage as reported by the Anthropic
/// OAuth usage API (`GET /api/oauth/usage`). Unlike the per-response
/// `anthropic-ratelimit-unified-*` headers — which only reflect traffic that
/// flowed through shunt — the usage API reports ground-truth utilization that
/// includes out-of-band consumption of the same account (the user's own Claude
/// Code, other tools). See [`AccountPool::note_usage`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageWindow {
    /// Fraction in `0.0..=1.0` (the API's 0–100 percent divided by 100).
    pub utilization: f64,
    /// Reset time in Unix epoch seconds, when the API reports one.
    pub resets_at: Option<u64>,
}

/// Authoritative account usage across the three tracked windows, parsed from the
/// Anthropic OAuth usage API and applied to a pool account via
/// [`AccountPool::note_usage`]. A `None` window means the API did not report that
/// bucket (e.g. no Fable-scoped weekly limit), leaving any prior value in place.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageSnapshot {
    /// The rolling 5-hour session window (all models).
    pub five_hour: Option<UsageWindow>,
    /// The shared weekly window (non-Fable models).
    pub seven_day: Option<UsageWindow>,
    /// The Fable-scoped weekly window (`7d_oi`).
    pub seven_day_oi: Option<UsageWindow>,
}

/// One grouped model-family quota window from Google's Code Assist `retrieveUserQuotaSummary`
/// RPC, as surfaced for an Antigravity pool account. The pool-side twin of
/// `auth::observation::QuotaBucket` — kept separate since `accounts.rs` (pool)
/// and `auth::observation` (local discovery) are intentionally independent
/// modules with no existing coupling. The wire/JSON shape mirrors it so the
/// frontend's existing bar-rendering code needs only a data-source change.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct QuotaBucketSnapshot {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
}

impl UsageSnapshot {
    /// True when the fetch succeeded but reported no window at all. A usage
    /// poller must not call [`AccountPool::note_usage`] on an empty snapshot:
    /// doing so would mark the account observed and dedup it (see the poller
    /// call sites in `usage_poll.rs`) on the strength of a response that
    /// carried no actual signal — e.g. a brand-new account with no
    /// consumption yet, which both the Codex and Claude usage parsers
    /// legitimately report as `Ok` with every window `None`.
    pub(crate) fn is_empty(&self) -> bool {
        self.five_hour.is_none() && self.seven_day.is_none() && self.seven_day_oi.is_none()
    }
}

/// How long an identity must sit with no in-flight requests before storm
/// control drops its admission allowance back to the initial value. An account
/// that was idle this long (typically because the pool's traffic was sticky on
/// another account) re-enters slow start when a failover burst arrives, which
/// is exactly the stampede the gate exists to absorb (issue #195).
const RAMP_IDLE_RESET: Duration = Duration::from_secs(60);

/// Why an account carries the needs-re-login mark. The distinction matters for
/// exactly one decision: whether a *successful refresh grant* is enough to clear
/// the mark. It is never surfaced to clients — [`AccountSnapshot::needs_relogin`]
/// stays a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloginCause {
    /// The refresh grant itself failed terminally — `invalid_grant`, no stored
    /// refresh token, or a rotated pair lost before it could be persisted. A
    /// later grant that succeeds disproves this, so the admin refresh probe may
    /// clear it.
    RefreshGrant,
    /// The provider rejected a bearer the account actually presented to the API:
    /// a 401 on a credential that cannot be refreshed, or on the retry after a
    /// refresh that itself succeeded. A working grant says nothing about this —
    /// the grant was never the broken part — so only a served response clears it.
    ServedRequest,
}

impl ReloginCause {
    /// Fold a new verdict into whatever the entry already carried, keeping the
    /// stronger evidence. `ServedRequest` outranks `RefreshGrant`: a bearer the
    /// provider rejected in a real request says something a failing grant does
    /// not, and only a served response can disprove it.
    ///
    /// Without this, a terminal admin probe on an account the proxy had already
    /// condemned would rewrite `ServedRequest` as `RefreshGrant` — and the next
    /// grant that happened to succeed would then clear the mark, even though
    /// nothing had shown the account could serve inference again.
    fn strongest(existing: Option<Self>, incoming: Self) -> Self {
        match existing {
            Some(Self::ServedRequest) => Self::ServedRequest,
            _ => incoming,
        }
    }
}

#[derive(Debug, Default)]
struct AccountHealth {
    /// Stamped by [`AccountPool::health_entry`] when the entry is created, so
    /// an in-flight attempt can tell the entry it dispatched against from an
    /// entry re-created for the same identity after a forget.
    generation: u64,
    cooldown_until: Option<Instant>,
    cooldown_until_fable: Option<Instant>,
    quota: QuotaState,
    /// Latest grouped model-family quota windows from the Antigravity `retrieveUserQuotaSummary`
    /// poll. Memory-only, like `cooldown_until`: re-fetched every poll tick
    /// with no rotation logic depending on it, so it never enters `QuotaState`
    /// (which `state_persist.rs` round-trips through the on-disk format).
    quota_buckets: Vec<QuotaBucketSnapshot>,
    /// Latest configured selection state. Quota gauges exclude disabled accounts.
    enabled: bool,
    /// Whether the pool has processed at least one upstream response for this
    /// account (a quota update, a cooldown, or a healthy-mark). `select_order`
    /// inserts a default entry on selection, so entry existence alone does not
    /// mean an account has been observed — the admin dashboard's `has_state`
    /// keys off this flag instead of mere entry presence.
    observed: bool,
    /// Requests currently admitted to this identity by [`AccountPool::try_admit`].
    /// Only maintained when storm control is configured; stays `0` otherwise.
    in_flight: u32,
    /// Storm-control slow-start allowance: the number of concurrent admissions
    /// this identity currently accepts. `0` means "restart the ramp" — the next
    /// [`AccountPool::try_admit`] re-seeds it from the configured initial value
    /// (a fresh entry starts there, and [`AccountPool::cooldown`] resets to it).
    ramp_allowance: u32,
    /// Instant of the last admission or release, for the idle-reset rule.
    ramp_last_activity: Option<Instant>,
    /// Instant this identity was last dispatched for an opportunistic re-probe
    /// (see [`AccountPool::select_order_deferred_with_cap`]). Memory-only, like
    /// `cooldown_until`: a restart just means the next stale-check treats the
    /// account as never probed, which is the safe default.
    last_probe_at: Option<Instant>,
    /// Opaque token for a stale-account promotion whose HTTP dispatch has not
    /// started yet. This is separate from `last_probe_at`: selection may hold
    /// this token while admission or credential resolution waits, but only an
    /// actual HTTP send consumes it and stamps the completed-probe interval.
    reprobe_reservation: Option<u64>,
    /// The account's credential is dead and only a re-login can revive it. Set
    /// on a terminal refresh failure, on a 401 against a credential that cannot
    /// be refreshed at all (`token_env`, a long-lived setup token), and on a
    /// 401 against the retry after a refresh that itself succeeded. The
    /// [`ReloginCause`] records which, so the admin probe knows whether its own
    /// successful grant is evidence of recovery.
    ///
    /// Deliberately **independent of `cooldown_until`**: a cooldown expires on
    /// its own after five minutes and the account is retried, which is exactly
    /// why a dead account otherwise cycles in and out of cooldown forever with
    /// nothing durable for an operator to see. This flag is the durable signal,
    /// and it is set only on a *terminal* failure — never on a transient one,
    /// which would report a healthy account as dead after a provider blip.
    ///
    /// Memory-only, like `cooldown_until`: the on-disk `[server.pool]
    /// state_path` persists quota alone, so a restart clears this and the
    /// account's next terminal failure re-establishes it.
    needs_relogin: Option<ReloginCause>,
    /// Provider-scoped operator pauses. Quota/cooldown state is shared by physical
    /// account identity, but an operator pause belongs to the configured provider
    /// lane that was paused. Memory-only and cleared on restart.
    paused_providers: HashSet<String>,
    /// Per-model cooldowns, keyed by the ASCII-lowercased upstream model: the
    /// account is healthy, but the upstream refused this one model for it
    /// (see [`is_codex_model_unsupported`]). Selection folds the entry for
    /// the requested model into [`governing_cooldown`], so other models on
    /// the account are unaffected. Expired entries are pruned on insert
    /// ([`AccountPool::cooldown_model`]) and on every selection of the account
    /// because the key can be client-supplied on the inbound passthrough; for
    /// the same reason live entries are capped at [`MAX_MODEL_COOLDOWNS`], and
    /// a key longer than [`MAX_MODEL_COOLDOWN_KEY_BYTES`] is never stored.
    /// Memory-only, like
    /// `cooldown_until`.
    model_cooldowns: HashMap<String, Instant>,
    /// Upstream attempts against this identity, recorded by
    /// [`AccountPool::note_attempt`]. Memory-only, like `cooldown_until`.
    requests: RequestStats,
    /// When selection first saw this account soft-near (past a soft threshold
    /// or projected to exhaust, but neither rejected nor hard-over) for a
    /// non-Fable request, cleared by any other assessment. A bound session
    /// leaves only after [`assignment::SOFT_NEAR_DEBOUNCE`] of it (FR-5).
    /// Memory-only, like `cooldown_until`.
    soft_near_since: Option<Instant>,
    /// The same for Fable requests, whose assessment reads `7d_oi`.
    soft_near_since_fable: Option<Instant>,
    /// [`IdentityHashes`] of this entry's key, cached by the first session
    /// selection so rendezvous scores cost no string hashing after.
    identity_hashes: Option<IdentityHashes>,
}

/// Token-free, serializable view of one account's pool health for the admin
/// dashboard (`GET /admin/api/pool`). Derived from [`AccountHealth`]; see
/// [`AccountPool::snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct AccountSnapshot {
    pub name: String,
    /// Whether the pool has recorded at least one upstream response for this
    /// account. When `false`, the quota/cooldown fields are all absent.
    pub has_state: bool,
    /// Derived: not disabled or paused for this provider, not cooling down, not
    /// near quota, and not excluded by a `max_utilization` cap that governs the
    /// snapshot's model scope (the shared cap always; the Fable cap only for a
    /// Fable `model`).
    pub available: bool,
    pub near_quota: bool,
    /// A shared window (5h or 7d) is used up: the provider rejected it (or, with
    /// no per-window status recorded, the aggregate status says `rejected`), or
    /// its observed utilization reached 100%. Unlike `near_quota`, which is also
    /// set at the switch threshold, this is only set once the window itself is
    /// spent. Selection still keeps such an account as a last resort. See
    /// [`shared_window_exhausted`].
    pub exhausted: bool,
    /// A shared-window (5h or 7d) `max_utilization` cap excludes the account
    /// from selection for every model.
    pub capped: bool,
    /// The Fable-only (`7d_oi`) cap excludes the account from Fable requests.
    /// Evaluated as for a Fable request whatever the snapshot's `model`, so the
    /// admin view (`model = None`) still sees it; only `available` is
    /// model-scoped.
    pub capped_fable: bool,
    /// When the shared (5h/7d) cap exclusion clears, as selection computes it
    /// ([`cap_exclusion`]'s `eligible_at` for a non-Fable request): every capping
    /// window's reset or observation expiry, whichever comes first. `None` when
    /// no shared cap applies or a capping window has neither. Not serialized.
    #[serde(skip)]
    pub(crate) cap_clears_at: Option<u64>,
    /// The same for a Fable request, whose exclusion also counts the `7d_oi` cap.
    #[serde(skip)]
    pub(crate) cap_clears_at_fable: Option<u64>,
    /// Seconds until the account-wide cooldown expires, when active.
    pub cooldown_secs_remaining: Option<u64>,
    /// Seconds until the Fable-only cooldown expires, when active.
    pub cooldown_fable_secs_remaining: Option<u64>,
    /// Configured selection priority (lower is preferred; default 100).
    pub priority: u32,
    /// Configured exclusion from pool selection.
    pub disabled: bool,
    /// Whether the operator has manually paused this account for the provider
    /// whose snapshot is being read. Runtime-only: survives config reloads but
    /// not process restarts.
    pub paused: bool,
    /// Burn-rate headroom in seconds across the governing quota windows, when
    /// `[server.pool]` is configured and the projection is finite: positive
    /// means the account survives to its tightest reset at the current pace.
    pub headroom_secs: Option<i64>,
    pub utilization_5h: Option<f64>,
    pub reset_5h: Option<u64>,
    pub utilization_7d: Option<f64>,
    pub reset_7d: Option<u64>,
    pub utilization_7d_oi: Option<f64>,
    pub reset_7d_oi: Option<u64>,
    /// Resolved `max_utilization` hard cap for the 5h window (a fraction,
    /// 0.0–1.0): account window -> account -> pool window -> pool. `None` when
    /// no cap governs it. Config, not observation, so it is reported even for
    /// an account the pool has not seen yet.
    pub max_utilization_5h: Option<f64>,
    /// Resolved hard cap for the 7d window; see `max_utilization_5h`.
    pub max_utilization_7d: Option<f64>,
    /// Resolved hard cap for the Fable-only (`7d_oi`) window; see
    /// `max_utilization_5h`.
    pub max_utilization_fable: Option<f64>,
    pub status: Option<String>,
    /// Grouped model-family quota windows from the Antigravity `retrieveUserQuotaSummary` poll,
    /// when present. Omitted when empty. Unlike the 5h/7d utilization fields
    /// above, these carry no account-wide window — each bucket names its own
    /// model with its own remaining fraction and reset time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_buckets: Vec<QuotaBucketSnapshot>,
    /// The credential is dead and needs an operator re-login (see
    /// [`AccountHealth::needs_relogin`]). Reported alongside — not folded
    /// into — `available` and the cooldown fields, so the dashboard can tell
    /// "cooling down, will retry" apart from "cooling down forever".
    pub needs_relogin: bool,
    /// Upstream attempts against this account since the process started:
    /// `requests_succeeded + requests_failed + requests_cancelled`. The five
    /// request fields are reported whether or not `has_state` is set: an
    /// attempt that timed out before any response headers leaves no other
    /// trace on the account.
    pub requests_attempted: u64,
    /// Attempts answered with a `2xx` status.
    pub requests_succeeded: u64,
    /// Attempts answered with any other status, or that ended before any
    /// response headers.
    pub requests_failed: u64,
    /// Attempts dropped before they resolved: the client went away or a
    /// deadline above the adapter cut the send.
    pub requests_cancelled: u64,
    /// Mean time from dispatch to response headers in milliseconds, over the
    /// attempts that received headers; `None` until one has.
    pub mean_latency_ms: Option<f64>,
}

impl AccountSnapshot {
    /// Whether any hard cap (shared or Fable-only) excludes the account.
    pub(crate) fn any_cap(&self) -> bool {
        self.capped || self.capped_fable
    }

    /// A clean slot for an account the pool has not observed yet. `needs_relogin`
    /// is passed in rather than defaulted to `false`: the admin refresh probe
    /// records a terminal verdict by store name in the pool's side table, and
    /// such an account has no health entry to carry it (see
    /// [`AccountPool::store_relogin`]). `requests` is passed in because an
    /// attempt can land before any response is observed.
    fn unseen(
        account: &AccountConfig,
        needs_relogin: bool,
        paused: bool,
        requests: RequestStats,
        pool: Option<&PoolConfig>,
    ) -> Self {
        let (max_utilization_5h, max_utilization_7d, max_utilization_fable) =
            resolved_caps(account, pool);
        Self {
            name: account.name.clone(),
            has_state: false,
            available: !account.disabled && !paused,
            near_quota: false,
            exhausted: false,
            capped: false,
            capped_fable: false,
            cap_clears_at: None,
            cap_clears_at_fable: None,
            cooldown_secs_remaining: None,
            cooldown_fable_secs_remaining: None,
            priority: account.priority,
            disabled: account.disabled,
            paused,
            headroom_secs: None,
            utilization_5h: None,
            reset_5h: None,
            utilization_7d: None,
            reset_7d: None,
            utilization_7d_oi: None,
            reset_7d_oi: None,
            max_utilization_5h,
            max_utilization_7d,
            max_utilization_fable,
            status: None,
            quota_buckets: Vec::new(),
            needs_relogin,
            requests_attempted: requests.attempted(),
            requests_succeeded: requests.succeeded(),
            requests_failed: requests.failed(),
            requests_cancelled: requests.cancelled(),
            mean_latency_ms: requests.mean_latency_ms(),
        }
    }
}

#[derive(Debug)]
struct HardThreshold(AtomicU64);

impl Default for HardThreshold {
    fn default() -> Self {
        Self(AtomicU64::new(SWITCH_THRESHOLD.to_bits()))
    }
}

/// Process-lifetime health and scheduling state for configured accounts.
#[derive(Debug, Default)]
pub struct AccountPool {
    entries: Mutex<HashMap<AccountKey, AccountHealth>>,
    rr: Mutex<HashMap<String, usize>>,
    refresh_locks: Mutex<HashMap<AccountKey, RefreshLock>>,
    memberships: Mutex<HashMap<String, HashMap<AccountKey, bool>>>,
    /// Monotonic source for opaque in-flight reprobe reservations. Tokens are
    /// allocated while the entries lock is held, so concurrent selections
    /// cannot reserve one account with an ambiguous token.
    next_reprobe_token: AtomicU64,
    /// Set whenever a quota mutation lands, cleared by [`Self::take_dirty`].
    /// Lets the opt-in on-disk persister (see [`crate::state_persist`]) flush
    /// only when quota actually changed, rather than on every timer tick.
    dirty: AtomicBool,
    /// Whether any entry might carry a needs-re-login mark. The mark fans out
    /// across every row backed by one store account, so clearing it does too —
    /// and the clear sits on [`Self::mark_healthy_scoped`], which runs on every
    /// served response. Scanning the map there cost ~2x on
    /// `account_pool_healthy_updates`, for a signal that is absent in the
    /// steady state, so the scan is gated on this flag.
    ///
    /// Conservative in exactly one direction: `false` means no entry carries a
    /// mark (every setter raises it first), while `true` may outlive the last
    /// mark and cost one extra scan. Never the reverse, so no clear is missed.
    any_needs_relogin: AtomicBool,
    /// Needs-re-login verdicts recorded by store account rather than by
    /// [`AccountKey`]. The admin refresh probe knows an account by its store
    /// name and uuid, and an account the pool has never selected has no health
    /// entry at all — so a terminal verdict on it used to update nothing and the
    /// dashboard kept reporting the row `unseen` (issue #439). This table is the
    /// durable record: entries come and go (`forget_identity`,
    /// `cleanup_reprovisioned_pool_health`), the ref does not.
    ///
    /// A `HashSet`, not a map of [`ReloginCause`]: only the admin probe writes
    /// here and its verdict is always [`ReloginCause::RefreshGrant`], so
    /// membership already carries the cause.
    ///
    /// **Lock ordering: acquire `entries` first, then this — never the reverse.**
    /// Most sites that touch it already hold the entries lock, so nesting is the
    /// only pattern needed; `forget_identity` takes this one alone, after it has
    /// released `entries`, which is still consistent with that order.
    store_relogin: Mutex<HashSet<StoreAccountRef>>,
    /// Monotonic source for [`AccountHealth::generation`], stamped when an
    /// entry is created. In-flight attempts capture the generation of the key
    /// they dispatch against and only record onto an entry whose generation
    /// still matches, so a delete-and-re-add of the same identity cannot hand
    /// the old attempt's counters to the replacement entry.
    next_entry_generation: AtomicU64,
    /// Runtime override for `[server.pool] sort_by_reset`, set via
    /// `PATCH /admin/api/pool`. `[server.pool]` is process-wide (there is one,
    /// not one per provider), so this override is too. `None` defers to the
    /// config file's own value; memory-only, cleared on restart.
    sort_by_reset_override: Mutex<Option<bool>>,
    /// Skip windows for `api_key` upstreams that refused the account
    /// (issue #817). Lives here because the pool is the process-lifetime state
    /// every `AppState` snapshot shares across reloads; memory-only.
    upstream_skips: UpstreamSkips,
    hard_threshold: HardThreshold,
    /// When the usage poller last began a pass, and its interval. `None` until
    /// the first pass, and for good when `usage_refresh_seconds` leaves the
    /// poller off. Read by `GET /admin/api/pool` for the dashboard's
    /// next-check countdown.
    usage_poll: Mutex<Option<UsagePollSchedule>>,
    /// Session -> account bindings (ADR-0008). Its own lock, never held with
    /// `entries`: selection takes it for the lookup and releases it before
    /// the entries lock, a commit takes it alone, and `forget_identity` takes
    /// it after releasing `entries`. Never held across an await.
    bindings: Mutex<SessionBindings>,
    /// Whether the binding table might hold a binding. Selection skips the
    /// bindings lock while it is `false`, so a pool that has never bound a
    /// session (sessionless traffic, ticketless callers) pays no second lock,
    /// as `any_needs_relogin` does for its scan.
    ///
    /// Conservative in one direction only: every insert raises it under the
    /// bindings lock, and only a removal that leaves the table empty clears
    /// it, also under that lock. `true` may outlive the last binding (an
    /// expiry does not clear it) and cost one lock; `false` never hides one.
    any_bindings: AtomicBool,
}

/// The usage poller's cadence as of its latest pass (`crate::usage_poll`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsagePollSchedule {
    /// The effective interval, after the 60-second floor.
    pub interval_seconds: u64,
    /// Unix seconds at which the latest pass began.
    pub last_started_at: u64,
}

impl UsagePollSchedule {
    /// Unix seconds at which the next pass is due. The poller skips missed
    /// ticks rather than bursting, so a pass that overruns its interval moves
    /// the real next pass later than this; the next pass then restamps it.
    pub fn next_at(&self) -> u64 {
        self.last_started_at.saturating_add(self.interval_seconds)
    }
}

/// Why one account is not selectable for this request.
#[derive(Clone, Copy)]
enum Exclusion {
    Selectable,
    Paused,
    /// Held out by a hard cap; carries the verdict folded into the pool's.
    Capped(CapExhaustion),
}

/// One pass of [`AccountPool::select_order_inner`].
#[derive(Debug, Default)]
struct Selection {
    order: Vec<usize>,
    pending_reprobe: Option<PendingReprobe>,
    /// Hard-cap verdict from the same pass that built the order.
    cap: Option<CapExhaustion>,
    /// Present for a request with a non-empty session id.
    ticket: Option<BindingTicket>,
}

#[derive(Debug)]
struct PendingReprobe {
    index: usize,
    token: u64,
    key: AccountKey,
    provider: String,
    account_name: String,
}

/// Deferred accounting for one stale-account promotion. Selection reserves an
/// account, while the caller commits only at the first actual HTTP send. The
/// reservation owns the pool so dropping it can safely cancel a still-matching
/// token without recreating an entry that was removed in the meantime.
#[derive(Debug)]
pub(crate) struct ReprobeReservation {
    pool: Arc<AccountPool>,
    token: u64,
    key: AccountKey,
    selected_index: usize,
    provider: String,
    account_name: String,
    finished: bool,
}

impl ReprobeReservation {
    fn new(pool: Arc<AccountPool>, pending: PendingReprobe) -> Self {
        Self {
            pool,
            token: pending.token,
            key: pending.key,
            selected_index: pending.index,
            provider: pending.provider,
            account_name: pending.account_name,
            finished: false,
        }
    }

    pub(crate) fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Commit this reservation at the first HTTP dispatch boundary. Only a
    /// matching token may clear the pending state and stamp the actual send
    /// time. A stale or already-cancelled token is consumed without recreating
    /// an account entry and emits no metric or log.
    pub(crate) fn commit(&mut self) -> bool {
        if self.finished {
            return false;
        }
        self.finished = true;
        let committed = {
            let mut entries = self
                .pool
                .entries
                .lock()
                .expect("account health lock poisoned");
            let Some(health) = entries.get_mut(&self.key) else {
                return false;
            };
            if health.reprobe_reservation != Some(self.token) {
                return false;
            }
            health.reprobe_reservation = None;
            health.last_probe_at = Some(Instant::now());
            true
        };
        if committed {
            tracing::info!(
                provider = %self.provider,
                account = %self.account_name,
                "opportunistically re-probing a stale near-quota account"
            );
            crate::metrics::record_pool_reprobe(&self.provider);
        }
        committed
    }

    /// Explicitly cancel this reservation. Cancellation only clears the token
    /// that this selection installed; it never creates a missing health entry.
    pub(crate) fn cancel(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.pool.cancel_reprobe_token(&self.key, self.token);
    }
}

impl Drop for ReprobeReservation {
    fn drop(&mut self) {
        if !self.finished {
            self.pool.cancel_reprobe_token(&self.key, self.token);
        }
    }
}

impl AccountPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// The per-upstream skip windows that account-level refusals start.
    pub(crate) fn upstream_skips(&self) -> &UpstreamSkips {
        &self.upstream_skips
    }

    /// Record that a usage-poller pass began at `started_at` (Unix seconds).
    pub fn note_usage_poll_started(&self, interval_seconds: u64, started_at: u64) {
        *self.usage_poll.lock().expect("usage poll lock poisoned") = Some(UsagePollSchedule {
            interval_seconds,
            last_started_at: started_at,
        });
    }

    /// The usage poller's cadence as of its latest pass, or `None` when no pass
    /// has run (the poller is off, or has not started yet).
    pub fn usage_poll_schedule(&self) -> Option<UsagePollSchedule> {
        *self.usage_poll.lock().expect("usage poll lock poisoned")
    }

    /// Synchronize the upstream's current configured identities before an
    /// out-of-band usage poll updates individual accounts. Membership remains
    /// upstream-scoped even though each identity's health is global.
    pub(crate) fn sync_enabled_accounts(&self, upstream: &str, accounts: &[AccountConfig]) {
        let mut membership = HashMap::new();
        for account in accounts {
            *membership
                .entry(account_key(upstream, account))
                .or_default() |= !account.disabled;
        }
        self.memberships
            .lock()
            .expect("account membership lock poisoned")
            .insert(upstream.to_string(), membership);
    }

    /// [`Self::sync_enabled_accounts`] for selection, which has already
    /// derived `keys` and collapsed them to `ident_reps`. The membership map
    /// is rebuilt only when it changed: an identity's entry is the OR of its
    /// aliases' enabled bits, which is exactly its representative's bit
    /// because a representative is enabled whenever any alias is.
    fn sync_enabled_keys(
        &self,
        upstream: &str,
        accounts: &[AccountConfig],
        keys: &[AccountKey],
        ident_reps: &[usize],
    ) {
        let mut memberships = self
            .memberships
            .lock()
            .expect("account membership lock poisoned");
        let unchanged = memberships.get(upstream).is_some_and(|current| {
            current.len() == ident_reps.len()
                && ident_reps
                    .iter()
                    .all(|&rep| current.get(&keys[rep]) == Some(&!accounts[rep].disabled))
        });
        if unchanged {
            return;
        }
        let mut membership = HashMap::with_capacity(ident_reps.len());
        for (account, key) in accounts.iter().zip(keys) {
            *membership.entry(key.clone()).or_default() |= !account.disabled;
        }
        memberships.insert(upstream.to_string(), membership);
    }

    pub(crate) fn note_pool_config(&self, pool: Option<&PoolConfig>) {
        let bits = pool
            .map_or(SWITCH_THRESHOLD, |pool| pool.hard_threshold)
            .to_bits();
        if self.hard_threshold.0.load(Ordering::Relaxed) != bits {
            self.hard_threshold.0.store(bits, Ordering::Relaxed);
        }
    }

    /// Return account indices in the order an adapter should try them.
    ///
    /// A `session_id` of `Some("")` is treated as absent: a blank header is not
    /// a conversation, so such requests round-robin rather than sharing one
    /// sticky slot (issue #566).
    ///
    /// `pool` is the optional `[server.pool]` tuning (issue #135). When
    /// absent, selection is the pre-#135 behavior: a single 0.98 hard
    /// threshold and weekly-reset ordering. When present, available accounts
    /// order by `priority` then burn-rate headroom, soft-threshold-near
    /// accounts fall back to headroom order (the all-near guard), and
    /// accounts past `hard_threshold` sort last among the available.
    /// Per-account `priority`/`disabled` apply in both modes.
    ///
    /// A `session_id` ranks the distinct accounts by rendezvous hashing
    /// (`rank_for_session`). Its bound account leads (ADR-0008); an unbound
    /// or displaced session is placed by its `assignment` strategy, which for
    /// `spread` reads that ranking. Behind the head, the ranking takes the
    /// place of headroom, so the session stays on one fallback instead of
    /// following headroom between accounts.
    pub fn select_order(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> Vec<usize> {
        self.select_order_with_ticket(provider, accounts, session_id, model, pool)
            .0
    }

    /// [`select_order`](Self::select_order) plus the session's binding
    /// ticket, present for a non-empty `session_id`.
    ///
    /// Selection only reads the binding table: the order leads with the bound
    /// account while it can serve this request, and otherwise with the
    /// account the `[server.pool] assignment` strategy places the session on
    /// (ADR-0008). Pass the ticket to
    /// [`commit_session_binding`](Self::commit_session_binding) once an
    /// account has served; without a commit nothing is recorded.
    pub fn select_order_with_ticket(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (Vec<usize>, Option<BindingTicket>) {
        let selection = self.select_order_inner(provider, accounts, session_id, model, pool, false);
        (selection.order, selection.ticket)
    }

    /// [`select_order`](Self::select_order) plus the hard-cap verdict.
    ///
    /// The verdict comes from the same pass that built the order, so it cannot
    /// disagree with it. Callers read it only when the order is empty: `None`
    /// means no selectable representative is capped, `Some(eligible_at: None)`
    /// means capped with no known eligibility time.
    pub(crate) fn select_order_with_cap(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (Vec<usize>, Option<CapExhaustion>) {
        let (order, cap, _) =
            self.select_order_with_cap_and_ticket(provider, accounts, session_id, model, pool);
        (order, cap)
    }

    /// [`select_order_with_cap`](Self::select_order_with_cap) plus the
    /// session's binding ticket (see
    /// [`select_order_with_ticket`](Self::select_order_with_ticket)).
    pub(crate) fn select_order_with_cap_and_ticket(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (Vec<usize>, Option<CapExhaustion>, Option<BindingTicket>) {
        let selection = self.select_order_inner(provider, accounts, session_id, model, pool, false);
        (selection.order, selection.cap, selection.ticket)
    }

    /// [`select_order_deferred_with_cap`](Self::select_order_deferred_with_cap)
    /// without the hard-cap verdict.
    #[cfg(test)]
    pub(crate) fn select_order_deferred(
        self: &Arc<Self>,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (Vec<usize>, Option<ReprobeReservation>) {
        let (order, reservation, _) =
            self.select_order_deferred_with_cap(provider, accounts, session_id, model, pool);
        (order, reservation)
    }

    /// Return account indices, an opaque reservation when one stale
    /// near-quota ChatGPT account was promoted, and the hard-cap verdict from
    /// the same pass that built the order.
    ///
    /// The reservation does not consume the reprobe interval until the caller
    /// commits it immediately before sending upstream. Dropping it cancels the
    /// pending token, so admission and credential-resolution failures remain
    /// immediately eligible for a later request. Callers read the verdict only
    /// when the order is empty; `None` means no selectable representative is
    /// capped.
    #[cfg(test)]
    pub(crate) fn select_order_deferred_with_cap(
        self: &Arc<Self>,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (
        Vec<usize>,
        Option<ReprobeReservation>,
        Option<CapExhaustion>,
    ) {
        let (order, reservation, cap, _) = self
            .select_order_deferred_with_cap_and_ticket(provider, accounts, session_id, model, pool);
        (order, reservation, cap)
    }

    /// [`select_order_deferred_with_cap`](Self::select_order_deferred_with_cap)
    /// plus the session's binding ticket. A re-probe promotion leads the
    /// order without moving the binding: committing a promoted account that
    /// served leaves the binding where it was.
    pub(crate) fn select_order_deferred_with_cap_and_ticket(
        self: &Arc<Self>,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (
        Vec<usize>,
        Option<ReprobeReservation>,
        Option<CapExhaustion>,
        Option<BindingTicket>,
    ) {
        let selection = self.select_order_inner(provider, accounts, session_id, model, pool, true);
        let reservation = selection
            .pending_reprobe
            .map(|pending| ReprobeReservation::new(Arc::clone(self), pending));
        (
            selection.order,
            reservation,
            selection.cap,
            selection.ticket,
        )
    }

    /// [`select_order_without_reprobe_with_cap`](Self::select_order_without_reprobe_with_cap)
    /// without the hard-cap verdict.
    #[cfg(test)]
    pub(crate) fn select_order_without_reprobe(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> Vec<usize> {
        self.select_order_without_reprobe_with_cap(provider, accounts, session_id, model, pool)
            .0
    }

    /// Return account indices without opportunistic re-probing, plus the
    /// hard-cap verdict from the same pass that built the order.
    ///
    /// The ChatGPT OAuth pool uses this entry point only on the WebSocket
    /// branch of `forward_chatgpt_oauth`, taken when `codex_websocket_enabled`
    /// holds for the provider. Its other pool paths select through
    /// [`select_order_deferred_with_cap`](Self::select_order_deferred_with_cap).
    /// An in-stream rate-limit error arrives as a normal event, so
    /// the pool does not rotate; the streaming path then calls `mark_healthy`,
    /// which clears the cooldown and, when the turn is treated as successful
    /// and the account already has a positive ramp allowance, doubles that
    /// allowance. That contamination predates re-probing, and this entry point
    /// only removes re-probing as its new trigger on that WebSocket branch
    /// while the deeper fix remains deferred. For a provider with WebSocket
    /// enabled, the provider-labelled re-probe metric therefore counts only
    /// probes from the inbound Codex endpoint (`[server.codex_endpoint]`),
    /// which still selects through the deferred entry point. Callers read
    /// the verdict only when the order is empty; `None` means no selectable
    /// representative is capped.
    #[cfg(test)]
    pub(crate) fn select_order_without_reprobe_with_cap(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (Vec<usize>, Option<CapExhaustion>) {
        let (order, cap, _) = self.select_order_without_reprobe_with_cap_and_ticket(
            provider, accounts, session_id, model, pool,
        );
        (order, cap)
    }

    /// [`select_order_without_reprobe_with_cap`](Self::select_order_without_reprobe_with_cap)
    /// plus the session's binding ticket.
    pub(crate) fn select_order_without_reprobe_with_cap_and_ticket(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> (Vec<usize>, Option<CapExhaustion>, Option<BindingTicket>) {
        let selection = self.select_order_inner(provider, accounts, session_id, model, pool, false);
        (selection.order, selection.cap, selection.ticket)
    }

    /// Record that `served` answered the request `ticket` was selected for
    /// (ADR-0008 §2, §8). Call it only at a success point.
    ///
    /// `bound_failed_over` says the bound account was attempted on this
    /// request and failed over (an upstream failure, a failed credential
    /// refresh, a transport error). The binding is placed when the session
    /// had none, touched when the bound account served, and moved only when
    /// another account served and the bound one was ineligible or failed
    /// over; any other serve (admission skip, re-probe promotion) leaves it.
    /// A commit whose ticket observed an older generation changes nothing.
    pub fn commit_session_binding(
        &self,
        ticket: &BindingTicket,
        served: &AccountConfig,
        bound_failed_over: bool,
    ) -> BindingCommit {
        let served = account_key(&ticket.provider, served);
        let reason = match &ticket.prior {
            Some(prior) if *prior != served => {
                let Some(reason) = bound_failed_over
                    .then_some(SwitchReason::Failover)
                    .or(ticket.prior_ineligible)
                else {
                    return BindingCommit::Unchanged;
                };
                Some(reason)
            }
            _ => None,
        };
        let (outcome, evicted, persist) = {
            let mut bindings = self.bindings.lock().expect("session binding lock poisoned");
            let evictions_before = bindings.evictions();
            let outcome = bindings.commit(
                &ticket.provider,
                &ticket.session,
                &served,
                ticket.generation,
                unix_now(),
            );
            // Raised under the lock, before any selection can observe the
            // new binding through it.
            if outcome == CommitOutcome::Placed {
                self.any_bindings.store(true, Ordering::Release);
            }
            (
                outcome,
                bindings.evictions() - evictions_before,
                bindings.take_persist_dirty(),
            )
        };
        // The state file is rewritten only when its view of the bindings
        // changed (FR-11); a touch within the same hour leaves it alone.
        if persist {
            self.mark_dirty();
        }
        // Emitted after the lock is released: only a placement can evict.
        if evicted > 0 {
            crate::metrics::record_session_binding_evictions(&ticket.provider, evicted);
        }
        match outcome {
            CommitOutcome::Placed => BindingCommit::Placed,
            CommitOutcome::Touched => BindingCommit::Touched,
            CommitOutcome::Stale => BindingCommit::Stale,
            // Generations are never reused, so a ticket older than a
            // re-placed binding is Stale; without a reason this is a
            // same-generation commit by a ticket that observed no ineligibility
            // of its bound account, and the served account still replaces it.
            CommitOutcome::Moved { .. } => {
                BindingCommit::Moved(reason.unwrap_or(SwitchReason::Failover))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn last_probe_at_for_test(
        &self,
        provider: &str,
        account: &AccountConfig,
    ) -> Option<Instant> {
        self.entries
            .lock()
            .expect("account health lock poisoned")
            .get(&account_key(provider, account))
            .and_then(|health| health.last_probe_at)
    }

    /// Shim for the cap verdict: runs a selection and returns the verdict its
    /// pass produced, so the rules live only in
    /// [`select_order_inner`](Self::select_order_inner). `None` means no
    /// selectable representative is capped; `Some(None)` means capped with no
    /// known eligibility time.
    #[cfg(test)]
    pub(crate) fn cap_exhaustion(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> Option<CapExhaustion> {
        self.select_order_inner(provider, accounts, None, model, pool, false)
            .cap
    }

    fn select_order_inner(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        session_id: Option<&str>,
        model: Option<&str>,
        pool: Option<&PoolConfig>,
        allow_reprobe: bool,
    ) -> Selection {
        if accounts.is_empty() {
            return Selection::default();
        }

        let provider = provider.to_string();
        // Each account's key is derived once and shared by the collapse, the
        // membership sync and the health pass below, which each used to
        // derive (and allocate) their own.
        let keys = accounts
            .iter()
            .map(|account| account_key(&provider, account))
            .collect::<Vec<_>>();
        let ident_reps = collapse_keyed_representatives(accounts, &keys);
        self.sync_enabled_keys(&provider, accounts, &keys, &ident_reps);
        self.note_pool_config(pool);
        let distinct = ident_reps.len();
        // An empty header is not a session. `Some("")` would otherwise take the
        // session branch and share one binding and one ranking of `sha256("")`
        // — one account shared by every client that sends a blank
        // `x-claude-code-session-id`, concentrating them on a single account
        // instead of spreading them the way a session-less request is spread
        // (issue #566).
        //
        // The guard lives here rather than at each header read so the property
        // cannot depend on a caller remembering it: three public wrappers feed
        // this function, and two of its call sites in `adapters/anthropic` were
        // reading the header unfiltered. The stage-router store guards inside
        // its consumer for the same reason (issue #546).
        let session_id = session_id.filter(|session_id| !session_id.is_empty());
        let unix_now = unix_now();
        // Bindings are looked up first and their lock released before the
        // entries lock below, so the two are never held together.
        let binding = session_id.map(|session_id| {
            let hash = hash_session_key(session_id);
            // An empty table answers every lookup with a miss; skip its lock.
            let view = if self.any_bindings.load(Ordering::Acquire) {
                self.bindings
                    .lock()
                    .expect("session binding lock poisoned")
                    .lookup(&provider, &hash, unix_now)
            } else {
                None
            };
            (hash, view)
        });
        // The session's rendezvous key comes from the binding's SHA-256, so a
        // request still hashes its session once.
        let session_key = binding
            .as_ref()
            .map(|(hash, _)| session_key_from_hash(hash));
        // Sessionless requests round-robin (FR-15); a session ranks the
        // identities by rendezvous hashing inside the entries lock below,
        // where each identity's hash is cached.
        let rr_slot = binding.is_none().then(|| {
            let mut counters = self.rr.lock().expect("account round-robin lock poisoned");
            let counter = counters.entry(provider.clone()).or_default();
            let start_slot = *counter % distinct;
            *counter = counter.wrapping_add(1);
            start_slot
        });

        // The ranking is computed over distinct identities so adding or
        // removing an alias cannot move an existing session. Disabled
        // aliases yield to an enabled representative; fully disabled identities
        // are then dropped from the rotation entirely. `collapse_representatives`
        // needs no lock, so it is computed before the entries lock below.
        // `rotation` also needs each account's `paused` bit (and its hard-cap
        // verdict), which only the lock guards; it is built just inside the
        // lock, right after the per-account loop that already computes
        // `account_key` and fetches `health` for every account, so both bits
        // fall out for free — a separate pre-pass locking the mutex once per account
        // (`account_pool_mixed_cycles` regressed ~13% when this first shipped
        // that way) is what this avoids.

        let now = Instant::now();
        let is_fable = is_fable_model(model);
        let model_key = model.map(str::to_ascii_lowercase);
        let reprobe = allow_reprobe.then(|| reprobe_interval(pool)).flatten();
        // Per-account rendezvous scores and the bound identity's slot,
        // filled in by the loop below, which already computes every key.
        let mut bound_slot = None;
        let (snapshots, ranked, rotation, pending_reprobe, quota_expired, cap_verdict, placement) = {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let mut snapshots = Vec::with_capacity(accounts.len());
            // Paused or hard-capped for this request: not selectable.
            let mut exclusions = vec![Exclusion::Selectable; accounts.len()];
            let mut quota_expired = false;
            for (index, (account, key)) in accounts.iter().zip(keys).enumerate() {
                // Only the identity's representative stands for it.
                if let Some((_, Some(view))) = &binding {
                    if bound_slot.is_none() && view.account == key {
                        bound_slot = ident_reps.iter().position(|&rep| rep == index);
                    }
                }
                let health =
                    self.health_entry_with_hashes(&mut entries, key, session_key.is_some());
                // Two mixes of cached hashes: no string is hashed per request.
                let score = match (session_key, health.identity_hashes) {
                    (Some(session_key), Some(hashes)) => hashes.score(session_key),
                    _ => (0, 0),
                };
                health.enabled |= !account.disabled;
                let paused = health.paused_providers.contains(&provider);
                quota_expired |= expire_stale_quota(&mut health.quota, unix_now);
                // Assessing under the lock is pure CPU work and avoids cloning
                // each account's QuotaState just to assess it after release.
                let assessment = assess_quota(&health.quota, account, is_fable, pool, unix_now);
                // Hard caps are evaluated independently of the soft-threshold
                // assessment (which swaps 7d for 7d_oi on Fable requests).
                // The rotation filter drops disabled and paused accounts
                // anyway, so only the rest need the cap verdict.
                if paused {
                    exclusions[index] = Exclusion::Paused;
                } else if !account.disabled {
                    if let Some(cap) = cap_exclusion(&health.quota, account, is_fable, pool) {
                        exclusions[index] = Exclusion::Capped(cap);
                    }
                }
                let weekly_reset = governing_weekly_reset(&health.quota, is_fable);
                // Match quota assessment's request-aware weekly window so a
                // stale Fable-only reset cannot reorder ordinary traffic.
                let min_reset = [health.quota.reset_5h, weekly_reset]
                    .into_iter()
                    .flatten()
                    .min();
                // Prune expired per-model refusals here as well as on insert:
                // the key can be client-supplied, so without a later refusal
                // an expired entry would otherwise outlive its cooldown.
                health.model_cooldowns.retain(|_, until| *until > now);
                let cooldown_until = governing_cooldown(health, is_fable, model_key.as_deref());
                // Soft-near hysteresis (FR-5): stamped on the first soft-near
                // assessment of this scope, cleared by any other.
                let soft_near_since = if is_fable {
                    &mut health.soft_near_since_fable
                } else {
                    &mut health.soft_near_since
                };
                // Aliases of one identity share this stamp but may carry
                // different thresholds, so only the representative's
                // assessment drives it; an alias would otherwise reset the
                // interval on every request.
                if ident_reps.contains(&index) {
                    if assessment.soft_near() {
                        soft_near_since.get_or_insert(now);
                    } else {
                        *soft_near_since = None;
                    }
                }
                let soft_near_since = *soft_near_since;
                snapshots.push((
                    cooldown_until,
                    assessment,
                    weekly_reset,
                    min_reset,
                    soft_near_since,
                    score,
                ));
            }
            // Only the re-probe below reads or writes health past this point;
            // everything else works on the snapshots, so a selection that
            // cannot re-probe releases the lock here.
            let mut entries = reprobe.is_some().then_some(entries);
            // `ranked` is the order this request tries identities in before
            // quota and health reorder it. A session ranks them by rendezvous
            // score, exactly as `rank_for_session` does, so its fallback
            // order is the same on every request; a sessionless request
            // starts at the provider's round-robin slot.
            let mut ranked = ident_reps.clone();
            match rr_slot {
                Some(slot) => ranked.rotate_left(slot),
                None => ranked.sort_by(|&left, &right| snapshots[right].5.cmp(&snapshots[left].5)),
            }
            // A session's rotation starts at its head (ADR-0008 §2–§3), and
            // `spread` places by the ranking: a slot's weight is its rank,
            // highest first, so ties resolve as the ranking resolves them.
            let placement = binding.as_ref().map(|(_, view)| {
                let mut rank_weight = vec![0; accounts.len()];
                for (rank, &index) in ranked.iter().enumerate() {
                    rank_weight[index] = (distinct - rank) as u64;
                }
                let weight = |slot: usize| rank_weight[ident_reps[slot]];
                let slot_health = |slot: usize| {
                    let index = ident_reps[slot];
                    let (cooldown_until, ref assessment, weekly_reset, _, soft_near_since, _) =
                        snapshots[index];
                    let account = &accounts[index];
                    assignment::SlotHealth {
                        selectable: !account.disabled
                            && matches!(exclusions[index], Exclusion::Selectable),
                        cooling: cooldown_until.is_some_and(|until| until > now),
                        near: assessment.near,
                        immediate: assessment.immediate(),
                        soft_near_for: soft_near_since
                            .map(|since| now.saturating_duration_since(since)),
                        priority: account.priority,
                        weekly_reset,
                        weight: weight(slot),
                    }
                };
                let bound = match (view, bound_slot) {
                    (None, _) => assignment::Bound::Unbound,
                    (Some(_), None) => assignment::Bound::Absent,
                    (Some(_), Some(slot)) => assignment::Bound::At(slot),
                };
                let strategy = pool.map(|pool| pool.assignment).unwrap_or_default();
                assignment::place(strategy, distinct, slot_health, weight, bound)
            });
            // The start slot leads the rotation; the rest keeps the ranking.
            if let Some(placement) = placement {
                let start = ident_reps[placement.start];
                if let Some(position) = ranked.iter().position(|&index| index == start) {
                    ranked[..=position].rotate_right(1);
                }
            }
            // One visit per identity representative builds the rotation and
            // folds the cap verdict: an alias's own caps must not contribute
            // an `eligible_at`, and a paused or disabled representative is
            // not selectable whatever its cap.
            let mut rotation = Vec::with_capacity(distinct);
            let mut any_capped = false;
            let mut earliest: Option<u64> = None;
            for &index in &ranked {
                if accounts[index].disabled {
                    continue;
                }
                match exclusions[index] {
                    Exclusion::Selectable => rotation.push(index),
                    Exclusion::Paused => {}
                    Exclusion::Capped(cap) => {
                        any_capped = true;
                        earliest = earliest.into_iter().chain(cap.eligible_at).min();
                    }
                }
            }
            let cap_verdict = any_capped.then_some(CapExhaustion {
                eligible_at: earliest,
            });
            // Opportunistic re-probe (Change B): among the final rotation
            // representatives, find the single stale near-quota ChatGPT-family
            // account and reserve it while still holding the entries lock.
            // `last_probe_at` is deliberately not changed here: admission and
            // credential resolution can fail before any upstream request is
            // sent, so only the dispatch boundary may consume the interval.
            let probe_selection = reprobe.and_then(|interval| {
                let entries = entries.as_ref()?;
                let mut candidate: Option<(usize, Option<u64>)> = None;
                for &index in &rotation {
                    let account = &accounts[index];
                    // Family is read from the stamped field directly, never
                    // through `account_key`'s name-heuristic fallback: an
                    // unstamped account (`None`) is fail-safe ineligible, and
                    // only the codex/ChatGPT family tolerates a probe request
                    // landing on an account that turns out still exhausted
                    // (`classify_codex` rotates immediately on every 429;
                    // Claude/Kimi can `PauseSame` a probe for up to 300s).
                    if account.store_family != Some(StoreFamily::Chatgpt) {
                        continue;
                    }
                    let (cooldown_until, ref assessment, _, _, _, _) = snapshots[index];
                    if cooldown_until.is_some_and(|until| until > now) || !assessment.near {
                        continue;
                    }
                    let health = entries
                        .get(&account_key(&provider, account))
                        .expect("snapshot pass above just inserted this entry");
                    if health.reprobe_reservation.is_some() {
                        continue;
                    }
                    if health
                        .last_probe_at
                        .is_some_and(|at| now.saturating_duration_since(at) < interval)
                    {
                        continue;
                    }
                    // Freshness is the newest observation for each logical
                    // window, combining its utilization and status stamps,
                    // plus the independent aggregate status observation. An
                    // account with no stamps at all has never been observed
                    // and is treated as infinitely old, i.e. always eligible.
                    let freshness = [
                        health
                            .quota
                            .observed_at_5h
                            .max(health.quota.observed_at_status_5h),
                        health
                            .quota
                            .observed_at_7d
                            .max(health.quota.observed_at_status_7d),
                        health
                            .quota
                            .observed_at_7d_oi
                            .max(health.quota.observed_at_status_7d_oi),
                        health.quota.observed_at_status,
                    ]
                    .into_iter()
                    .flatten()
                    .max();
                    if let Some(at) = freshness {
                        if at.saturating_add(interval.as_secs()) > unix_now {
                            continue;
                        }
                    }
                    // `None` sorts before every `Some`, so this naturally
                    // prefers a never-observed account over any stale one.
                    if candidate.is_none_or(|(_, current)| freshness < current) {
                        candidate = Some((index, freshness));
                    }
                }
                candidate.map(|(index, _)| index)
            });

            let pending_reprobe = probe_selection.map(|index| {
                let account = &accounts[index];
                let key = account_key(&provider, account);
                let health = entries
                    .as_mut()
                    .expect("a re-probe selection keeps the entries lock")
                    .get_mut(&key)
                    .expect("snapshot pass above just inserted this entry");
                let token = self.next_reprobe_token.fetch_add(1, Ordering::Relaxed);
                health.reprobe_reservation = Some(token);
                PendingReprobe {
                    index,
                    token,
                    key,
                    provider: provider.clone(),
                    account_name: account.name.clone(),
                }
            });

            (
                snapshots,
                ranked,
                rotation,
                pending_reprobe,
                quota_expired,
                cap_verdict,
                placement,
            )
        };

        if quota_expired {
            self.mark_dirty();
        }

        // Promotes the re-probe candidate, if any, to the front of a final
        // selection order — including the sticky fast path below, so a probe
        // is never starved by a healthy sticky account.
        let promote = |mut order: Vec<usize>| -> Vec<usize> {
            if let Some(probe) = pending_reprobe.as_ref().map(|pending| pending.index) {
                let position = order.iter().position(|&index| index == probe);
                debug_assert!(
                    position.is_some(),
                    "probe candidate must be present in the selection order"
                );
                if let Some(position) = position {
                    order.remove(position);
                    order.insert(0, probe);
                }
            }
            order
        };

        let ticket = binding.map(|(session, view)| {
            let (generation, prior) =
                view.map_or((0, None), |view| (view.generation, Some(view.account)));
            BindingTicket {
                provider,
                session,
                generation,
                prior,
                prior_ineligible: placement.and_then(|placement| placement.prior_ineligible),
            }
        });
        let head = placement.and_then(|placement| placement.head.map(|slot| ident_reps[slot]));

        let fast = match placement {
            Some(placement) => placement.fast,
            None => {
                let sticky = ranked[0];
                let (sticky_cooldown, ref sticky_quota, _, _, _, _) = snapshots[sticky];
                // `rotation` already excludes a disabled or paused sticky
                // account, so membership in it covers both checks the fast
                // path needs.
                rotation.contains(&sticky)
                    && sticky_cooldown.is_none_or(|until| until <= now)
                    && !sticky_quota.near
            }
        };
        if fast {
            return Selection {
                order: promote(rotation),
                pending_reprobe,
                cap: cap_verdict,
                ticket,
            };
        }

        let is_available =
            |index: usize| snapshots[index].0.is_none_or(|until: Instant| until <= now);
        // Headroom moves with every response. Ordering a displaced session's
        // fallbacks by it would move the session from account to account, and
        // each move is a full prompt-cache miss, because the cache belongs to
        // one account. A session therefore keeps its own ranking (the stable
        // sorts below leave `rotation` order alone on a tie), and only a
        // request without one, which round-robins anyway, takes the account
        // with the most margin first.
        let by_headroom = session_id.is_none();

        let mut available_under = rotation
            .iter()
            .copied()
            .filter(|&index| is_available(index) && !snapshots[index].1.near)
            .collect::<Vec<_>>();
        // The stable sorts below preserve rotation order as the final tiebreak.
        match pool {
            // Priority beats headroom; ties prefer the account projected to
            // keep the most margin before its tightest window resets.
            Some(pool_cfg) => {
                let sort_by_reset = self.effective_sort_by_reset(Some(pool_cfg));
                available_under.sort_by(|&left, &right| {
                    accounts[left]
                        .priority
                        .cmp(&accounts[right].priority)
                        .then_with(|| {
                            if sort_by_reset {
                                // Soonest reset first; None (unknown) sorts last.
                                let l = snapshots[left].3;
                                let r = snapshots[right].3;
                                match (l, r) {
                                    (Some(lt), Some(rt)) => lt.cmp(&rt),
                                    (Some(_), None) => std::cmp::Ordering::Less,
                                    (None, Some(_)) => std::cmp::Ordering::Greater,
                                    (None, None) => std::cmp::Ordering::Equal,
                                }
                            } else if by_headroom {
                                snapshots[right]
                                    .1
                                    .headroom
                                    .total_cmp(&snapshots[left].1.headroom)
                            } else {
                                std::cmp::Ordering::Equal
                            }
                        })
                })
            }
            // Legacy: `Option` orders `None` before `Some`, so accounts with
            // an unknown weekly reset sort first.
            None => available_under.sort_by(|&left, &right| {
                accounts[left]
                    .priority
                    .cmp(&accounts[right].priority)
                    .then_with(|| snapshots[left].2.cmp(&snapshots[right].2))
            }),
        }

        // Available accounts past a threshold. With `[server.pool]` set, the
        // soft-near ones (under the hard backstop) order by priority then
        // headroom — the all-near guard: a traffic spike degrades to
        // best-margin-first (within a priority tier) instead of emptying the
        // pool, mirroring the `available_under` tiebreak so a configured
        // primary stays preferred — and hard-over accounts still sort last.
        // Without it, soft == hard, so this is one rotation-order group
        // exactly as before #135. A session keeps its own ranking among the
        // soft-near ones too (`by_headroom`).
        let mut near_soft = Vec::new();
        let mut over_hard = Vec::new();
        for &index in &rotation {
            if !is_available(index) || !snapshots[index].1.near {
                continue;
            }
            if pool.is_some() && !snapshots[index].1.over_hard {
                near_soft.push(index);
            } else {
                over_hard.push(index);
            }
        }
        near_soft.sort_by(|&left, &right| {
            accounts[left]
                .priority
                .cmp(&accounts[right].priority)
                .then_with(|| {
                    if by_headroom {
                        snapshots[right]
                            .1
                            .headroom
                            .total_cmp(&snapshots[left].1.headroom)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
        });

        let mut cooled = rotation
            .iter()
            .copied()
            .filter(|&index| snapshots[index].0.is_some_and(|until| until > now))
            .collect::<Vec<_>>();
        cooled.sort_by_key(|&index| snapshots[index].0);

        let mut order: Vec<usize> = available_under
            .into_iter()
            .chain(near_soft)
            .chain(over_hard)
            .chain(cooled)
            .collect();
        // A chosen head leads; the rest keeps the failover order (FR-16).
        if let Some(head) = head {
            if let Some(position) = order.iter().position(|&index| index == head) {
                order.remove(position);
                order.insert(0, head);
            }
        }
        Selection {
            order: promote(order),
            pending_reprobe,
            cap: cap_verdict,
            ticket,
        }
    }

    pub fn note_quota(&self, provider: &str, account: &AccountConfig, headers: &HeaderMap) {
        {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let health = self.health_entry(&mut entries, account_key(provider, account));
            health.observed = true;
            let quota = &mut health.quota;
            let now = unix_now();

            // A response may carry the next window's reset after the old one
            // has passed. Expire the old state before any header can replace
            // that boundary.
            expire_stale_quota(quota, now);

            let wrote_utilization_5h = update_header(
                headers,
                "anthropic-ratelimit-unified-5h-utilization",
                &mut quota.utilization_5h,
            );
            let reset_5h = header_value::<u64>(headers, "anthropic-ratelimit-unified-5h-reset");
            let wrote_utilization_7d = update_header(
                headers,
                "anthropic-ratelimit-unified-7d-utilization",
                &mut quota.utilization_7d,
            );
            let reset_7d = header_value::<u64>(headers, "anthropic-ratelimit-unified-7d-reset");
            let wrote_utilization_7d_oi = update_header(
                headers,
                "anthropic-ratelimit-unified-7d_oi-utilization",
                &mut quota.utilization_7d_oi,
            );
            let reset_7d_oi =
                header_value::<u64>(headers, "anthropic-ratelimit-unified-7d_oi-reset");
            let wrote_status_5h =
                update_string_header(headers, QUOTA_STATUS_HEADERS[0], &mut quota.status_5h);
            let wrote_status_7d =
                update_string_header(headers, QUOTA_STATUS_HEADERS[1], &mut quota.status_7d);
            let wrote_status_7d_oi =
                update_string_header(headers, QUOTA_STATUS_HEADERS[2], &mut quota.status_7d_oi);
            let wrote_status = update_string_header(
                headers,
                "anthropic-ratelimit-unified-status",
                &mut quota.status,
            );

            if wrote_utilization_5h || wrote_status_5h {
                quota.reset_5h = preserve_future_reset(quota.reset_5h, reset_5h, now);
            } else if let Some(reset) = reset_5h {
                quota.reset_5h = Some(reset);
            }
            if wrote_utilization_5h {
                quota.observed_at_5h = Some(now);
            }
            if wrote_status_5h {
                quota.observed_at_status_5h = Some(now);
                quota.reset_at_status_5h =
                    reset_5h.or_else(|| quota.reset_5h.filter(|&reset| reset > now));
            }
            if wrote_utilization_7d || wrote_status_7d {
                quota.reset_7d = preserve_future_reset(quota.reset_7d, reset_7d, now);
            } else if let Some(reset) = reset_7d {
                quota.reset_7d = Some(reset);
            }
            if wrote_utilization_7d {
                quota.observed_at_7d = Some(now);
            }
            if wrote_status_7d {
                quota.observed_at_status_7d = Some(now);
                quota.reset_at_status_7d =
                    reset_7d.or_else(|| quota.reset_7d.filter(|&reset| reset > now));
            }
            if wrote_utilization_7d_oi || wrote_status_7d_oi {
                quota.reset_7d_oi = preserve_future_reset(quota.reset_7d_oi, reset_7d_oi, now);
            } else if let Some(reset) = reset_7d_oi {
                quota.reset_7d_oi = Some(reset);
            }
            if wrote_utilization_7d_oi {
                quota.observed_at_7d_oi = Some(now);
            }
            if wrote_status_7d_oi {
                quota.observed_at_status_7d_oi = Some(now);
                quota.reset_at_status_7d_oi =
                    reset_7d_oi.or_else(|| quota.reset_7d_oi.filter(|&reset| reset > now));
            }
            if wrote_status {
                quota.observed_at_status = Some(now);
                quota.reset_at_status =
                    header_value::<u64>(headers, "anthropic-ratelimit-unified-reset");
            }

            // The post-lock dirty mark below covers both this observation and
            // any expiry found while recomputing the provider metric.
            let (utilization, _quota_expired) =
                self.pool_utilization_for(provider, &mut entries, now);
            record_pool_utilization(provider, utilization);
        }
        self.mark_dirty();
    }

    /// Record the Codex backend's positional rate-limit header groups. A
    /// group's `window-minutes` identifies its bucket; the primary/secondary
    /// position does not. The recorded windows feed both the admin dashboard
    /// and Codex account selection via [`Self::select_order`] (issue #195).
    pub fn note_codex_quota(&self, provider: &str, account: &AccountConfig, headers: &HeaderMap) {
        {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let health = self.health_entry(&mut entries, account_key(provider, account));
            health.observed = true;
            let quota = &mut health.quota;
            let now = unix_now();

            expire_stale_quota(quota, now);

            for (minutes_header, utilization_header, reset_header) in [
                (
                    "x-codex-primary-window-minutes",
                    "x-codex-primary-used-percent",
                    "x-codex-primary-reset-at",
                ),
                (
                    "x-codex-secondary-window-minutes",
                    "x-codex-secondary-used-percent",
                    "x-codex-secondary-reset-at",
                ),
            ] {
                let minutes = header_value::<i64>(headers, minutes_header);
                let utilization = header_value::<f64>(headers, utilization_header)
                    .filter(|value| value.is_finite() && (0.0..=100.0).contains(value));
                let Some(window) = minutes.and_then(codex_window_bucket) else {
                    continue;
                };
                // The reset header can be blank (issue: a deployed multi-account
                // codex pool observed empty `x-codex-*-reset-at` groups), so
                // `reset` is best-effort while the utilization/status observation
                // below is unconditional — `observed_at_X` must not depend on
                // whether the reset happened to be present this time.
                let reset = header_value::<u64>(headers, reset_header);
                apply_codex_window(quota, window, utilization, reset, now);
            }

            if let Some(status) = headers
                .get("x-codex-rate-limit-reached-type")
                .and_then(|value| value.to_str().ok())
            {
                quota.status = Some(status.to_string());
                quota.observed_at_status = Some(now);
                quota.reset_at_status = None;
            }
            // The post-lock dirty mark below covers both this observation and
            // any expiry found while recomputing the provider metric.
            let (utilization, _quota_expired) =
                self.pool_utilization_for(provider, &mut entries, now);
            record_pool_utilization(provider, utilization);
        }
        self.mark_dirty();
    }

    /// Record the Codex backend's in-stream `codex.rate_limits` event. The
    /// websocket transport only sees quota headers on a fresh handshake, so a
    /// reused connection depends on this event for a per-turn observation. As
    /// with the headers, a window's `window_minutes` identifies its bucket and
    /// the primary/secondary position does not; a window with an unrecognized
    /// duration is skipped rather than guessed at. The event carries no
    /// rate-limit-reached type, so `status` stays header-driven.
    pub fn note_codex_rate_limits(
        &self,
        provider: &str,
        account: &AccountConfig,
        event: &serde_json::Value,
    ) {
        {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let health = self.health_entry(&mut entries, account_key(provider, account));
            health.observed = true;
            let quota = &mut health.quota;
            let now = unix_now();

            expire_stale_quota(quota, now);

            for position in ["primary", "secondary"] {
                let Some(reported) = event
                    .get("rate_limits")
                    .and_then(|limits| limits.get(position))
                    .filter(|window| window.is_object())
                else {
                    continue;
                };
                let Some(window) = reported
                    .get("window_minutes")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(codex_window_bucket)
                else {
                    continue;
                };
                let utilization = reported
                    .get("used_percent")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|value| value.is_finite() && (0.0..=100.0).contains(value));
                let reset = reported.get("reset_at").and_then(serde_json::Value::as_u64);
                apply_codex_window(quota, window, utilization, reset, now);
            }

            // The post-lock dirty mark below covers both this observation and
            // any expiry found while recomputing the provider metric.
            let (utilization, _quota_expired) =
                self.pool_utilization_for(provider, &mut entries, now);
            record_pool_utilization(provider, utilization);
        }
        self.mark_dirty();
    }

    /// Apply an authoritative usage snapshot from the Anthropic OAuth usage API
    /// to an account's quota state. Each reported window's utilization always
    /// overwrites the stored value — the usage API is authoritative and
    /// reconciles the header-derived state with out-of-band consumption. The
    /// window's `resets_at` overwrites the stored reset when present; when the
    /// poll omits it, the stored reset survives only if still in the future
    /// (see [`preserve_future_reset`]) — a past stored reset is cleared instead
    /// of kept, so it cannot suppress the utilization this same call just
    /// wrote at the next `expire_stale_quota` sweep. A window the snapshot
    /// omits entirely leaves any prior value (utilization, reset, observation
    /// time, and status metadata) untouched. Status fields and their freshness
    /// boundaries are not modified here: the usage API has no equivalent of
    /// the headers' `rejected` signals, so they stay header-driven. Marks the
    /// account observed, so the admin dashboard reports its usage even before
    /// the first proxied request.
    pub fn note_usage(&self, provider: &str, account: &AccountConfig, usage: &UsageSnapshot) {
        self.note_usage_inner(provider, account, usage, false, false);
    }

    /// Apply one successfully parsed, non-empty Codex `wham/usage` report.
    /// Unlike Claude's partial usage response, wham enumerates the account's
    /// 5h/7d windows, so the Codex parser can mark a bucket's utilization as
    /// authoritatively absent. Such a bucket's utilization and observation
    /// timestamp are cleared before reported windows are applied. For a
    /// reported bucket, reset metadata stays response-derived (the `x-codex-*`
    /// headers and the websocket `codex.rate_limits` event): a future stored
    /// reset survives, while an elapsed stored reset is dropped so it cannot
    /// immediately expire the fresh utilization. The parser's `resets_at` is
    /// ignored, and status metadata remains owned by response headers. The
    /// parser withholds both clear flags when any non-null window has an unknown
    /// duration, and the poller never calls this method for an empty snapshot or
    /// a failed fetch.
    pub(crate) fn note_codex_usage(
        &self,
        provider: &str,
        account: &AccountConfig,
        usage: &UsageSnapshot,
        clear_five_hour: bool,
        clear_seven_day: bool,
    ) {
        {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let health = self.health_entry(&mut entries, account_key(provider, account));
            health.observed = true;
            let now = unix_now();
            {
                let quota = &mut health.quota;
                // wham/usage reports only reconcile Codex utilization. Keep
                // reset metadata response-derived (the `x-codex-*` headers and
                // the websocket `codex.rate_limits` event) and status metadata
                // header-derived, including when a
                // recognized window is absent from the report. This also
                // prevents a stale signal in one bucket from expiring or
                // rewriting unrelated fields during another bucket's poll.
                if clear_five_hour {
                    quota.utilization_5h = None;
                    quota.observed_at_5h = None;
                }
                if clear_seven_day {
                    quota.utilization_7d = None;
                    quota.observed_at_7d = None;
                }
                if let Some(window) = &usage.five_hour {
                    quota.reset_5h = preserve_future_reset(quota.reset_5h, None, now);
                    quota.utilization_5h = Some(window.utilization);
                    quota.observed_at_5h = Some(now);
                }
                if let Some(window) = &usage.seven_day {
                    quota.reset_7d = preserve_future_reset(quota.reset_7d, None, now);
                    quota.utilization_7d = Some(window.utilization);
                    quota.observed_at_7d = Some(now);
                }
            }

            // Usage polling must not let the metric sweep mutate any other
            // QuotaState field. The read-only helper expires cloned quotas so
            // stale values do not feed the aggregate metric while the live
            // header-derived state remains intact for the next normal sweep.
            let utilization = self.pool_utilization_for_readonly(provider, &entries, now);
            record_pool_utilization(provider, utilization);
        }
        self.mark_dirty();
    }

    /// Apply one successfully polled set of named quota buckets: Antigravity's
    /// `retrieveUserQuotaSummary`, or the Grok CLI proxy's billing for an xAI
    /// account. Each response is a full authoritative snapshot on every call,
    /// so the buckets wholesale replace whatever the previous tick recorded —
    /// no partial-window reconciliation like Claude's per-window
    /// overwrite-if-present or Codex's clear-flags dance.
    ///
    /// Display-only on purpose: this leaves `health.quota` (5h/7d/aggregate
    /// status) untouched and records no utilization metric, so pool
    /// selection/rotation behavior is unchanged (both families already ignore
    /// quota) — matching the `/admin/observed` display-only precedent.
    pub fn note_quota_buckets(
        &self,
        provider: &str,
        account: &AccountConfig,
        buckets: Vec<QuotaBucketSnapshot>,
    ) {
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        let health = self.health_entry(&mut entries, account_key(provider, account));
        health.observed = true;
        health.quota_buckets = buckets;
    }

    fn note_usage_inner(
        &self,
        provider: &str,
        account: &AccountConfig,
        usage: &UsageSnapshot,
        clear_five_hour: bool,
        clear_seven_day: bool,
    ) {
        {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let health = self.health_entry(&mut entries, account_key(provider, account));
            health.observed = true;
            let quota = &mut health.quota;
            let now = unix_now();
            expire_stale_quota(quota, now);
            if clear_five_hour {
                quota.utilization_5h = None;
                quota.reset_5h = None;
                quota.status_5h = None;
                quota.observed_at_5h = None;
            }
            if clear_seven_day {
                quota.utilization_7d = None;
                quota.reset_7d = None;
                quota.status_7d = None;
                quota.observed_at_7d = None;
            }
            if let Some(window) = &usage.five_hour {
                quota.utilization_5h = Some(window.utilization);
                quota.reset_5h = preserve_future_reset(quota.reset_5h, window.resets_at, now);
                quota.observed_at_5h = Some(now);
            }
            if let Some(window) = &usage.seven_day {
                quota.utilization_7d = Some(window.utilization);
                quota.reset_7d = preserve_future_reset(quota.reset_7d, window.resets_at, now);
                quota.observed_at_7d = Some(now);
            }
            if let Some(window) = &usage.seven_day_oi {
                quota.utilization_7d_oi = Some(window.utilization);
                quota.reset_7d_oi = preserve_future_reset(quota.reset_7d_oi, window.resets_at, now);
                quota.observed_at_7d_oi = Some(now);
            }
            // The post-lock dirty mark below covers both this observation and
            // any expiry found while recomputing the provider metric.
            let (utilization, _quota_expired) =
                self.pool_utilization_for(provider, &mut entries, now);
            record_pool_utilization(provider, utilization);
        }
        self.mark_dirty();
    }

    pub fn cooldown(
        &self,
        provider: &str,
        account: &AccountConfig,
        duration: Duration,
        reason: &'static str,
    ) {
        self.cooldown_scoped(provider, account, duration, reason, CooldownScope::Account);
    }

    pub fn cooldown_scoped(
        &self,
        provider: &str,
        account: &AccountConfig,
        duration: Duration,
        reason: &'static str,
        scope: CooldownScope,
    ) {
        let _ = self.set_cooldown(provider, account, duration, reason, scope, false);
    }

    /// [`Self::cooldown_scoped`] for an account-wide refusal that states its own
    /// resume time: a window already running is never shortened, so a later,
    /// shorter refusal on the same account leaves the longer deadline standing.
    /// Returns the time left on the deadline that stands, which may exceed
    /// `duration`.
    pub fn cooldown_refusal(
        &self,
        provider: &str,
        account: &AccountConfig,
        duration: Duration,
        reason: &'static str,
    ) -> Duration {
        self.set_cooldown(
            provider,
            account,
            duration,
            reason,
            CooldownScope::Account,
            true,
        )
    }

    fn set_cooldown(
        &self,
        provider: &str,
        account: &AccountConfig,
        duration: Duration,
        reason: &'static str,
        scope: CooldownScope,
        keep_longer: bool,
    ) -> Duration {
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        let health = self.health_entry(&mut entries, account_key(provider, account));
        health.observed = true;
        health.enabled = !account.disabled;
        let now = Instant::now();
        let until = now + duration;
        let slot = match scope {
            CooldownScope::Account => &mut health.cooldown_until,
            CooldownScope::Fable => &mut health.cooldown_until_fable,
        };
        let standing = match (keep_longer, *slot) {
            (true, Some(running)) => running.max(until),
            _ => until,
        };
        *slot = Some(standing);
        // Any failover-worthy failure restarts the storm-control ramp: when the
        // account comes back it re-enters slow start instead of inheriting the
        // allowance it had grown before failing.
        health.ramp_allowance = 0;
        drop(entries);
        crate::metrics::record_pool_rotation(provider, reason);
        standing.saturating_duration_since(now)
    }

    /// Cool down one `(account, model)` pair: selection for `model` treats the
    /// account as cooling down until `duration` passes, while every other model
    /// on the account is unaffected. Unlike [`Self::cooldown_scoped`] this
    /// leaves the account-wide cooldowns and the storm-control ramp alone — the
    /// credential is healthy; the upstream only refused this one model for it
    /// (see [`is_codex_model_unsupported`]).
    pub fn cooldown_model(
        &self,
        provider: &str,
        account: &AccountConfig,
        model: &str,
        duration: Duration,
        reason: &'static str,
    ) {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        let health = self.health_entry(&mut entries, account_key(provider, account));
        health.observed = true;
        health.enabled = !account.disabled;
        // Prune on insert so expired refusals do not accumulate. On the inbound
        // passthrough the key is client-supplied, so the live refusals are
        // bounded too: an overlong model is not recorded at all (the refusal
        // still rotates; the account is merely re-tried for it), and a full
        // map records no new model. Keeping the existing entries means a burst
        // of bogus models cannot push out a genuine refusal recorded earlier.
        health.model_cooldowns.retain(|_, until| *until > now);
        let key = model.to_ascii_lowercase();
        let fits = health.model_cooldowns.contains_key(&key)
            || health.model_cooldowns.len() < MAX_MODEL_COOLDOWNS;
        if model.len() <= MAX_MODEL_COOLDOWN_KEY_BYTES && fits {
            health.model_cooldowns.insert(key, now + duration);
        }
        drop(entries);
        crate::metrics::record_pool_rotation(provider, reason);
    }

    /// Record that this account's credential is terminally dead: only an
    /// operator re-login can revive it. Callers must have established that the
    /// failure is terminal — [`crate::auth::claude::auth::is_terminal_refresh_failure`]
    /// for a rejected refresh, or a 401 on an unrefreshable credential — never
    /// on a transient failure.
    ///
    /// Deliberately separate from [`Self::cooldown`]: this changes nothing
    /// about selection or the cooldown clock, it only makes the dead account
    /// visible to the operator instead of letting it cycle silently.
    pub fn mark_needs_relogin(&self, provider: &str, account: &AccountConfig, cause: ReloginCause) {
        let key = account_key(provider, account);
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        // Raised *under* the entries lock, not before it: every other mutation
        // of this flag also happens under that lock, so the recompute in
        // `mark_healthy_scoped` can never interleave between raising the flag
        // and writing the mark and then store `false` over a live mark.
        self.any_needs_relogin.store(true, Ordering::Relaxed);
        for (sibling, health) in entries.iter_mut() {
            if backed_by_same_store_account(sibling, &key, account) {
                // `observed` too, and not only for symmetry with the entry
                // below: `snapshot` reports an unobserved entry as `unseen`
                // and drops every field on it, so a sibling that `select_order`
                // has created but no response has answered yet would carry the
                // mark and still render clean — the fan-out would be invisible
                // on exactly the row it was added for. The pool *has* processed
                // an upstream response for this credential; that is what the
                // fan-out asserts.
                health.observed = true;
                health.needs_relogin = Some(ReloginCause::strongest(health.needs_relogin, cause));
            }
        }
        let health = self.health_entry(&mut entries, key);
        health.observed = true;
        health.enabled = !account.disabled;
        health.needs_relogin = Some(ReloginCause::strongest(health.needs_relogin, cause));
    }

    /// Clear the needs-re-login mark alone, leaving every other health field —
    /// the cooldown included — untouched. Used where a response proves the
    /// credential authenticated without proving the account is healthy: a
    /// relayed non-401 4xx after a refresh. [`Self::mark_healthy_scoped`] is
    /// the wrong tool there because it also clears the cooldown, and this
    /// change is meant to add a signal, not to alter routing.
    pub fn clear_needs_relogin(&self, provider: &str, account: &AccountConfig) {
        let key = account_key(provider, account);
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        // Checked under the lock for the same reason the setters raise it there:
        // a fast path outside the lock could observe `false` while a mark is
        // landing and skip a clear that was ordered after it.
        if !self.any_needs_relogin.load(Ordering::Relaxed) {
            return;
        }
        for (sibling, health) in entries.iter_mut() {
            if *sibling == key || backed_by_same_store_account(sibling, &key, account) {
                health.needs_relogin = None;
            }
        }
        purge_store_relogin(
            &mut self
                .store_relogin
                .lock()
                .expect("store relogin lock poisoned"),
            &key,
            account,
        );
    }

    /// Pause or resume one provider lane for an account. The pause persists in
    /// memory until toggled again or the process restarts, without affecting a
    /// different provider that resolves to the same physical identity. Inserts
    /// a default health entry if the account has not been selected yet.
    pub fn set_paused(&self, provider: &str, account: &AccountConfig, paused: bool) {
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        let key = account_key(provider, account);
        let health = self.health_entry(&mut entries, key);
        if paused {
            health.paused_providers.insert(provider.to_string());
        } else {
            health.paused_providers.remove(provider);
        }
    }

    /// Whether an account is currently paused.
    pub fn is_paused(&self, provider: &str, account: &AccountConfig) -> bool {
        let entries = self.entries.lock().expect("account health lock poisoned");
        entries
            .get(&account_key(provider, account))
            .is_some_and(|h| h.paused_providers.contains(provider))
    }

    /// Set (or clear, with `None`) the runtime override of `sort_by_reset`.
    /// `[server.pool]` is process-wide, so this override applies to every
    /// provider using the pool tier.
    pub fn set_sort_by_reset_override(&self, value: Option<bool>) {
        *self
            .sort_by_reset_override
            .lock()
            .expect("account health lock poisoned") = value;
    }

    /// Effective `sort_by_reset`: the runtime override when set, else the
    /// config file's own `[server.pool] sort_by_reset`. Always `false` when
    /// `[server.pool]` is absent, whatever the override says — select_order_inner's
    /// legacy (no-pool) branch never consults this, so reporting the override's
    /// value there would claim an effect selection does not actually have.
    pub fn effective_sort_by_reset(&self, pool: Option<&PoolConfig>) -> bool {
        let Some(pool) = pool else {
            return false;
        };
        self.sort_by_reset_override
            .lock()
            .expect("account health lock poisoned")
            .unwrap_or(pool.sort_by_reset)
    }

    /// Set or clear the needs-re-login mark on every pool entry backed by one
    /// store account, whatever provider table it is reachable through. Used by
    /// the admin re-login and refresh-probe paths, which know an account by its
    /// store name rather than by the provider entry that selected it.
    ///
    /// Takes the name *and* the uuid rather than one conflated identity string,
    /// because the three [`AccountStateIdentity`] variants are keyed
    /// differently and a store account can land in any of them:
    ///
    /// - `Verified` — the credential file carried a `shuntAccountUuid`; keyed
    ///   by that uuid.
    /// - `StoreEntry` — a scanned store account with no uuid; keyed by name.
    /// - `UpstreamInline` — **the shape a name-only `[[providers.*.accounts]]`
    ///   entry gets**, which is the documented way to activate one store
    ///   account. `resolve_pool_accounts` leaves it `store_entry = false` with
    ///   no uuid (`inline_identity_key` returns `None` without a `credentials`
    ///   path or `token_env`), so it is keyed by `(upstream, name)`. Skipping
    ///   this variant made the admin probe unable to mark, and a re-login
    ///   unable to clear, exactly the accounts operators are told to configure.
    ///
    /// The two name-keyed variants are matched on the name alone, which is all
    /// [`AccountKey`] carries. An inline account that names a *different*
    /// credential (a `credentials` path whose file has no uuid) and happens to
    /// share this store account's name would therefore also match. Both error
    /// directions self-correct — a wrong set is cleared by that account's next
    /// success, a wrong clear is re-established by its next terminal failure —
    /// so this is preferred over leaving the ordinary configuration unreachable.
    ///
    /// The verdict is recorded in **two** places, because neither alone covers
    /// the accounts an operator can click Refresh on. Every health entry the
    /// pool already holds is updated, and the `(family, name, uuid)` ref itself
    /// is recorded in [`Self::store_relogin`]. An account the pool has never
    /// selected has no health entry at all, so the entry loop would update
    /// nothing and the dashboard would keep reporting it `unseen` — the defect
    /// in issue #439 — while inventing an entry here would mean synthesizing an
    /// [`AccountKey`] the selection path never produced. The side table is also
    /// the *durable* record even when entries did match: `forget_identity` and
    /// `cleanup_reprovisioned_pool_health` drop entries, and every path that
    /// clears the mark purges both, so keeping the ref costs nothing and
    /// survives an entry that does not.
    ///
    /// The clear arm purges by `(family, name-or-uuid)` rather than by ref
    /// equality, so it strips at least as much as this sets — a re-login that
    /// signs a different subscription in under the same store name changes the
    /// uuid, and an equality-removal would strand the old verdict on the fresh
    /// account. See [`purge_store_relogin_ref`].
    pub fn set_needs_relogin_for_store_account(
        &self,
        store_family: StoreFamily,
        account_name: &str,
        account_uuid: Option<&str>,
        needs_relogin: bool,
    ) {
        let marked = StoreAccountRef::new(store_family, account_name, account_uuid);
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        // Raised unconditionally, not from inside the entry loop: a never-selected
        // account matches no entry, and the flag gates the only path that clears
        // the mark ([`Self::mark_healthy_scoped`]). Leaving it down for a verdict
        // that lives only in the side table would mean nothing ever clears it.
        if needs_relogin {
            self.any_needs_relogin.store(true, Ordering::Relaxed);
        }
        for (key, health) in entries.iter_mut() {
            if marked.matches(key) {
                if needs_relogin {
                    // `snapshot` reports an unobserved entry as `unseen` and
                    // drops every field on it, and `select_order` leaves exactly
                    // such an entry behind for a row it considered but that
                    // never answered. Without this stamp the admin probe would
                    // record a terminal verdict the map holds and both
                    // dashboard tables hide — the same defect the proxy path's
                    // fan-out has to avoid ([`Self::mark_needs_relogin`]).
                    health.observed = true;
                }
                health.needs_relogin = needs_relogin.then(|| {
                    ReloginCause::strongest(health.needs_relogin, ReloginCause::RefreshGrant)
                });
            }
        }
        // Nested under the entries lock, per the ordering on `store_relogin`.
        let mut store_relogin = self
            .store_relogin
            .lock()
            .expect("store relogin lock poisoned");
        if needs_relogin {
            store_relogin.insert(marked);
        } else {
            purge_store_relogin_ref(&mut store_relogin, store_family, account_name, account_uuid);
        }
    }

    /// Whether any pool entry backed by one store account still carries the
    /// needs-re-login mark. Matched the same way as
    /// [`Self::set_needs_relogin_for_store_account`], because the admin paths
    /// know an account by its store name and uuid rather than by the provider
    /// entry that selected it.
    ///
    /// The refresh probe reports this *after* its own clear, so its response
    /// cannot claim recovery for an account the pool still considers dead. The
    /// side table is consulted alongside the entries, or an account nothing has
    /// ever selected would be reported alive by the probe while `/admin/api/pool`
    /// shows it as needing a re-login.
    ///
    /// The side table is read through the same `(family, name-or-uuid)`
    /// predicate the clears strip with ([`store_relogin_ref_matches`]), not by
    /// ref equality: a recorded ref carries whatever uuid the credential file
    /// reported when the probe ran, and demanding all three fields be equal
    /// would report a login alive while `/admin/api/pool` still renders the verdict
    /// — the contradiction this read-back exists to prevent.
    pub fn store_account_needs_relogin(
        &self,
        store_family: StoreFamily,
        account_name: &str,
        account_uuid: Option<&str>,
    ) -> bool {
        let marked = StoreAccountRef::new(store_family, account_name, account_uuid);
        let entries = self.entries.lock().expect("account health lock poisoned");
        entries
            .iter()
            .any(|(key, health)| health.needs_relogin.is_some() && marked.matches(key))
            || self
                .store_relogin
                .lock()
                .expect("store relogin lock poisoned")
                .iter()
                .any(|recorded| {
                    store_relogin_ref_matches(recorded, store_family, account_name, account_uuid)
                })
    }

    /// Clear the mark on every pool entry backed by one store account, but only
    /// where a *grant* failure set it ([`ReloginCause::RefreshGrant`]).
    ///
    /// This is what the admin refresh probe calls on success. The probe only
    /// exercises the refresh grant, which proves the refresh token is alive —
    /// not that the account can serve inference. An account marked because the
    /// provider rejected a bearer it actually presented
    /// ([`ReloginCause::ServedRequest`]) is still dead, and clearing it here
    /// would hide that until the next real request re-established it. Such a
    /// mark is cleared only by a served response, in
    /// [`Self::mark_healthy_scoped`].
    ///
    /// The side table is purged unconditionally, without the `RefreshGrant`
    /// guard the entry loop carries: only the admin probe writes there and its
    /// verdict is always grant-caused, so membership *is* the guard. It is
    /// purged by `(family, name-or-uuid)` rather than by ref equality, so the
    /// clear is at least as wide as the set — see [`purge_store_relogin_ref`].
    pub fn clear_grant_relogin_for_store_account(
        &self,
        store_family: StoreFamily,
        account_name: &str,
        account_uuid: Option<&str>,
    ) {
        let marked = StoreAccountRef::new(store_family, account_name, account_uuid);
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        for (key, health) in entries.iter_mut() {
            if health.needs_relogin != Some(ReloginCause::RefreshGrant) {
                continue;
            }
            if marked.matches(key) {
                health.needs_relogin = None;
            }
        }
        purge_store_relogin_ref(
            &mut self
                .store_relogin
                .lock()
                .expect("store relogin lock poisoned"),
            store_family,
            account_name,
            account_uuid,
        );
    }

    /// Whether this account's own health entry currently carries the
    /// needs-re-login mark.
    ///
    /// Entry-scoped on purpose, and therefore **narrower** than
    /// [`Self::store_account_needs_relogin`]: it does not consult the
    /// store-name side table, so an account the pool has never selected reports
    /// `false` here while `/admin/api/pool` and the probe's own read-back report the
    /// verdict. Ask this when the question really is about one keyed row; ask
    /// the store-scoped reader when the question is "does the pool consider this
    /// credential dead".
    pub fn needs_relogin(&self, provider: &str, account: &AccountConfig) -> bool {
        let entries = self.entries.lock().expect("account health lock poisoned");
        entries
            .get(&account_key(provider, account))
            .is_some_and(|health| health.needs_relogin.is_some())
    }

    /// Clear the account-wide cooldown and record the account as observed-healthy.
    /// A non-Fable success proves nothing about the Fable quota bucket, so this
    /// compatibility entry point deliberately leaves the Fable-only slot intact.
    /// `turn_succeeded` gates slow-start growth: a relayed client error (4xx)
    /// proves the account reachable — hence healthy — but must not pre-warm
    /// storm-control capacity, or a burst of malformed requests would bypass
    /// slow start before valid traffic arrives.
    pub fn mark_healthy(&self, provider: &str, account: &AccountConfig, turn_succeeded: bool) {
        self.mark_healthy_scoped(provider, account, turn_succeeded, false);
    }

    pub fn mark_healthy_scoped(
        &self,
        provider: &str,
        account: &AccountConfig,
        turn_succeeded: bool,
        is_fable: bool,
    ) {
        let key = account_key(provider, account);
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        // A served response disproves the mark on every row backed by this
        // credential, not only the row that carried the request — the mark fans
        // out, so the clear has to reach at least as far or a live credential
        // stays condemned on its sibling rows until each one happens to serve a
        // request of its own. Only the mark: the cooldown and the ramp stay
        // per-row, because this change adds a signal and must not alter routing.
        //
        // Gated on `any_needs_relogin`: this runs on every served response, and
        // in the steady state there is nothing to clear. The scan also recomputes
        // the flag, so it stops running once the last mark is gone.
        if self.any_needs_relogin.load(Ordering::Relaxed) {
            let mut still_marked = false;
            for (sibling, health) in entries.iter_mut() {
                if *sibling == key {
                    continue;
                }
                if backed_by_same_store_account(sibling, &key, account) {
                    health.needs_relogin = None;
                }
                still_marked |= health.needs_relogin.is_some();
            }
            // The same evidence disproves a verdict the admin probe recorded by
            // store name, so the side table is purged here too — and then folded
            // into the recomputed flag *after* the purge. Without that fold the
            // flag would drop to `false` while a never-selected account's side
            // mark is still live, and this scan — the only thing that ever
            // clears it — would never run again.
            let mut store_relogin = self
                .store_relogin
                .lock()
                .expect("store relogin lock poisoned");
            purge_store_relogin(&mut store_relogin, &key, account);
            still_marked |= !store_relogin.is_empty();
            drop(store_relogin);
            // The entry for `key` is cleared unconditionally just below, so it
            // is deliberately excluded from the recomputed flag.
            self.any_needs_relogin
                .store(still_marked, Ordering::Relaxed);
        }
        let health = self.health_entry(&mut entries, key);
        health.observed = true;
        health.enabled = !account.disabled;
        health.cooldown_until = None;
        // A response the account actually served proves the credential is
        // alive, whatever a previous 401 concluded.
        health.needs_relogin = None;
        if is_fable {
            health.cooldown_until_fable = None;
        }
        // Slow-start growth: each successful response doubles the identity's
        // admission allowance, so a healthy account leaves the ramp within a
        // handful of turns. `0` means the ramp is inactive (storm control off,
        // or a cooldown just reset it) — growing it here would skip the
        // re-seed in `try_admit`.
        if turn_succeeded && health.ramp_allowance > 0 {
            health.ramp_allowance = health.ramp_allowance.saturating_mul(2);
        }
    }

    /// Record one upstream attempt against this account for the admin
    /// snapshot. The adapters reach this through [`CountAttempt`], which times
    /// the send; `request_stats` defines what one attempt is.
    ///
    /// Unlike [`Self::note_quota`] and [`Self::cooldown`], this never creates
    /// an entry: selection has already created one for every candidate, so a
    /// missing entry means the account was forgotten while the attempt was in
    /// flight, and its outcome is discarded. The same discard covers an entry
    /// re-created for the identity after that forget: `CountAttempt` captures
    /// the entry's [`AccountHealth::generation`] at dispatch and the record
    /// only lands while it is unchanged, so a delete-and-re-add mid-flight
    /// cannot hand the old attempt's counters to the replacement entry. A
    /// forget of a different identity leaves this entry's generation alone.
    pub fn note_attempt(&self, provider: &str, account: &AccountConfig, outcome: AttemptOutcome) {
        let key = account_key(provider, account);
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        if let Some(health) = entries.get_mut(&key) {
            health.requests.record(outcome);
        }
    }

    /// The generation of the entry under `provider`/`account`, or `0` when
    /// the pool holds no entry for it. Captured by an in-flight attempt at
    /// dispatch and re-checked when its outcome records.
    pub(crate) fn entry_generation(&self, provider: &str, account: &AccountConfig) -> u64 {
        let key = account_key(provider, account);
        let entries = self.entries.lock().expect("account health lock poisoned");
        entries
            .get(&key)
            .map(|health| health.generation)
            .unwrap_or(0)
    }

    /// [`Self::health_entry`], also caching the key's [`IdentityHashes`] on
    /// the entry when `hashes` is set, in the same map lookup.
    fn health_entry_with_hashes<'a>(
        &self,
        entries: &'a mut HashMap<AccountKey, AccountHealth>,
        key: AccountKey,
        hashes: bool,
    ) -> &'a mut AccountHealth {
        use std::collections::hash_map::Entry;
        let health = match entries.entry(key) {
            Entry::Occupied(mut occupied) => {
                if hashes && occupied.get().identity_hashes.is_none() {
                    let identity_hashes = IdentityHashes::of(occupied.key());
                    occupied.get_mut().identity_hashes = Some(identity_hashes);
                }
                occupied.into_mut()
            }
            Entry::Vacant(vacant) => {
                let identity_hashes = hashes.then(|| IdentityHashes::of(vacant.key()));
                vacant.insert(AccountHealth {
                    identity_hashes,
                    ..AccountHealth::default()
                })
            }
        };
        if health.generation == 0 {
            health.generation = self.next_entry_generation.fetch_add(1, Ordering::Relaxed) + 1;
        }
        health
    }

    /// The pool's health entry for `key`, stamping a fresh generation when it
    /// is created.
    fn health_entry<'a>(
        &self,
        entries: &'a mut HashMap<AccountKey, AccountHealth>,
        key: AccountKey,
    ) -> &'a mut AccountHealth {
        let health = entries.entry(key).or_default();
        if health.generation == 0 {
            health.generation = self.next_entry_generation.fetch_add(1, Ordering::Relaxed) + 1;
        }
        health
    }

    /// Storm-control admission gate (issue #195): admit a request to this
    /// account identity only while its in-flight count is under the slow-start
    /// allowance. The allowance re-seeds to `initial` for an identity that has
    /// been idle for [`RAMP_IDLE_RESET`] (or whose ramp was reset by
    /// [`Self::cooldown`]), doubles per successful response
    /// ([`Self::mark_healthy`]), and is bypassed with `force` so a caller can
    /// always attempt its last remaining candidate rather than fail the
    /// request. Returns `None` when the identity is saturated; the returned
    /// guard releases the slot on drop. The guard is owned (holds the pool
    /// `Arc`) so callers can move it into the relayed response body stream —
    /// for a streaming turn the slot must stay held until the stream finishes,
    /// not just until upstream returns headers (the response body is lazy).
    pub fn try_admit(
        self: Arc<Self>,
        provider: &str,
        account: &AccountConfig,
        initial: u32,
        force: bool,
    ) -> Option<AdmissionGuard> {
        let key = account_key(provider, account);
        {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            // Captured under the lock so `ramp_last_activity` (only ever
            // written under this same lock) can never be later than `now`.
            let now = Instant::now();
            let health = self.health_entry(&mut entries, key.clone());
            let idle = health.in_flight == 0
                && health
                    .ramp_last_activity
                    .is_none_or(|at| now.saturating_duration_since(at) >= RAMP_IDLE_RESET);
            if health.ramp_allowance == 0 || idle {
                health.ramp_allowance = initial.max(1);
            }
            if !force && health.in_flight >= health.ramp_allowance {
                tracing::debug!(
                    provider,
                    account = %account.name,
                    "storm control deferred admission; trying the next account"
                );
                return None;
            }
            health.in_flight = health.in_flight.saturating_add(1);
            health.ramp_last_activity = Some(now);
        }
        Some(AdmissionGuard { pool: self, key })
    }

    /// [`Self::try_admit`] applied to the candidate at `position` (0-based) of
    /// `candidates` in a failover order — the shared admission step of every
    /// pool loop. The outer `None` means the identity is saturated and the
    /// caller should rotate to the next candidate; `Some` carries the
    /// admission to hold — a guard, or `None` when admission gating is
    /// disabled (`ramp_initial` unset). The final candidate is always
    /// admitted (`force`): spilling a burst across the pool beats failing
    /// requests outright.
    pub fn admit_candidate(
        self: &Arc<Self>,
        provider: &str,
        account: &AccountConfig,
        ramp_initial: Option<u32>,
        position: usize,
        candidates: usize,
    ) -> Option<Option<AdmissionGuard>> {
        match ramp_initial {
            Some(initial) => {
                let force = position + 1 == candidates;
                self.clone()
                    .try_admit(provider, account, initial, force)
                    .map(Some)
            }
            None => Some(None),
        }
    }

    /// Forget pool health and refresh state for one physical store identity.
    /// Removing persisted quota marks the pool dirty so the next flush removes it.
    ///
    /// `identity` is whichever of the uuid or the store name the caller's store
    /// resolved (`account_uuid(name).unwrap_or(name)` at the admin call sites),
    /// which is all the *entries*/`refresh_locks`/`memberships` matcher below
    /// needs — those are keyed by identity. `store_name` is for the side table
    /// alone: a verdict recorded with no uuid is keyed by the store name, and
    /// the delete may well resolve `identity` to a uuid the probe never saw
    /// (the uuid read failed at probe time and succeeded here), leaving the ref
    /// unpurgeable through `identity`. Pass `None` only where no name is
    /// available.
    pub fn forget_identity(
        &self,
        store_family: StoreFamily,
        identity: &str,
        store_name: Option<&str>,
    ) {
        let matches = |key: &AccountKey| {
            key.store_family == store_family
                && match &key.identity {
                    AccountStateIdentity::Verified { id }
                    | AccountStateIdentity::StoreEntry { name: id } => id == identity,
                    AccountStateIdentity::UpstreamInline { .. } => false,
                }
        };
        let removed_quota = {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let removed_quota = entries
                .iter()
                .any(|(key, health)| matches(key) && health.quota.has_signal());
            entries.retain(|key, _| !matches(key));
            removed_quota
        };
        self.refresh_locks
            .lock()
            .expect("account refresh-lock map poisoned")
            .retain(|key, _| !matches(key));
        // Sessions bound to the forgotten identity are placed afresh on their
        // next request. Taken after `entries` is released (lock order).
        let removed_bindings = {
            let mut bindings = self.bindings.lock().expect("session binding lock poisoned");
            let removed = bindings.remove_matching(matches);
            if bindings.len() == 0 {
                self.any_bindings.store(false, Ordering::Release);
            }
            removed > 0
        };
        // Purge the forgotten identity from every upstream's membership map too,
        // so a deleted/rotated account leaves no dead `AccountKey` behind (the
        // per-upstream map is otherwise only rebuilt on the next
        // `sync_enabled_accounts`, which never runs for a decommissioned
        // upstream). Empty inner maps are left in place — harmless, and reused on
        // the next sync.
        self.memberships
            .lock()
            .expect("account membership lock poisoned")
            .values_mut()
            .for_each(|members| members.retain(|key, _| !matches(key)));
        // A forgotten identity must not keep a store-name verdict alive either:
        // `DELETE /admin/api/accounts/claude/{name}` reaches here through
        // `forget_pool_health_if_absent`, and a ref left behind would re-condemn
        // a same-named account added later — through the name fallback in
        // `store_relogin_ref_condemns`, even when the re-add carries a different
        // credential. Matched on either half of the ref, because `identity` is
        // whichever of the two the store resolved, *and* on `store_name`,
        // because the two need not be the same half: a uuid-less verdict is
        // keyed by name while a delete that reads the uuid successfully arrives
        // here with the uuid, and neither ref field would equal it.
        self.store_relogin
            .lock()
            .expect("store relogin lock poisoned")
            .retain(|marked| {
                !(marked.store_family == store_family
                    && (marked.uuid.as_deref() == Some(identity)
                        || marked.name == identity
                        || Some(marked.name.as_str()) == store_name))
            });
        if removed_quota || removed_bindings {
            self.mark_dirty();
        }
    }

    /// Drop a store-name verdict for `name` in `store_family`, leaving every
    /// other pool state untouched.
    ///
    /// Split out of [`Self::forget_identity`] because that method purges two
    /// kinds of state under one predicate: `entries`/`refresh_locks`/
    /// `memberships` are keyed by *identity*, while [`Self::store_relogin`] is
    /// keyed by the store *name*. `forget_pool_health_if_absent` must preserve
    /// the identity-keyed half whenever another alias still resolves to the
    /// same identity — but the deleted name's verdict has to go regardless,
    /// because the caller has already removed (or re-provisioned) that name and
    /// a ref left behind would condemn whatever is added under it next through
    /// the name fallback in [`store_relogin_ref_condemns`].
    ///
    /// Matched on `(family, name)` alone, which is deliberately wider than the
    /// accept side: a store name is unique within its family, so it cannot
    /// reach another account's verdict, and a sibling alias's own verdict is a
    /// separate ref keyed by that alias's own name. Over-stripping is fail-safe
    /// — the next terminal refresh probe re-marks.
    pub fn forget_store_relogin_name(&self, store_family: StoreFamily, name: &str) {
        self.store_relogin
            .lock()
            .expect("store relogin lock poisoned")
            .retain(|marked| !(marked.store_family == store_family && marked.name == name));
    }

    /// Read-only per-account health snapshot for the admin dashboard, in the
    /// given account order. Never mutates the round-robin cursor and never
    /// inserts entries for accounts the pool has not yet seen; it only clears
    /// quota buckets whose reset has already passed, exactly as the next
    /// `select_order` would. Carries no token material.
    pub fn snapshot(
        &self,
        provider: &str,
        accounts: &[AccountConfig],
        model: Option<&str>,
        pool: Option<&PoolConfig>,
    ) -> Vec<AccountSnapshot> {
        let now = Instant::now();
        let unix_now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let is_fable = is_fable_model(model);
        let (snapshots, quota_expired) = {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            // Taken once for the whole sweep, nested under the entries lock per
            // the ordering on `store_relogin`. Empty in the steady state, which
            // is why the unseen branch tests that before matching anything.
            let store_relogin = self
                .store_relogin
                .lock()
                .expect("store relogin lock poisoned");
            let store_marked = !store_relogin.is_empty();
            let mut quota_expired = false;
            let snapshots = accounts
                .iter()
                .map(|account| {
                    let key = account_key(provider, account);
                    // Whether the side table condemns *this* account, computed
                    // once for both branches below — a verdict the admin refresh
                    // probe recorded by store name (issue #439) has to reach the
                    // row whether or not the pool has an entry for it.
                    //
                    // Matched exactly as the purge matches, through the *account*
                    // rather than through `key`. A `Verified` key carries a uuid
                    // and no name, so `StoreAccountRef::matches` can only reach it
                    // by uuid — and the probe records whatever
                    // `claude_store::account_uuid` returned, which is `None` both
                    // when the credential file carries no `shuntAccountUuid` and
                    // when that read failed (`unwrap_or(None)`,
                    // `admin::refresh_claude_account`). An operator may also set
                    // `uuid` on the provider entry directly
                    // (`AccountConfig::uuid` is a config key), so the two need not
                    // agree even without a race. Keying off the account gives the
                    // name back, which is what makes the accept side as wide as
                    // the set that recorded the verdict — otherwise a recorded
                    // verdict is silently never shown, which is issue #439 all
                    // over again.
                    //
                    // Narrowed exactly as the purge is, too: an account carrying
                    // its own `credentials` path or `token_env` is a different
                    // credential that merely shares the store account's name, and
                    // serving on it never purges the verdict
                    // (`purge_store_relogin`), so accepting it here would condemn
                    // an unrelated credential with nothing able to clear it.
                    //
                    // `store_marked` short-circuits first, so the steady state
                    // (an empty side table) scans nothing.
                    let store_backed = account.credentials.is_none() && account.token_env.is_none();
                    let account_uuid = account
                        .uuid
                        .as_deref()
                        .filter(|uuid| !uuid.trim().is_empty());
                    let store_condemned = store_marked
                        && store_backed
                        && store_relogin.iter().any(|marked| {
                            store_relogin_ref_condemns(
                                marked,
                                key.store_family,
                                &account.name,
                                account_uuid,
                            )
                        });
                    let entry = entries.get_mut(&key);
                    let requests = entry
                        .as_ref()
                        .map(|health| health.requests)
                        .unwrap_or_default();
                    // `paused` is read from any entry that exists regardless of
                    // `observed`, so an operator's pause shows up immediately even
                    // before the account is ever selected.
                    let paused = entry
                        .as_ref()
                        .is_some_and(|health| health.paused_providers.contains(provider));
                    let Some(health) = entry.filter(|health| health.observed) else {
                        // Never selected, or selected but not yet answered (a default
                        // entry from `select_order`): report a clean, available slot —
                        // except for the one thing that can be known about an account
                        // with no entry at all, the side table's verdict, and the
                        // attempts an unanswered entry has already counted. `has_state`
                        // stays `false`, which is still true and which both dashboard
                        // tables already read *after* `needs_relogin`, so the row
                        // renders "needs re-login" rather than "unseen".
                        return AccountSnapshot::unseen(
                            account,
                            store_condemned,
                            paused,
                            requests,
                            pool,
                        );
                    };
                    quota_expired |= expire_stale_quota(&mut health.quota, unix_now);
                    let quota = assess_quota(&health.quota, account, is_fable, pool, unix_now);
                    let cooldown_secs_remaining = health
                        .cooldown_until
                        .and_then(|until| until.checked_duration_since(now))
                        .map(|remaining| remaining.as_secs());
                    let cooldown_fable_secs_remaining = health
                        .cooldown_until_fable
                        .and_then(|until| until.checked_duration_since(now))
                        .map(|remaining| remaining.as_secs());
                    let cooling = cooldown_secs_remaining.is_some()
                        || (is_fable && cooldown_fable_secs_remaining.is_some());
                    let (capped, capped_fable) = cap_flags(&health.quota, account, pool);
                    let (max_utilization_5h, max_utilization_7d, max_utilization_fable) =
                        resolved_caps(account, pool);
                    AccountSnapshot {
                        name: account.name.clone(),
                        has_state: true,
                        available: !account.disabled
                            && !health.paused_providers.contains(provider)
                            && !cooling
                            && !quota.near
                            && !capped
                            && !(is_fable && capped_fable),
                        near_quota: quota.near,
                        exhausted: shared_window_exhausted(&health.quota),
                        capped,
                        capped_fable,
                        cap_clears_at: cap_exclusion(&health.quota, account, false, pool)
                            .and_then(|exclusion| exclusion.eligible_at),
                        cap_clears_at_fable: cap_exclusion(&health.quota, account, true, pool)
                            .and_then(|exclusion| exclusion.eligible_at),
                        cooldown_secs_remaining,
                        cooldown_fable_secs_remaining,
                        priority: account.priority,
                        disabled: account.disabled,
                        paused: health.paused_providers.contains(provider),
                        headroom_secs: (pool.is_some() && quota.headroom.is_finite())
                            .then_some(quota.headroom as i64),
                        utilization_5h: health.quota.utilization_5h,
                        reset_5h: health.quota.reset_5h,
                        utilization_7d: health.quota.utilization_7d,
                        reset_7d: health.quota.reset_7d,
                        utilization_7d_oi: health.quota.utilization_7d_oi,
                        reset_7d_oi: health.quota.reset_7d_oi,
                        max_utilization_5h,
                        max_utilization_7d,
                        max_utilization_fable,
                        status: health.quota.status.clone(),
                        quota_buckets: health.quota_buckets.clone(),
                        // The entry's own mark *or* the side table's, because
                        // the set cannot always reach the entry: a verdict
                        // recorded with no uuid — the credential file carried no
                        // `shuntAccountUuid`, or that read failed into `None` —
                        // matches a `Verified` entry through
                        // `StoreAccountRef::matches` by uuid alone and so never
                        // stamps it, while this row's own `uuid` config key still
                        // keys the entry. Reporting only the entry there would
                        // answer `false` here while `store_account_needs_relogin`
                        // answers `true` for the same account, which is issue #439
                        // wearing an observed entry.
                        //
                        // Safe to OR in because every clear purges the side table
                        // too (`mark_healthy_scoped` and `clear_needs_relogin`
                        // call `purge_store_relogin`, which strips by the wide
                        // `(family, name-or-uuid)` predicate), so one served
                        // response on any row backed by that store account lifts
                        // it here as well.
                        needs_relogin: health.needs_relogin.is_some() || store_condemned,
                        requests_attempted: requests.attempted(),
                        requests_succeeded: requests.succeeded(),
                        requests_failed: requests.failed(),
                        requests_cancelled: requests.cancelled(),
                        mean_latency_ms: requests.mean_latency_ms(),
                    }
                })
                .collect();
            (snapshots, quota_expired)
        };
        if quota_expired {
            self.mark_dirty();
        }
        snapshots
    }

    /// Mark the pool's quota state as changed since the last flush. Called by
    /// every quota mutation so the opt-in persister ([`crate::state_persist`])
    /// can skip idle flushes. Also used to retry a failed persistence write.
    pub(crate) fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Atomically read-and-clear the dirty flag. Returns `true` when quota has
    /// changed since the previous call, meaning the persister should write.
    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    /// Return an account's raw quota without running any expiry or persistence
    /// path. This is test-only so restore tests can inspect state before a
    /// later selection, snapshot, or export sweep.
    #[cfg(test)]
    pub(crate) fn raw_quota_for_test(&self, key: &AccountKey) -> Option<(bool, QuotaState)> {
        let entries = self.entries.lock().expect("account health lock poisoned");
        entries
            .get(key)
            .map(|health| (health.observed, health.quota.clone()))
    }

    /// Snapshot every observed physical account's quota for on-disk persistence.
    pub(crate) fn export_quotas(&self) -> Vec<(AccountKey, QuotaState)> {
        let (quotas, quota_expired) = {
            let mut entries = self.entries.lock().expect("account health lock poisoned");
            let now = unix_now();
            let mut quota_expired = false;
            let quotas = entries
                .iter_mut()
                .filter_map(|(key, health)| {
                    quota_expired |= expire_stale_quota(&mut health.quota, now);
                    (health.observed && health.quota.has_signal())
                        .then(|| (key.clone(), health.quota.clone()))
                })
                .collect();
            (quotas, quota_expired)
        };
        if quota_expired {
            self.mark_dirty();
        }
        quotas
    }

    /// Live session bindings counted per provider, then per bound account key,
    /// for the admin pool view (FR-14). Expired bindings are not counted. Takes
    /// the bindings lock once, and never while `entries` is held; skips it
    /// while the table has never held a binding.
    pub(crate) fn bound_session_counts(&self) -> HashMap<String, HashMap<AccountKey, usize>> {
        if !self.any_bindings.load(Ordering::Acquire) {
            return HashMap::new();
        }
        self.bindings
            .lock()
            .expect("session binding lock poisoned")
            .bound_counts(unix_now())
    }

    /// Snapshot every live session binding for persistence (ADR-0008 §6).
    /// Rows carry the session hash, never a raw id, and `last_used` rounded
    /// down to the hour.
    pub(crate) fn export_bindings(&self) -> Vec<BindingRow> {
        self.bindings
            .lock()
            .expect("session binding lock poisoned")
            .export(unix_now())
    }

    /// Seed the binding table with rows restored at boot, keeping only those
    /// `keep` accepts (an account still configured, FR-12). Expired and
    /// malformed rows are dropped and the table's cap holds, as in
    /// `SessionBindings::import`. Returns how many bindings the table holds
    /// afterwards.
    ///
    /// Raises `any_bindings` under the bindings lock when the table is
    /// non-empty, so the next selection takes the lock and follows a restored
    /// binding instead of skipping the table.
    pub(crate) fn import_bindings(
        &self,
        rows: impl IntoIterator<Item = BindingRow>,
        keep: impl Fn(&BindingRow) -> bool,
    ) -> usize {
        let (len, dirty) = {
            let mut bindings = self.bindings.lock().expect("session binding lock poisoned");
            bindings.import(rows.into_iter().filter(|row| keep(row)), unix_now());
            let len = bindings.len();
            if len > 0 {
                self.any_bindings.store(true, Ordering::Release);
            }
            // Set only when the cap evicted restored rows: rewrite the file
            // without them.
            (len, bindings.take_persist_dirty())
        };
        if dirty {
            self.mark_dirty();
        }
        len
    }

    /// Seed the pool with quotas restored from disk at boot. Returns whether
    /// any quota or observation timestamp was corrected. Expired quota is
    /// swept before missing timestamps are backfilled, so a past-reset window
    /// cannot be made fresh during migration. A restored signal with no
    /// observation time is stamped with boot time rather than left unstamped:
    /// `expire_stale_quota` treats an unstamped reset-less signal as expired,
    /// which would defeat the intended warm start. Version-2 migration uses
    /// the old combined timestamp for surviving per-window status and may
    /// synthesize an aggregate deadline stamp from the earliest captured
    /// reset. That synthetic value can remain in the v3 rewrite; normal v3
    /// import does not infer either form from reset metadata. Every import
    /// still normalizes orphan metadata, expires elapsed signals, clamps
    /// future timestamps to boot time, and stamps a surviving aggregate that
    /// lacks its observation time with boot time. This correction runs only at
    /// import, so a future timestamp created at runtime by a backwards clock
    /// remains until the next restart.
    pub(crate) fn import_quotas(
        &self,
        quotas: impl IntoIterator<Item = (AccountKey, QuotaState)>,
    ) -> bool {
        self.import_quotas_mode(quotas, false)
    }

    /// Import quota state with the version-2 combined timestamp compatibility
    /// path. Only persistence migration may enable this mode; live callers and
    /// normal v3 restore must keep utilization and status freshness separate.
    /// The legacy path may synthesize an aggregate deadline stamp from the
    /// earliest captured reset. That value is retained by the v3 rewrite;
    /// normal v3 restore does not reinterpret it from reset metadata.
    pub(crate) fn import_quotas_legacy(
        &self,
        quotas: impl IntoIterator<Item = (AccountKey, QuotaState)>,
    ) -> bool {
        self.import_quotas_mode(quotas, true)
    }

    fn import_quotas_mode(
        &self,
        quotas: impl IntoIterator<Item = (AccountKey, QuotaState)>,
        legacy_combined_timestamps: bool,
    ) -> bool {
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        let now = unix_now();
        let mut corrected = false;
        for (key, mut quota) in quotas {
            // v2's combined timestamp belongs to whichever signal survived;
            // normalize that ownership before expiry so a stale utilization
            // timestamp cannot make a future reset-only record disappear.
            // The same legacy pass captures an unstamped aggregate's earliest
            // reset deadline before `stamp_missing_observation` can apply the
            // ordinary boot-time fallback.
            if legacy_combined_timestamps {
                corrected |= migrate_legacy_status_timestamps(&mut quota, now);
            }
            corrected |= normalize_signal_metadata(&mut quota);
            corrected |= expire_stale_quota(&mut quota, now);
            corrected |= stamp_missing_observation(&mut quota, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_5h, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_7d, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_7d_oi, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_status_5h, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_status_7d, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_status_7d_oi, now);
            corrected |= clamp_future_observation(&mut quota.observed_at_status, now);
            let health = self.health_entry(&mut entries, key);
            health.observed = true;
            health.quota = quota;
        }
        corrected
    }

    fn pool_utilization_for(
        &self,
        upstream: &str,
        entries: &mut HashMap<AccountKey, AccountHealth>,
        now: u64,
    ) -> ([Option<f64>; 3], bool) {
        let memberships = self
            .memberships
            .lock()
            .expect("account membership lock poisoned");
        let Some(members) = memberships.get(upstream) else {
            return ([None; 3], false);
        };
        let mut minimums = [None::<f64>; 3];
        let mut quota_expired = false;
        for (key, enabled) in members {
            if !enabled {
                continue;
            }
            let Some(health) = entries.get_mut(key) else {
                continue;
            };
            quota_expired |= expire_stale_quota(&mut health.quota, now);
            for (minimum, value) in minimums.iter_mut().zip([
                health.quota.utilization_5h,
                health.quota.utilization_7d,
                health.quota.utilization_7d_oi,
            ]) {
                let Some(value) = value.filter(|value| value.is_finite()) else {
                    continue;
                };
                let value = value.clamp(0.0, 1.0);
                *minimum = Some(minimum.map_or(value, |current| current.min(value)));
            }
        }
        (minimums, quota_expired)
    }

    fn pool_utilization_for_readonly(
        &self,
        upstream: &str,
        entries: &HashMap<AccountKey, AccountHealth>,
        now: u64,
    ) -> [Option<f64>; 3] {
        let memberships = self
            .memberships
            .lock()
            .expect("account membership lock poisoned");
        let Some(members) = memberships.get(upstream) else {
            return [None; 3];
        };
        let mut minimums = [None::<f64>; 3];
        for (key, enabled) in members {
            if !enabled {
                continue;
            }
            let Some(health) = entries.get(key) else {
                continue;
            };
            let mut quota = health.quota.clone();
            expire_stale_quota(&mut quota, now);
            for (minimum, value) in minimums.iter_mut().zip([
                quota.utilization_5h,
                quota.utilization_7d,
                quota.utilization_7d_oi,
            ]) {
                let Some(value) = value.filter(|value| value.is_finite()) else {
                    continue;
                };
                let value = value.clamp(0.0, 1.0);
                *minimum = Some(minimum.map_or(value, |current| current.min(value)));
            }
        }
        minimums
    }

    /// Per-upstream, per-window pool headroom in seconds at `now`, computed
    /// from live state at call time. Only finite values are returned.
    pub(crate) fn pool_headroom_seconds(&self, now: u64) -> Vec<(String, &'static str, f64)> {
        let threshold = f64::from_bits(self.hard_threshold.0.load(Ordering::Relaxed));
        let entries = self.entries.lock().expect("account health lock poisoned");
        let memberships = self
            .memberships
            .lock()
            .expect("account membership lock poisoned");
        let mut series = Vec::new();
        for (upstream, members) in memberships.iter() {
            let mut best: [Option<f64>; 3] = [None; 3];
            for (key, enabled) in members {
                if !enabled {
                    continue;
                }
                let Some(health) = entries.get(key) else {
                    continue;
                };
                if health.paused_providers.contains(upstream) {
                    continue;
                }
                let quota = &health.quota;
                let windows = [
                    (
                        quota.utilization_5h,
                        quota.reset_5h,
                        quota.observed_at_5h,
                        WINDOW_5H_SECS,
                    ),
                    (
                        quota.utilization_7d,
                        quota.reset_7d,
                        quota.observed_at_7d,
                        WINDOW_7D_SECS,
                    ),
                    (
                        quota.utilization_7d_oi,
                        quota.reset_7d_oi,
                        quota.observed_at_7d_oi,
                        WINDOW_7D_SECS,
                    ),
                ];
                for (best, (utilization, reset, observed_at, len)) in best.iter_mut().zip(windows) {
                    let Some(value) = account_window_headroom(
                        utilization,
                        reset,
                        observed_at,
                        len,
                        threshold,
                        now,
                    ) else {
                        continue;
                    };
                    *best = Some(best.map_or(value, |current| current.max(value)));
                }
            }
            for (window, value) in ["5h", "7d", "7d_oi"].into_iter().zip(best) {
                if let Some(value) = value.filter(|value| value.is_finite()) {
                    series.push((upstream.clone(), window, value));
                }
            }
        }
        series
    }

    fn cancel_reprobe_token(&self, key: &AccountKey, token: u64) {
        let mut entries = self.entries.lock().expect("account health lock poisoned");
        if let Some(health) = entries.get_mut(key) {
            if health.reprobe_reservation == Some(token) {
                health.reprobe_reservation = None;
            }
        }
    }

    /// Get the async mutex that serializes token refreshes for one account.
    ///
    /// The map's synchronous mutex is released before the returned lock can be
    /// awaited by the caller.
    pub fn refresh_lock(&self, provider: &str, account: &AccountConfig) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .refresh_locks
            .lock()
            .expect("account refresh-lock map poisoned");
        Arc::clone(
            locks
                .entry(account_key(provider, account))
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }
}

/// RAII admission slot handed out by [`AccountPool::try_admit`]. Dropping it
/// releases the identity's in-flight slot and refreshes the idle-reset clock.
/// Hold it across the whole upstream attempt it admitted — for a relayed
/// streaming response that means moving it into the response body stream
/// (see `adapters::with_admission`), so the slot stays occupied until the
/// stream finishes or the client disconnects, not just until upstream
/// returned headers.
#[derive(Debug)]
pub struct AdmissionGuard {
    pool: Arc<AccountPool>,
    key: AccountKey,
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut entries = self
            .pool
            .entries
            .lock()
            .expect("account health lock poisoned");
        if let Some(health) = entries.get_mut(&self.key) {
            health.in_flight = health.in_flight.saturating_sub(1);
            health.ramp_last_activity = Some(Instant::now());
        }
    }
}

/// Stable upstream identity used for pool health and candidate coalescing.
/// Claude stores `shuntAccountUuid` and Codex stores `chatgpt_account_id` in
/// [`AccountConfig::uuid`]; accounts without either remain distinct by name.
/// A blank (empty or all-whitespace) `uuid` is treated the same as a missing
/// one — otherwise every account configured with `uuid = ""` would coalesce
/// into a single shared identity instead of falling back to its own name.
pub(crate) fn account_identity(account: &AccountConfig) -> &str {
    match account.uuid.as_deref() {
        Some(uuid) if !uuid.trim().is_empty() => uuid,
        _ => &account.name,
    }
}

/// Whether `sibling` is another pool entry for the very same store account as
/// the one `key`/`account` describe — the fan-out predicate shared by
/// [`AccountPool::mark_needs_relogin`] and [`AccountPool::clear_needs_relogin`].
///
/// A store account activated by name in two `[[providers.*]]` tables gets a
/// **separate** health entry per table, because `resolve_pool_accounts` leaves
/// such an entry UUID-less (`inline_identity_key` returns `None` without a
/// `credentials` path) and [`account_key`] then keys it as `UpstreamInline`,
/// which carries the upstream name. One credential file, several keys. Marking
/// only the entry that happened to see the terminal failure leaves its siblings
/// reporting `available` and retrying the same dead credential — the loop this
/// mark exists to end.
///
/// The fan-out is deliberately narrow in two ways:
///
/// - Only an account that *is* the store account fans out. One carrying its own
///   `credentials` path or `token_env` merely shares a name with it and is a
///   different credential, so a failure on it says nothing about the store file.
/// - A sibling keyed as `Verified` is reached only when this account also
///   carries that uuid. A name-only entry has none, so it cannot reach a
///   uuid-keyed entry for the same store file — [`AccountKey`] keeps no name
///   there to match on. That residue is the pre-existing per-key behaviour, not
///   a regression, and the uuid-keyed entry still self-corrects on its own next
///   terminal failure.
fn backed_by_same_store_account(
    sibling: &AccountKey,
    key: &AccountKey,
    account: &AccountConfig,
) -> bool {
    if account.credentials.is_some() || account.token_env.is_some() {
        return false;
    }
    sibling.store_family == key.store_family
        && match &sibling.identity {
            AccountStateIdentity::Verified { id } => account
                .uuid
                .as_deref()
                .is_some_and(|uuid| !uuid.trim().is_empty() && uuid == id),
            AccountStateIdentity::StoreEntry { name }
            | AccountStateIdentity::UpstreamInline { name, .. } => *name == account.name,
        }
}

/// Drop every store-name verdict this served-or-authenticated account
/// disproves. Reproduces `backed_by_same_store_account` on purpose, in *both*
/// directions:
///
/// - Its narrowing: an account carrying its own `credentials` path or
///   `token_env` is a different credential that merely shares a name with the
///   store account, so serving on it proves nothing about the store file and
///   must not clear its verdict.
/// - Its width: the fan-out reaches a name-keyed sibling from a `Verified`
///   account through the *name*, so the purge has to strip on the name or the
///   uuid rather than on the key's own identity alone. Matching only
///   [`StoreAccountRef::matches`] would leave a verdict recorded with no uuid
///   (the credential file carried no `shuntAccountUuid` when the probe ran, or
///   the admin path's uuid read failed into `None`) standing forever once the
///   account is only ever reached through a uuid-keyed row — every name-keyed
///   row the pool has not selected would keep rendering "needs re-login" for an
///   account that is demonstrably serving.
fn purge_store_relogin(
    store_relogin: &mut HashSet<StoreAccountRef>,
    key: &AccountKey,
    account: &AccountConfig,
) {
    if account.credentials.is_some() || account.token_env.is_some() {
        return;
    }
    purge_store_relogin_ref(
        store_relogin,
        key.store_family,
        &account.name,
        account
            .uuid
            .as_deref()
            .filter(|uuid| !uuid.trim().is_empty()),
    );
}

/// Drop every store-name verdict the admin paths' own `(family, name, uuid)`
/// identifies, for the two clears that speak that language rather than
/// [`AccountKey`] ([`AccountPool::set_needs_relogin_for_store_account`]'s clear
/// arm and [`AccountPool::clear_grant_relogin_for_store_account`]).
///
/// Deliberately wider than removing the equal ref: the set side matches an
/// entry on the uuid **or** the name ([`StoreAccountRef::matches`]), so a clear
/// that demanded all three fields be equal would strip less than the set
/// accepts. A re-login under the same store name that signs a *different*
/// subscription in is exactly that case — the store file now reports a new
/// uuid, the recorded ref still carries the old one, and an equality-removal
/// would leave the fresh account condemned on every name-keyed row. A store
/// name is unique within its family (it *is* the credential file's name), so
/// matching on it cannot reach another account's verdict.
///
/// The `is_some` guard on the uuid arm is load-bearing: without it a caller
/// with no uuid would match every uuid-less ref in the family, whatever its
/// name.
fn purge_store_relogin_ref(
    store_relogin: &mut HashSet<StoreAccountRef>,
    store_family: StoreFamily,
    account_name: &str,
    account_uuid: Option<&str>,
) {
    store_relogin.retain(|marked| {
        !store_relogin_ref_matches(marked, store_family, account_name, account_uuid)
    });
}

/// Whether a recorded verdict condemns this account — the **accept** side, used
/// by the snapshot's side-table lookup.
///
/// Deliberately narrower than [`store_relogin_ref_matches`], because the two
/// sides fail in opposite directions. Over-stripping only drops a verdict the
/// account's next terminal failure re-establishes, so the clear is wide. Over-
/// accepting renders "needs re-login" against a credential the verdict is not
/// about, which nothing on that row can lift — so the accept side takes the uuid
/// as the stronger identity whenever *both* sides carry one, and falls back to
/// the store name only when at most one does:
///
/// - Both carry a uuid and they agree → the same credential.
/// - Both carry a uuid and they disagree → different credentials that merely
///   share a store name; the verdict does not travel.
/// - At most one carries a uuid → the name is all there is to go on, and within
///   a family it is unique (it *is* the credential file's name). This is the
///   reachable case: the probe records whatever `claude_store::account_uuid`
///   returned — `None` when the file carries no `shuntAccountUuid` and `None`
///   again when that read failed — while `AccountConfig::uuid` is a config key
///   an operator can set on the provider entry directly.
///
/// Every pair this accepts, [`store_relogin_ref_matches`] also strips, so the
/// clear stays at least as wide as the display.
fn store_relogin_ref_condemns(
    marked: &StoreAccountRef,
    store_family: StoreFamily,
    account_name: &str,
    account_uuid: Option<&str>,
) -> bool {
    marked.store_family == store_family
        && ((marked.uuid.is_some() && marked.uuid.as_deref() == account_uuid)
            || ((marked.uuid.is_none() || account_uuid.is_none()) && marked.name == account_name))
}

/// The single copy of the `(family, name-or-uuid)` predicate the store-account
/// clears speak — shared by [`purge_store_relogin_ref`] and
/// [`AccountPool::store_account_needs_relogin`]'s side-table read so the strip
/// and the read can never be narrower than the set that recorded the verdict.
fn store_relogin_ref_matches(
    marked: &StoreAccountRef,
    store_family: StoreFamily,
    account_name: &str,
    account_uuid: Option<&str>,
) -> bool {
    marked.store_family == store_family
        && (marked.name == account_name
            || (marked.uuid.is_some() && marked.uuid.as_deref() == account_uuid))
}

pub(crate) fn account_key(upstream: &str, account: &AccountConfig) -> AccountKey {
    let store_family = account.store_family.unwrap_or_else(|| {
        // Only a caller that bypassed `resolve_pool_accounts` (which always
        // stamps the family) lands here, so this is a defensive guess, not the
        // normal path. Case-insensitive so an upstream named e.g. `My-Codex`
        // still infers the ChatGPT store family instead of falling through to
        // Claude. Kimi is matched before the Claude fallback because it would
        // otherwise be keyed as a Claude account and could collide with a
        // real Claude account of the same name — note `kimi-code`, the
        // preset's own name, does *not* contain `codex`. An unstamped account on
        // the built-in xAI `grok` provider lands on Claude here; every xAI caller
        // goes through `resolve_pool_accounts`, which stamps `StoreFamily::Xai`.
        let lower = upstream.to_lowercase();
        if lower.contains("codex") || lower.contains("chatgpt") {
            StoreFamily::Chatgpt
        } else if lower.contains("kimi") {
            StoreFamily::Kimi
        } else {
            StoreFamily::Claude
        }
    });
    let identity = match account.uuid.as_deref().filter(|id| !id.trim().is_empty()) {
        Some(id) => AccountStateIdentity::Verified { id: id.to_string() },
        None if account.store_entry => AccountStateIdentity::StoreEntry {
            name: account.name.clone(),
        },
        None => AccountStateIdentity::UpstreamInline {
            upstream: upstream.to_string(),
            name: account.name.clone(),
        },
    };
    AccountKey {
        store_family,
        identity,
    }
}

/// Opaque provider-scoped reference for one resolved pool identity.
///
/// The admin API returns this value and accepts it back on mutations. It is
/// deliberately distinct from the display name because different credentials
/// may legitimately share one name.
pub(crate) fn account_ref(upstream: &str, account: &AccountConfig) -> String {
    let key = account_key(upstream, account);
    let encoded = serde_json::to_vec(&key).expect("account key is serializable");
    let mut hasher = Sha256::new();
    hasher.update(upstream.as_bytes());
    hasher.update([0]);
    hasher.update(encoded);
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(5 + digest.len() * 2);
    value.push_str("acct_");
    for byte in digest {
        value.push(HEX[(byte >> 4) as usize] as char);
        value.push(HEX[(byte & 0x0f) as usize] as char);
    }
    value
}

/// Collapse accounts sharing a stable upstream identity ([`account_identity`])
/// down to one representative per identity, keeping the enabled (or, among
/// equally-disabled duplicates, the lowest-priority) account as the
/// representative. Collision *warnings* are not emitted here: this runs on
/// every [`AccountPool::select_order`] call (the request hot path), so
/// logging here would re-warn per request. Configured-account collisions are
/// caught once at config load (`crate::config::identity_collisions`);
/// store-discovered collisions are caught once per store scan (see
/// `crate::auth::shared::scan_cached`), not here.
fn collapse_representatives(upstream: &str, accounts: &[AccountConfig]) -> Vec<usize> {
    let keys = accounts
        .iter()
        .map(|account| account_key(upstream, account))
        .collect::<Vec<_>>();
    collapse_keyed_representatives(accounts, &keys)
}

/// [`collapse_representatives`] over keys the caller already derived
/// (`keys[i]` is `accounts[i]`'s [`account_key`]).
fn collapse_keyed_representatives(accounts: &[AccountConfig], keys: &[AccountKey]) -> Vec<usize> {
    let mut slots = HashMap::<&AccountKey, usize>::with_capacity(accounts.len());
    let mut representatives: Vec<usize> = Vec::with_capacity(accounts.len());
    for (index, (account, identity)) in accounts.iter().zip(keys).enumerate() {
        if let Some(&slot) = slots.get(identity) {
            let current = &accounts[representatives[slot]];
            if (current.disabled && !account.disabled)
                || (current.disabled == account.disabled && account.priority < current.priority)
            {
                representatives[slot] = index;
            }
        } else {
            slots.insert(identity, representatives.len());
            representatives.push(index);
        }
    }
    representatives
}

/// Reorder identity representatives for one session by rendezvous
/// (highest-random-weight) hashing: each identity gets a [`session_score`],
/// and the session tries them from the highest score down, so the top one is
/// its first choice and the rest are its fallbacks in order.
///
/// A score depends only on the session and that one identity, so the ranking
/// survives restarts and config reordering, and a pool change moves only the
/// sessions it must. An added identity takes the sessions that now rank it
/// first, about 1/n of them, where a hash modulo the identity count re-homed
/// most sessions at once and cost each its prompt cache. A removed identity
/// releases only its own sessions, each to its next-ranked identity. The
/// identity is the `uuid`, or the name without one ([`account_identity`]), so
/// an alias scores the same as the account it aliases.
///
/// Two distinct identities can share one identity string: a `uuid` equal to
/// another account's name, or a store account and an inline one of the same
/// name. They tie for every session, so a tie is broken by a second score that
/// also hashes the kind of identity [`account_key`] keys them apart by. The
/// pair then splits sessions between them, and neither the configuration
/// order nor where an alias is inserted decides which one a session gets.
///
/// Selection ranks the same way from the hashes cached on each health entry
/// ([`IdentityHashes`]); this from-scratch ranking is the reference the tests
/// hold selection to.
#[cfg(test)]
fn rank_for_session(
    upstream: &str,
    session_id: &str,
    accounts: &[AccountConfig],
    representatives: &mut [usize],
) {
    let key = session_key(session_id);
    let mut scored = representatives
        .iter()
        .map(|&index| {
            (
                identity_score(key, account_identity(&accounts[index])),
                index,
            )
        })
        .collect::<Vec<_>>();
    let tie_score = |index: usize| {
        let kind = identity_kind(&account_key(upstream, &accounts[index]).identity);
        let identity = format!("{kind}\0{}", account_identity(&accounts[index]));
        identity_score(key, &identity)
    };
    scored.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| tie_score(right.1).cmp(&tie_score(left.1)))
    });
    for (slot, (_, index)) in representatives.iter_mut().zip(scored) {
        *slot = index;
    }
}

/// One identity's rendezvous score for one session, as `rank_for_session`
/// computes it: the first 8 bytes of `SHA-256(session_id)` (big-endian), XORed
/// with the 64-bit FNV-1a hash of the identity, through the SplitMix64
/// finalizer.
///
/// The session is hashed once per request and each identity only by the
/// cheap hash, so ranking a pool costs one SHA-256 however many accounts it
/// holds. Exposed for the integration test targets, which pick a session id
/// that lands on a given account; not a stability commitment.
#[doc(hidden)]
pub fn session_score(session_id: &str, identity: &str) -> u64 {
    identity_score(session_key(session_id), identity)
}

fn session_key(session_id: &str) -> u64 {
    session_key_from_hash(&hash_session_key(session_id))
}

/// [`session_key`] of a session whose SHA-256 the caller already has.
fn session_key_from_hash(hash: &session_binding::SessionHash) -> u64 {
    u64::from_be_bytes(hash[..8].try_into().expect("SHA-256 prefix is 8 bytes"))
}

fn identity_score(session_key: u64, identity: &str) -> u64 {
    mix(session_key ^ identity_hash(identity))
}

/// The 64-bit FNV-1a hash of an identity string: the half of a rendezvous
/// score that does not depend on the session, so it can be cached.
fn identity_hash(identity: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in identity.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The SplitMix64 finalizer.
fn mix(mut mixed: u64) -> u64 {
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

/// The kind `rank_for_session`'s tie score hashes with the identity.
fn identity_kind(identity: &AccountStateIdentity) -> &'static str {
    match identity {
        AccountStateIdentity::Verified { .. } => "verified",
        AccountStateIdentity::StoreEntry { .. } => "store",
        AccountStateIdentity::UpstreamInline { .. } => "inline",
    }
}

/// One health entry's session-independent rendezvous hashes, cached on the
/// entry by its first session selection so ranking a pool hashes no string
/// per request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdentityHashes {
    /// [`identity_hash`] of the identity ([`account_identity`]).
    identity: u64,
    /// [`identity_hash`] of `"{kind}\0{identity}"`, the tie score's input.
    tie: u64,
}

impl IdentityHashes {
    /// The hashes for `key`. Its identity string is the one
    /// [`account_identity`] returns for every account [`account_key`] maps
    /// to it: the verified id, or the name.
    fn of(key: &AccountKey) -> Self {
        let identity = match &key.identity {
            AccountStateIdentity::Verified { id } => id,
            AccountStateIdentity::StoreEntry { name }
            | AccountStateIdentity::UpstreamInline { name, .. } => name,
        };
        Self {
            identity: identity_hash(identity),
            tie: identity_hash(&format!("{}\0{identity}", identity_kind(&key.identity))),
        }
    }

    /// The `(score, tie score)` pair `rank_for_session` orders by, highest
    /// first, for the session whose [`session_key`] is `session_key`.
    fn score(self, session_key: u64) -> (u64, u64) {
        (
            mix(session_key ^ self.identity),
            mix(session_key ^ self.tie),
        )
    }
}

fn header_value<T: std::str::FromStr>(headers: &HeaderMap, name: &str) -> Option<T> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<T>().ok())
}

/// Records the header's value into `field` when present. Returns whether a
/// value was recorded, so callers can stamp a window's observation time only
/// when this call actually wrote something.
fn update_header<T: std::str::FromStr>(
    headers: &HeaderMap,
    name: &str,
    field: &mut Option<T>,
) -> bool {
    if let Some(parsed) = header_value(headers, name) {
        *field = Some(parsed);
        true
    } else {
        false
    }
}

/// String counterpart of [`update_header`]; same observed-write contract.
fn update_string_header(headers: &HeaderMap, name: &str, field: &mut Option<String>) -> bool {
    if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
        *field = Some(value.to_string());
        true
    } else {
        false
    }
}

/// Reset to store for a usage-API window: the poll's own `resets_at` wins
/// outright when present; otherwise the previously stored reset survives
/// only if it is still in the future. A past stored reset is cleared rather
/// than kept, because keeping it would let the next `expire_stale_quota`
/// sweep erase the utilization this same call just wrote, and the next poll
/// would write it again — an indefinite write/expire/rewrite cycle. Once
/// cleared, `observed_at_X` alone governs this window's expiry.
fn preserve_future_reset(stored: Option<u64>, polled: Option<u64>, now: u64) -> Option<u64> {
    polled.or_else(|| stored.filter(|&reset| reset > now))
}

/// Apply one Codex rate-limit window observation to an account's quota state.
/// Shared by [`AccountPool::note_codex_quota`] (response headers) and
/// [`AccountPool::note_codex_rate_limits`] (the websocket `codex.rate_limits`
/// event) so the two sources cannot drift. `utilization` is the backend's
/// 0-100 used-percent, already validated by the caller; `reset` is best-effort,
/// so a window without a fresh utilization only refreshes the reset.
fn apply_codex_window(
    quota: &mut QuotaState,
    window: CodexWindow,
    utilization: Option<f64>,
    reset: Option<u64>,
    now: u64,
) {
    match window {
        CodexWindow::FiveHour => {
            if let Some(utilization) = utilization {
                quota.utilization_5h = Some(utilization / 100.0);
                quota.observed_at_5h = Some(now);
                quota.reset_5h = preserve_future_reset(quota.reset_5h, reset, now);
            } else if let Some(reset) = reset {
                quota.reset_5h = Some(reset);
            }
        }
        CodexWindow::Weekly => {
            if let Some(utilization) = utilization {
                quota.utilization_7d = Some(utilization / 100.0);
                quota.observed_at_7d = Some(now);
                quota.reset_7d = preserve_future_reset(quota.reset_7d, reset, now);
            } else if let Some(reset) = reset {
                quota.reset_7d = Some(reset);
            }
        }
    }
}

/// `pub(crate)`: shared with `crate::auth::codex::usage`'s wham/usage parser —
/// see [`CodexWindow`].
pub(crate) fn codex_window_bucket(minutes: i64) -> Option<CodexWindow> {
    if within_five_percent(minutes, 300) {
        Some(CodexWindow::FiveHour)
    } else if within_five_percent(minutes, 10_080) {
        Some(CodexWindow::Weekly)
    } else {
        None
    }
}

fn within_five_percent(value: i64, expected: i64) -> bool {
    let Some(scaled) = value.checked_mul(100) else {
        return false;
    };
    scaled >= expected * 95 && scaled <= expected * 105
}

pub fn is_fable_model(model: Option<&str>) -> bool {
    model.is_some_and(|model| model.to_ascii_lowercase().contains("fable"))
}

/// The cooldown that governs selecting this account for a request: the
/// account-wide cooldown, plus the Fable-only one for Fable traffic, plus the
/// per-model one for `model_key` (the ASCII-lowercased upstream model). A
/// request must wait for every applicable cooldown, so the latest expiry
/// governs.
fn governing_cooldown(
    health: &AccountHealth,
    is_fable: bool,
    model_key: Option<&str>,
) -> Option<Instant> {
    let fable = is_fable.then_some(health.cooldown_until_fable).flatten();
    let model = model_key.and_then(|model| health.model_cooldowns.get(model).copied());
    [health.cooldown_until, fable, model]
        .into_iter()
        .flatten()
        .max()
}

/// Whether a shared quota window (5-hour or weekly) is used up, for the admin
/// view: rejected by the provider, or observed at 100%. The rejection test is
/// [`assess_quota`]'s for a non-Fable request, so a stale aggregate `status`
/// counts only when no per-window status has been recorded, and an isolated
/// `7d_oi` rejection (Fable-only) does not count: other models are still served.
fn shared_window_exhausted(quota: &QuotaState) -> bool {
    let has_window_status =
        quota.status_5h.is_some() || quota.status_7d.is_some() || quota.status_7d_oi.is_some();
    let rejected = quota.status_5h.as_deref() == Some("rejected")
        || quota.status_7d.as_deref() == Some("rejected")
        || (!has_window_status && quota.status.as_deref() == Some("rejected"));
    let used_up = |utilization: Option<f64>| utilization.is_some_and(|value| value >= 1.0);
    rejected || used_up(quota.utilization_5h) || used_up(quota.utilization_7d)
}

fn governing_weekly_reset(quota: &QuotaState, is_fable: bool) -> Option<u64> {
    if is_fable && quota.utilization_7d_oi.is_some() {
        quota.reset_7d_oi
    } else {
        quota.reset_7d
    }
}

/// Resolve the soft threshold for one quota window:
/// account `threshold_X` → account `threshold` → pool `default_threshold_X` →
/// pool `default_threshold` → hard threshold. The hard backstop caps the
/// result so a soft threshold can never exceed it.
fn resolved_threshold(
    window: QuotaWindow,
    account: &AccountConfig,
    pool: Option<&PoolConfig>,
) -> f64 {
    let hard = pool.map_or(SWITCH_THRESHOLD, |pool| pool.hard_threshold);
    let account_window = match window {
        QuotaWindow::FiveHour => account.threshold_5h,
        QuotaWindow::Weekly => account.threshold_7d,
        QuotaWindow::Fable => account.threshold_fable,
    };
    let pool_default = pool.and_then(|pool| {
        let per_window = match window {
            QuotaWindow::FiveHour => pool.default_threshold_5h,
            QuotaWindow::Weekly => pool.default_threshold_7d,
            QuotaWindow::Fable => pool.default_threshold_fable,
        };
        per_window.or(pool.default_threshold)
    });
    account_window
        .or(account.threshold)
        .or(pool_default)
        .unwrap_or(hard)
        .min(hard)
}

/// Resolve the hard utilization cap for one quota window:
/// account `max_utilization_X` -> account `max_utilization` -> pool
/// `default_max_utilization_X` -> pool `default_max_utilization` -> no cap.
/// Unlike [`resolved_threshold`] it works without a pool and is not clamped.
fn resolved_max_utilization(
    window: QuotaWindow,
    account: &AccountConfig,
    pool: Option<&PoolConfig>,
) -> Option<f64> {
    let account_window = match window {
        QuotaWindow::FiveHour => account.max_utilization_5h,
        QuotaWindow::Weekly => account.max_utilization_7d,
        QuotaWindow::Fable => account.max_utilization_fable,
    };
    let pool_default = pool.and_then(|pool| {
        let per_window = match window {
            QuotaWindow::FiveHour => pool.default_max_utilization_5h,
            QuotaWindow::Weekly => pool.default_max_utilization_7d,
            QuotaWindow::Fable => pool.default_max_utilization_fable,
        };
        per_window.or(pool.default_max_utilization)
    });
    account_window.or(account.max_utilization).or(pool_default)
}

/// The resolved hard cap of every window, `(5h, 7d, fable)`, for status
/// surfaces that report the configured value rather than a verdict.
fn resolved_caps(
    account: &AccountConfig,
    pool: Option<&PoolConfig>,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    (
        resolved_max_utilization(QuotaWindow::FiveHour, account, pool),
        resolved_max_utilization(QuotaWindow::Weekly, account, pool),
        resolved_max_utilization(QuotaWindow::Fable, account, pool),
    )
}

/// Why hard caps exclude an account (or a whole pool) from selection, for
/// callers that report cap exhaustion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CapExhaustion {
    /// Unix seconds at which the exclusion clears. For one account, every
    /// capping window has cleared: the max of each window's deadline (the
    /// earlier of its known reset and its observation lifetime end, matching
    /// `expire_stale_quota`), or `None` when any capping window has neither.
    /// For a pool, the earliest known such time among capped accounts.
    pub(crate) eligible_at: Option<u64>,
}

impl CapExhaustion {
    /// Whole seconds from now until `eligible_at`, at least 1, for a
    /// `retry-after` header; `None` when no eligibility time is known.
    pub(crate) fn retry_after_secs(&self) -> Option<u64> {
        self.eligible_at
            .map(|at| at.saturating_sub(unix_now()).max(1))
    }
}

/// Whether `utilization` (when observed) reaches the window's resolved cap. The
/// cap is resolved only for an observed window.
fn window_over_cap(
    window: QuotaWindow,
    utilization: Option<f64>,
    account: &AccountConfig,
    pool: Option<&PoolConfig>,
) -> bool {
    utilization.is_some_and(|utilization| {
        resolved_max_utilization(window, account, pool).is_some_and(|cap| utilization >= cap)
    })
}

/// Which hard caps exclude an account, split by scope: `(shared, fable)` where
/// `shared` is a 5h/7d cap (every request) and `fable` the `7d_oi` cap (Fable
/// requests only). Unlike [`cap_exclusion`], the Fable verdict is independent of
/// the request, for status surfaces that report both.
fn cap_flags(
    quota: &QuotaState,
    account: &AccountConfig,
    pool: Option<&PoolConfig>,
) -> (bool, bool) {
    let shared = window_over_cap(QuotaWindow::FiveHour, quota.utilization_5h, account, pool)
        || window_over_cap(QuotaWindow::Weekly, quota.utilization_7d, account, pool);
    let fable = window_over_cap(QuotaWindow::Fable, quota.utilization_7d_oi, account, pool);
    (shared, fable)
}

/// Hard-cap verdict for one account. 5h and 7d are checked for every request
/// and `7d_oi` additionally for Fable requests; a window counts only when its
/// utilization was observed, and caps at `utilization >= cap`.
pub(crate) fn cap_exclusion(
    quota: &QuotaState,
    account: &AccountConfig,
    is_fable: bool,
    pool: Option<&PoolConfig>,
) -> Option<CapExhaustion> {
    let windows = [
        (
            QuotaWindow::FiveHour,
            quota.utilization_5h,
            quota.reset_5h,
            quota.observed_at_5h,
            WINDOW_5H_SECS,
        ),
        (
            QuotaWindow::Weekly,
            quota.utilization_7d,
            quota.reset_7d,
            quota.observed_at_7d,
            WINDOW_7D_SECS,
        ),
        (
            QuotaWindow::Fable,
            quota.utilization_7d_oi,
            quota.reset_7d_oi,
            quota.observed_at_7d_oi,
            WINDOW_7D_SECS,
        ),
    ];
    let mut capped = false;
    let mut eligible_at = Some(0u64);
    for (window, utilization, reset, observed_at, len) in windows {
        if !is_fable && matches!(window, QuotaWindow::Fable) {
            continue;
        }
        if window_over_cap(window, utilization, account, pool) {
            capped = true;
            let deadline = [reset, observed_at.map(|at| at.saturating_add(len))]
                .into_iter()
                .flatten()
                .min();
            eligible_at = eligible_at.zip(deadline).map(|(a, b)| a.max(b));
        }
    }
    capped.then_some(CapExhaustion { eligible_at })
}

/// Per-account quota verdict across the windows that govern the request's
/// model: the 5h window always, plus the fable `7d_oi` bucket when the model
/// is fable and that bucket has been observed, otherwise the shared `7d`
/// bucket (the same governing choice as [`governing_weekly_reset`]).
#[derive(Debug, Clone)]
struct QuotaAssessment {
    /// Past a soft threshold, upstream-rejected, or (with burn-rate avoidance
    /// on) projected to exhaust a window before it resets.
    near: bool,
    /// Past the hard backstop; always sorts last among available accounts.
    over_hard: bool,
    /// Upstream-rejected for a governing window. Part of `near`, but unlike a
    /// soft threshold it moves a bound session at once (AC-008).
    rejected: bool,
    /// Minimum burn-rate headroom in seconds across the governing windows
    /// (see [`window_headroom`]); +∞ when nothing suggests pressure.
    headroom: f64,
}

impl QuotaAssessment {
    /// Near for a reason no debounce applies to: rejected or hard-over.
    fn immediate(&self) -> bool {
        self.rejected || self.over_hard
    }

    /// Near only through a soft threshold or projected burn.
    fn soft_near(&self) -> bool {
        self.near && !self.immediate()
    }
}

fn assess_quota(
    quota: &QuotaState,
    account: &AccountConfig,
    is_fable: bool,
    pool: Option<&PoolConfig>,
    now: u64,
) -> QuotaAssessment {
    let hard = pool.map_or(SWITCH_THRESHOLD, |pool| pool.hard_threshold);
    let burn_avoid = pool.is_some_and(|pool| pool.burn_rate_avoidance);
    let weekly = if is_fable && quota.utilization_7d_oi.is_some() {
        (
            quota.utilization_7d_oi,
            quota.reset_7d_oi,
            QuotaWindow::Fable,
        )
    } else {
        (quota.utilization_7d, quota.reset_7d, QuotaWindow::Weekly)
    };
    let has_window_status =
        quota.status_5h.is_some() || quota.status_7d.is_some() || quota.status_7d_oi.is_some();
    // Rejection statuses arrive independently of utilization, so they cannot use
    // the utilization-presence gate that selects the threshold/headroom window.
    // A shared weekly rejection also blocks Fable requests; only an isolated
    // `7d_oi` rejection is Fable-specific.
    let weekly_rejected = quota.status_7d.as_deref() == Some("rejected")
        || (is_fable && quota.status_7d_oi.as_deref() == Some("rejected"));
    let rejected = quota.status_5h.as_deref() == Some("rejected")
        || weekly_rejected
        || (!has_window_status && quota.status.as_deref() == Some("rejected"));
    let mut assessment = QuotaAssessment {
        near: rejected,
        over_hard: false,
        rejected,
        // An upstream rejection is zero headroom by definition, whatever the
        // utilization numbers said.
        headroom: if rejected {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        },
    };

    let windows = [
        (
            quota.utilization_5h,
            quota.reset_5h,
            WINDOW_5H_SECS,
            QuotaWindow::FiveHour,
        ),
        (weekly.0, weekly.1, WINDOW_7D_SECS, weekly.2),
    ];
    for (utilization, reset, window_len, window) in windows {
        let Some(utilization) = utilization else {
            continue;
        };
        let threshold = resolved_threshold(window, account, pool);
        if utilization >= threshold {
            assessment.near = true;
        }
        if utilization >= hard {
            assessment.over_hard = true;
        }
        let headroom = window_headroom(utilization, reset, window_len, threshold, now);
        if burn_avoid && headroom < 0.0 {
            assessment.near = true;
        }
        assessment.headroom = assessment.headroom.min(headroom);
    }
    assessment
}

/// Projected margin, in seconds, for one quota window: the time until
/// utilization reaches the soft threshold at the observed average burn speed,
/// minus the time until the window resets. Positive means the account
/// survives to its reset at the current pace; negative means it is burning
/// too fast. Missing data means "no evidence of pressure" (+∞), so
/// unobserved accounts keep sorting first, and a window already at or past
/// its threshold is −∞.
fn window_headroom(
    utilization: f64,
    reset: Option<u64>,
    window_len: u64,
    threshold: f64,
    now: u64,
) -> f64 {
    let budget_left = threshold - utilization;
    if budget_left <= 0.0 {
        return f64::NEG_INFINITY;
    }
    if utilization <= 0.0 {
        return f64::INFINITY;
    }
    let Some(reset) = reset else {
        return f64::INFINITY;
    };
    // The headers carry only the reset instant, so the window start is derived
    // from the hardcoded window length; elapsed is clamped away from zero so a
    // window that just opened never divides by zero. `now` is clamped into
    // [window_start, reset] first so a desynced local clock cannot push elapsed
    // or time_to_reset outside the physically valid [0, window_len] range.
    let window_start = reset.saturating_sub(window_len);
    let now_clamped = now.clamp(window_start, reset);
    let elapsed = now_clamped
        .saturating_sub(window_start)
        .clamp(1, window_len) as f64;
    let burn_speed = utilization / elapsed;
    let time_to_exhaust = budget_left / burn_speed;
    let time_to_reset = reset.saturating_sub(now_clamped) as f64;
    time_to_exhaust - time_to_reset
}

/// One account's headroom for one window at `now`. +∞ when it has no live
/// utilization (absent, or past the same reset/observation cap that
/// `expire_stale_quota` applies); an account at or over `threshold`
/// reports the negative time until its window recovers, or `None` (skip)
/// when it has no recovery time.
fn account_window_headroom(
    utilization: Option<f64>,
    reset: Option<u64>,
    observed_at: Option<u64>,
    window_len: u64,
    threshold: f64,
    now: u64,
) -> Option<f64> {
    let Some(utilization) = utilization.filter(|value| value.is_finite()) else {
        return Some(f64::INFINITY);
    };
    let expiry = [reset, observed_at.map(|at| at.saturating_add(window_len))]
        .into_iter()
        .flatten()
        .min();
    if expiry.is_some_and(|expiry| expiry <= now) {
        return Some(f64::INFINITY);
    }
    let headroom = window_headroom(
        utilization.clamp(0.0, 1.0),
        reset,
        window_len,
        threshold,
        now,
    );
    if headroom != f64::NEG_INFINITY {
        return Some(headroom);
    }
    expiry.map(|expiry| -(expiry.saturating_sub(now) as f64))
}

pub(crate) fn unix_now_secs() -> u64 {
    unix_now()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Seconds since the Unix epoch at `lasts` from now, for the `*_until_epoch_secs`
/// log fields. A clock before the epoch reads as 0.
pub(crate) fn epoch_secs_after(lasts: Duration) -> u64 {
    (SystemTime::now() + lasts)
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn record_pool_utilization(provider: &str, utilization: [Option<f64>; 3]) {
    for (window, value) in ["5h", "7d", "7d_oi"].into_iter().zip(utilization) {
        crate::metrics::record_pool_utilization(provider, window, value);
    }
}

/// Clears each signal once its own reset or timestamp lifetime expires. A
/// stamped aggregate is cleared at its captured reset or at its own
/// unconditional cap, whichever comes first. A reset-less signal cannot
/// outlive its window length.
fn expire_stale_quota(quota: &mut QuotaState, now: u64) -> bool {
    let mut expired = false;
    let reset_expired = |reset: Option<u64>| reset.is_some_and(|reset| reset <= now);
    let observation_cap_expired =
        |observed: Option<u64>, len: u64| observed.is_some_and(|at| at.saturating_add(len) <= now);
    if reset_expired(quota.reset_5h) {
        let had_signal = quota.utilization_5h.is_some()
            || quota.reset_5h.is_some()
            || quota.observed_at_5h.is_some();
        quota.utilization_5h = None;
        quota.reset_5h = None;
        quota.observed_at_5h = None;
        expired |= had_signal;
    } else if observation_cap_expired(quota.observed_at_5h, WINDOW_5H_SECS) {
        let had_signal = quota.utilization_5h.is_some() || quota.observed_at_5h.is_some();
        quota.utilization_5h = None;
        quota.observed_at_5h = None;
        expired |= had_signal;
    }
    if reset_expired(quota.reset_at_status_5h)
        || observation_cap_expired(quota.observed_at_status_5h, WINDOW_5H_SECS)
    {
        let had_signal = quota.status_5h.is_some()
            || quota.reset_at_status_5h.is_some()
            || quota.observed_at_status_5h.is_some();
        quota.status_5h = None;
        quota.reset_at_status_5h = None;
        quota.observed_at_status_5h = None;
        expired |= had_signal;
    }
    if reset_expired(quota.reset_7d) {
        let had_signal = quota.utilization_7d.is_some()
            || quota.reset_7d.is_some()
            || quota.observed_at_7d.is_some();
        quota.utilization_7d = None;
        quota.reset_7d = None;
        quota.observed_at_7d = None;
        expired |= had_signal;
    } else if observation_cap_expired(quota.observed_at_7d, WINDOW_7D_SECS) {
        let had_signal = quota.utilization_7d.is_some() || quota.observed_at_7d.is_some();
        quota.utilization_7d = None;
        quota.observed_at_7d = None;
        expired |= had_signal;
    }
    if reset_expired(quota.reset_at_status_7d)
        || observation_cap_expired(quota.observed_at_status_7d, WINDOW_7D_SECS)
    {
        let had_signal = quota.status_7d.is_some()
            || quota.reset_at_status_7d.is_some()
            || quota.observed_at_status_7d.is_some();
        quota.status_7d = None;
        quota.reset_at_status_7d = None;
        quota.observed_at_status_7d = None;
        expired |= had_signal;
    }
    if reset_expired(quota.reset_7d_oi) {
        let had_signal = quota.utilization_7d_oi.is_some()
            || quota.reset_7d_oi.is_some()
            || quota.observed_at_7d_oi.is_some();
        quota.utilization_7d_oi = None;
        quota.reset_7d_oi = None;
        quota.observed_at_7d_oi = None;
        expired |= had_signal;
    } else if observation_cap_expired(quota.observed_at_7d_oi, WINDOW_7D_SECS) {
        let had_signal = quota.utilization_7d_oi.is_some() || quota.observed_at_7d_oi.is_some();
        quota.utilization_7d_oi = None;
        quota.observed_at_7d_oi = None;
        expired |= had_signal;
    }
    if reset_expired(quota.reset_at_status_7d_oi)
        || observation_cap_expired(quota.observed_at_status_7d_oi, WINDOW_7D_SECS)
    {
        let had_signal = quota.status_7d_oi.is_some()
            || quota.reset_at_status_7d_oi.is_some()
            || quota.observed_at_status_7d_oi.is_some();
        quota.status_7d_oi = None;
        quota.reset_at_status_7d_oi = None;
        quota.observed_at_status_7d_oi = None;
        expired |= had_signal;
    }
    // Legacy aggregate statuses have no independent observation time, so any
    // expired window remains their only expiry signal. Stamped aggregates are
    // governed solely by their captured reset and the unconditional cap below,
    // so they survive an unrelated window expiry here.
    if expired && quota.observed_at_status.is_none() {
        let had_signal = quota.status.is_some()
            || quota.observed_at_status.is_some()
            || quota.reset_at_status.is_some();
        quota.status = None;
        quota.observed_at_status = None;
        quota.reset_at_status = None;
        expired |= had_signal;
    }
    // Unconditional aggregate cap, independent of the per-window sweep above.
    // `assess_quota`'s `has_window_status` fallback reads the aggregate
    // `status` only when no per-window status is present, so an
    // aggregate-only rejection needs its own lifetime bound regardless of
    // whether a window signal is still alive. Without this, a window kept
    // fresh by something that never touches `status` (e.g. a usage poller)
    // would leave a stale aggregate rejection with no expiry path at all —
    // the poller writes utilization/reset every cycle, so the per-window
    // sweep above never fires, and `status` would never clear on its own.
    // The reset captured from `anthropic-ratelimit-unified-reset` ends the
    // status earlier: without it, a reset-less aggregate rejection on an
    // account that gets no traffic and no usage poll (a Claude setup token)
    // would keep that account deprioritized for the whole cap.
    if reset_expired(quota.reset_at_status)
        || observation_cap_expired(quota.observed_at_status, WINDOW_7D_SECS)
    {
        let had_signal = quota.status.is_some()
            || quota.observed_at_status.is_some()
            || quota.reset_at_status.is_some();
        quota.status = None;
        quota.observed_at_status = None;
        quota.reset_at_status = None;
        expired |= had_signal;
    }
    expired
}

/// Stamps a restored signal that has no observation time with boot time. This
/// is only a warm-start fallback; v2's aggregate migration runs first so an
/// encoded reset deadline is not replaced, and normal v3 import never copies
/// utilization freshness or reset metadata into a status field.
fn stamp_missing_observation(quota: &mut QuotaState, now: u64) -> bool {
    let mut corrected = false;
    if quota.utilization_5h.is_some() && quota.observed_at_5h.is_none() {
        quota.observed_at_5h = Some(now);
        corrected = true;
    }
    if quota.utilization_7d.is_some() && quota.observed_at_7d.is_none() {
        quota.observed_at_7d = Some(now);
        corrected = true;
    }
    if quota.utilization_7d_oi.is_some() && quota.observed_at_7d_oi.is_none() {
        quota.observed_at_7d_oi = Some(now);
        corrected = true;
    }
    if quota.status_5h.is_some() && quota.observed_at_status_5h.is_none() {
        quota.observed_at_status_5h = Some(now);
        corrected = true;
    }
    if quota.status_7d.is_some() && quota.observed_at_status_7d.is_none() {
        quota.observed_at_status_7d = Some(now);
        corrected = true;
    }
    if quota.status_7d_oi.is_some() && quota.observed_at_status_7d_oi.is_none() {
        quota.observed_at_status_7d_oi = Some(now);
        corrected = true;
    }
    if quota.status.is_some() && quota.observed_at_status.is_none() {
        quota.observed_at_status = Some(now);
        corrected = true;
    }
    corrected
}

/// Migrate v2's combined per-window timestamp into independent status
/// timestamps. A per-window status that survived the pre-backfill expiry
/// sweep captures the reset that was current when the old state was written;
/// an unstamped aggregate status instead synthesizes a stamp that encodes the
/// earliest reset across all windows. The synthesized value preserves the old
/// reset-driven deadline across the v3 rewrite and later reset-only or usage
/// updates. Normal v3 import must preserve that value and never repeat either
/// inference merely because reset metadata is present.
fn migrate_legacy_status_timestamps(quota: &mut QuotaState, now: u64) -> bool {
    let mut corrected = false;
    for (status, observed_utilization, observed_status, captured_reset, shared_reset) in [
        (
            &quota.status_5h,
            &mut quota.observed_at_5h,
            &mut quota.observed_at_status_5h,
            &mut quota.reset_at_status_5h,
            &quota.reset_5h,
        ),
        (
            &quota.status_7d,
            &mut quota.observed_at_7d,
            &mut quota.observed_at_status_7d,
            &mut quota.reset_at_status_7d,
            &quota.reset_7d,
        ),
        (
            &quota.status_7d_oi,
            &mut quota.observed_at_7d_oi,
            &mut quota.observed_at_status_7d_oi,
            &mut quota.reset_at_status_7d_oi,
            &quota.reset_7d_oi,
        ),
    ] {
        if status.is_some() && observed_status.is_none() {
            *observed_status = observed_utilization.or(Some(now));
            *captured_reset = *shared_reset;
            corrected = true;
        }
    }
    if quota.status.is_some() && quota.observed_at_status.is_none() {
        let earliest_reset = [quota.reset_5h, quota.reset_7d, quota.reset_7d_oi]
            .into_iter()
            .flatten()
            .min();
        quota.observed_at_status = Some(
            earliest_reset
                .map(|reset| reset.saturating_sub(WINDOW_7D_SECS).min(now))
                .unwrap_or(now),
        );
        corrected = true;
    }
    corrected
}

/// Remove observation metadata whose owned signal is absent. This keeps the
/// persisted representation honest and prevents metadata-only records from
/// being treated as warm state after a restart.
fn normalize_signal_metadata(quota: &mut QuotaState) -> bool {
    let mut corrected = false;
    if quota.utilization_5h.is_none() && quota.observed_at_5h.take().is_some() {
        corrected = true;
    }
    if quota.utilization_7d.is_none() && quota.observed_at_7d.take().is_some() {
        corrected = true;
    }
    if quota.utilization_7d_oi.is_none() && quota.observed_at_7d_oi.take().is_some() {
        corrected = true;
    }
    if quota.status_5h.is_none() {
        corrected |= quota.observed_at_status_5h.take().is_some();
        corrected |= quota.reset_at_status_5h.take().is_some();
    }
    if quota.status_7d.is_none() {
        corrected |= quota.observed_at_status_7d.take().is_some();
        corrected |= quota.reset_at_status_7d.take().is_some();
    }
    if quota.status_7d_oi.is_none() {
        corrected |= quota.observed_at_status_7d_oi.take().is_some();
        corrected |= quota.reset_at_status_7d_oi.take().is_some();
    }
    if quota.status.is_none() {
        corrected |= quota.observed_at_status.take().is_some();
        corrected |= quota.reset_at_status.take().is_some();
    }
    corrected
}

fn clamp_future_observation(observed_at: &mut Option<u64>, now: u64) -> bool {
    if observed_at.is_some_and(|at| at > now) {
        *observed_at = Some(now);
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownScope {
    Account,
    Fable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailoverAction {
    Relay,
    Rotate,
    PauseSame,
    RefreshRetry,
}

const QUOTA_STATUS_HEADERS: [&str; 3] = [
    "anthropic-ratelimit-unified-5h-status",
    "anthropic-ratelimit-unified-7d-status",
    "anthropic-ratelimit-unified-7d_oi-status",
];

/// True when only the Fable weekly quota status rejects the response. A 5-hour
/// or shared-weekly rejection makes the failure account-wide instead.
pub fn is_fable_scoped_rejection(headers: &HeaderMap) -> bool {
    let rejected = |name: &str| headers.get(name).is_some_and(|value| value == "rejected");
    rejected(QUOTA_STATUS_HEADERS[2])
        && !rejected(QUOTA_STATUS_HEADERS[0])
        && !rejected(QUOTA_STATUS_HEADERS[1])
}

/// Low-cardinality pool-rotation reason for an upstream response that moves off
/// an account. A quota-rejected Anthropic 429 is distinguished from ordinary
/// throttling; 5xx and 401 retain their operational categories. A Kimi 402
/// (inactive subscription membership, routed here via `classify_kimi`) gets
/// its own `"membership"` label instead of falling into `"other"`, since it
/// is a distinct, persistent, account-level failure mode worth tracking
/// separately from transient ones.
pub fn rotation_reason(status: StatusCode, headers: &HeaderMap) -> &'static str {
    if status == StatusCode::TOO_MANY_REQUESTS {
        if QUOTA_STATUS_HEADERS
            .iter()
            .any(|name| headers.get(*name).is_some_and(|value| value == "rejected"))
        {
            "quota"
        } else {
            "rate_limit"
        }
    } else if status == StatusCode::UNAUTHORIZED {
        "auth"
    } else if status == StatusCode::PAYMENT_REQUIRED {
        "membership"
    } else if status.is_server_error() {
        "server_error"
    } else {
        "other"
    }
}

pub fn classify(status: StatusCode, headers: &HeaderMap) -> FailoverAction {
    if status.is_success() {
        return FailoverAction::Relay;
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        if QUOTA_STATUS_HEADERS
            .iter()
            .any(|name| headers.get(*name).is_some_and(|value| value == "rejected"))
        {
            return FailoverAction::Rotate;
        }
        return FailoverAction::PauseSame;
    }
    if status == StatusCode::UNAUTHORIZED {
        return FailoverAction::RefreshRetry;
    }
    if status.is_server_error() {
        return FailoverAction::Rotate;
    }
    FailoverAction::Relay
}

/// Classify a Kimi Code OAuth upstream response for account-pool failover.
/// Takes the same `(status, headers)` shape as [`classify`], with one added
/// case: `402 Payment Required` rotates instead of relaying. A Kimi account
/// whose subscription membership is inactive returns 402 on *every*
/// inference request — measured against a live account on 2026-08-18 — so
/// it is an account-specific, persistent failure, not a transient one a
/// client retry could work around. Left under `classify`'s generic `Relay`
/// fallthrough, it would both surface the 402 straight to the client instead
/// of trying the next account, and clear the account's cooldown via
/// `mark_healthy` (which treats any answered request as healthy), so a
/// permanently dead account would keep getting reselected.
pub fn classify_kimi(status: StatusCode, headers: &HeaderMap) -> FailoverAction {
    if status == StatusCode::PAYMENT_REQUIRED {
        return FailoverAction::Rotate;
    }
    classify(status, headers)
}

/// Classify a Codex/ChatGPT upstream response for account-pool failover.
/// Takes the same `(status, headers)` shape as [`classify`] so both adapters
/// share one call site. Codex quota/rejection headers are display-only: every
/// 429 still rotates rather than pausing the same account.
///
/// Every other 4xx relays here, including a 400. The Responses pool reads the
/// body of a 400 separately and rotates on the one per-account 400 it knows,
/// the model entitlement refusal — see [`is_codex_model_unsupported`].
pub fn classify_codex(status: StatusCode, _headers: &HeaderMap) -> FailoverAction {
    if status.is_success() {
        return FailoverAction::Relay;
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return FailoverAction::Rotate;
    }
    if status == StatusCode::UNAUTHORIZED {
        return FailoverAction::RefreshRetry;
    }
    if status.is_server_error() {
        return FailoverAction::Rotate;
    }
    FailoverAction::Relay
}

/// Classify an xAI subscription OAuth (Grok CLI proxy) upstream response for
/// account-pool failover. Takes the same `(status, headers)` shape as
/// [`classify_codex`], which it extends: 401 and 402 rotate too.
///
/// - 401: like the Kimi pool, a rejected bearer cools down and rotates instead
///   of a same-account refresh retry. The pool also marks the account's file
///   for a forced refresh (`auth::force_xai_refresh`), so its next use after
///   the cooldown refreshes rather than resending the rejected token until its
///   JWT `exp`.
/// - 402: a payment/entitlement refusal is account-specific and persistent,
///   the Kimi membership case ([`classify_kimi`]).
/// - 403 relays, as in every other classifier. xAI's documented tier gate
///   surfaces at token refresh, where a failed credential resolution already
///   cools the account down and rotates; an inference 403 can be a
///   content-policy refusal, and re-sending it to every pool account could
///   get all of them flagged.
///
/// Never returns `RefreshRetry` or `PauseSame`.
pub fn classify_xai(status: StatusCode, headers: &HeaderMap) -> FailoverAction {
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::PAYMENT_REQUIRED
    ) {
        return FailoverAction::Rotate;
    }
    classify_codex(status, headers)
}

/// How long a Codex pool account stays skipped for one model after the
/// upstream refused that model for it ([`is_codex_model_unsupported`]). The
/// refusal is a rollout/entitlement gate that flaps: on 2026-09-24 it lifted
/// within hours. A refusal is a fast 400, so re-probing the account for the
/// model hourly is cheap, and a shorter cooldown picks the model back up
/// sooner than CLIProxyAPI's 12h once the gate lifts.
pub const CODEX_MODEL_UNSUPPORTED_COOLDOWN: Duration = Duration::from_secs(60 * 60);

/// Most live per-model cooldowns one account holds. A real pool is refused a
/// handful of models at a time; the cap only matters when the inbound
/// passthrough is fed distinct unsupported model strings, and then a full map
/// records no new model until an entry expires.
const MAX_MODEL_COOLDOWNS: usize = 64;

/// Longest model string recorded as a per-model cooldown key. Real model ids
/// are far shorter; a longer client-supplied string is not stored.
const MAX_MODEL_COOLDOWN_KEY_BYTES: usize = 128;

/// Whether a Codex/ChatGPT upstream response is the per-account model
/// entitlement refusal: HTTP 400 whose message says the model "is not
/// supported", e.g. `{"detail":"The 'gpt-6-luna' model is not supported when
/// using Codex with a ChatGPT account."}`.
///
/// The backend gates a model per ChatGPT account during a rollout, and the
/// gate flaps over hours, so another pool account may well be entitled to the
/// same model. The pool therefore rotates on this 400 and cools only the
/// `(account, model)` pair ([`AccountPool::cooldown_model`]) instead of
/// relaying it the way [`classify_codex`] relays every other 400. The match
/// mirrors CLIProxyAPI's `isModelSupportErrorMessage` (its
/// `model_not_supported` cooldown): a case-insensitive "model is not
/// supported" — checked only in the JSON string fields `detail`,
/// `error.message`, and top-level `message`, never the raw body, so the text
/// echoed anywhere else (a prompt, an unrelated field) cannot trigger it.
///
/// Only HTTP responses are classified. On the websocket transport the refusal
/// arrives as an in-stream `error` event after the turn has committed, so it
/// is relayed without rotating, like any other in-stream error.
pub fn is_codex_model_unsupported(status: StatusCode, body: &[u8]) -> bool {
    if status != StatusCode::BAD_REQUEST {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    ["/detail", "/error/message", "/message"]
        .into_iter()
        .filter_map(|pointer| value.pointer(pointer)?.as_str())
        .any(|message| {
            message
                .to_ascii_lowercase()
                .contains("model is not supported")
        })
}

/// Classify an Antigravity (Code Assist) upstream response for account-pool
/// failover. The backend reports quota exhaustion as a plain 429
/// (`RESOURCE_EXHAUSTED` in the body, no Anthropic-style quota headers), so a
/// headerless 429 rotates rather than pausing the same account — the same
/// treatment `classify_codex` gives Codex's display-only headers.
pub fn classify_antigravity(status: StatusCode, headers: &HeaderMap) -> FailoverAction {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return FailoverAction::Rotate;
    }
    classify(status, headers)
}

/// Parse a `Retry-After` header. The value is returned unclamped: every caller
/// bounds it for its own purpose (account cooldowns clamp, retry policy compares
/// it against its budget), and a clamp here would hide an over-budget deadline.
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    retry_after_value(value)
}

/// Parse one bounded `Retry-After` value. Delta-seconds are rounded upward
/// to whole seconds so a fractional value can never cause an early retry, and
/// saturate at `u64::MAX` seconds; dates in the past retain their zero-delay
/// policy meaning.
fn retry_after_value(value: &str) -> Option<Duration> {
    if value.len() > 128 {
        return None;
    }
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    // RFC delta-seconds are decimal digits; accepting only this grammar avoids
    // f64's exponent and sign forms while still supporting provider decimals.
    if value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && value.bytes().filter(|&byte| byte == b'.').count() <= 1
        && !value.starts_with('.')
        && !value.ends_with('.')
    {
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        // `whole` is a non-empty digit run, so the only parse failure is
        // overflow — saturate instead of discarding a valid, very long delay.
        let seconds = whole.parse::<u64>().unwrap_or(u64::MAX);
        let has_fraction = fraction.bytes().any(|byte| byte != b'0');
        return Some(Duration::from_secs(
            seconds.saturating_add(u64::from(has_fraction)),
        ));
    }

    let deadline = httpdate::parse_http_date(value).ok()?;
    let wait = deadline
        .duration_since(SystemTime::now())
        .unwrap_or(Duration::ZERO);
    Some(wait)
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, sync::Arc};

    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

    use super::*;

    fn account(name: &str) -> AccountConfig {
        AccountConfig {
            name: name.to_string(),
            ..Default::default()
        }
    }

    fn account_with_uuid(name: &str, uuid: &str) -> AccountConfig {
        AccountConfig {
            name: name.to_string(),
            uuid: Some(uuid.to_string()),
            ..Default::default()
        }
    }

    fn accounts() -> Vec<AccountConfig> {
        ["a", "b", "c", "d"].into_iter().map(account).collect()
    }

    /// The order `session` ranks `accounts` in before quota and health
    /// reorder it: its sticky account first, then its fallbacks.
    fn session_ranking(session: &str, accounts: &[AccountConfig]) -> Vec<usize> {
        let mut ranked = collapse_representatives("anthropic", accounts);
        rank_for_session("anthropic", session, accounts, &mut ranked);
        ranked
    }

    /// The first `session-{n}` whose sticky account is `accounts[sticky]`.
    fn session_sticky_to(sticky: usize, accounts: &[AccountConfig]) -> String {
        (0..1000)
            .map(|candidate| format!("session-{candidate}"))
            .find(|session| session_ranking(session, accounts)[0] == sticky)
            .expect("a session id should rank the requested account first")
    }

    /// Record a 5-hour utilization whose window resets `reset_in` seconds
    /// from now. At equal utilization, the sooner reset means more of the
    /// window has already elapsed, a slower observed pace, and so the larger
    /// burn-rate headroom.
    fn note_5h(pool: &AccountPool, account: &AccountConfig, utilization: &str, reset_in: u64) {
        pool.note_quota(
            "anthropic",
            account,
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    utilization.to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (unix_now() + reset_in).to_string(),
                ),
            ]),
        );
    }

    fn quota_headers(values: &[(&'static str, String)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in values {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    /// `ServedRequest` outranks `RefreshGrant`, and a later grant failure must
    /// not rewrite it. Otherwise a terminal admin probe on an account the proxy
    /// had already condemned would downgrade the verdict, and the next grant
    /// that happened to succeed would clear a mark nothing had disproved.
    #[test]
    fn a_grant_failure_never_downgrades_a_served_request_verdict() {
        let pool = AccountPool::new();
        let account = account_with_uuid("dead", "acct-dead");

        // The proxy proved a refreshed bearer still gets a 401.
        pool.mark_needs_relogin("anthropic", &account, ReloginCause::ServedRequest);
        // A terminal admin probe then reports its own (weaker) grant failure.
        pool.set_needs_relogin_for_store_account(
            StoreFamily::Claude,
            "dead",
            Some("acct-dead"),
            true,
        );
        // …and a later grant succeeds. It must not clear the stronger verdict.
        pool.clear_grant_relogin_for_store_account(StoreFamily::Claude, "dead", Some("acct-dead"));

        assert!(
            pool.needs_relogin("anthropic", &account),
            "a successful grant must not clear a mark the proxy set from a \
             rejected bearer, even after a grant failure was recorded on top"
        );

        // The mirror: a grant failure recorded on a *clean* entry is
        // grant-caused, so the same successful grant does clear it.
        let fresh = account_with_uuid("stale", "acct-stale");
        pool.mark_healthy("anthropic", &fresh, true);
        pool.set_needs_relogin_for_store_account(
            StoreFamily::Claude,
            "stale",
            Some("acct-stale"),
            true,
        );
        assert!(pool.needs_relogin("anthropic", &fresh));
        pool.clear_grant_relogin_for_store_account(
            StoreFamily::Claude,
            "stale",
            Some("acct-stale"),
        );
        assert!(
            !pool.needs_relogin("anthropic", &fresh),
            "a purely grant-caused mark must still be cleared by a successful grant"
        );
    }

    /// `clear_needs_relogin` is the narrow clear used where a response proves
    /// the credential authenticated without proving the account is healthy — a
    /// relayed non-401 4xx after a refresh. It must drop the mark and leave the
    /// cooldown standing; [`AccountPool::mark_healthy_scoped`] would drop both,
    /// which would turn a signal-only change into a routing change.
    #[test]
    fn clearing_the_mark_alone_leaves_the_cooldown_standing() {
        let pool = AccountPool::new();
        let account = account("dead");
        pool.cooldown("anthropic", &account, Duration::from_secs(300), "auth");
        pool.mark_needs_relogin("anthropic", &account, ReloginCause::ServedRequest);

        let before = pool.snapshot("anthropic", std::slice::from_ref(&account), None, None);
        assert!(before[0].needs_relogin);
        assert!(before[0].cooldown_secs_remaining.is_some());

        pool.clear_needs_relogin("anthropic", &account);

        let after = pool.snapshot("anthropic", std::slice::from_ref(&account), None, None);
        assert!(!after[0].needs_relogin, "the mark must be cleared");
        assert!(
            after[0].cooldown_secs_remaining.is_some(),
            "the cooldown must survive: this clear adds a signal, it does not \
             alter routing"
        );

        // The contrast that gives the assertion above its meaning: the healthy
        // mark drops both, which is why it is the wrong tool for that branch.
        pool.mark_needs_relogin("anthropic", &account, ReloginCause::ServedRequest);
        pool.mark_healthy_scoped("anthropic", &account, false, false);
        let healthy = pool.snapshot("anthropic", std::slice::from_ref(&account), None, None);
        assert!(!healthy[0].needs_relogin);
        assert!(healthy[0].cooldown_secs_remaining.is_none());
    }

    /// The three [`AccountStateIdentity`] shapes are keyed differently, and the
    /// admin paths only know a store account by name + uuid. A name-only
    /// `[[providers.*.accounts]]` entry — the documented way to activate a
    /// store account — becomes `UpstreamInline`, so skipping that variant would
    /// leave the ordinary configuration unmarkable and unclearable.
    #[test]
    fn the_store_account_setter_reaches_every_identity_shape() {
        let pool = AccountPool::new();
        // `Verified`: credential file carried a uuid.
        let verified = account_with_uuid("dead", "acct-dead");
        // `StoreEntry`: scanned store account, no uuid.
        let store_entry = AccountConfig {
            name: "dead".to_string(),
            store_entry: true,
            ..Default::default()
        };
        // `UpstreamInline`: name-only provider entry, no uuid, not a scan.
        let inline = account("dead");
        // Same name, different store family — must not be touched.
        let other_family = AccountConfig {
            name: "dead".to_string(),
            store_family: Some(StoreFamily::Chatgpt),
            ..Default::default()
        };
        // Different name — must not be touched.
        let bystander = account("alive");

        for account in [&verified, &store_entry, &inline, &other_family, &bystander] {
            pool.mark_healthy("anthropic", account, true);
        }

        pool.set_needs_relogin_for_store_account(
            StoreFamily::Claude,
            "dead",
            Some("acct-dead"),
            true,
        );

        assert!(
            pool.needs_relogin("anthropic", &verified),
            "a uuid-keyed (Verified) account was not marked"
        );
        assert!(
            pool.needs_relogin("anthropic", &store_entry),
            "a scanned (StoreEntry) account was not marked"
        );
        assert!(
            pool.needs_relogin("anthropic", &inline),
            "a name-only provider entry (UpstreamInline) was not marked — this is \
             the shape operators are told to configure"
        );
        assert!(
            !pool.needs_relogin("anthropic", &other_family),
            "a same-named account in another store family was marked"
        );
        assert!(
            !pool.needs_relogin("anthropic", &bystander),
            "an unrelated account was marked"
        );

        pool.set_needs_relogin_for_store_account(
            StoreFamily::Claude,
            "dead",
            Some("acct-dead"),
            false,
        );

        for (account, shape) in [
            (&verified, "Verified"),
            (&store_entry, "StoreEntry"),
            (&inline, "UpstreamInline"),
        ] {
            assert!(
                !pool.needs_relogin("anthropic", account),
                "a re-login did not clear the mark on the {shape} account"
            );
        }
    }

    /// One store account activated by name in two provider tables gets two
    /// health entries, because `UpstreamInline` carries the upstream name. They
    /// are backed by one credential file, so a terminal verdict on either is a
    /// verdict on both — marking only the row that happened to serve the failing
    /// request leaves the other reporting `available` and retrying the same dead
    /// credential, which is the loop this mark exists to end.
    #[test]
    fn a_terminal_failure_marks_every_provider_row_backed_by_one_store_account() {
        let pool = AccountPool::new();
        let shared = account("work");
        let bystander = account("spare");

        // Both provider tables have selected the account at least once, so both
        // health entries exist before anything fails.
        for provider in ["claude-a", "claude-b"] {
            pool.mark_healthy(provider, &shared, true);
            pool.mark_healthy(provider, &bystander, true);
        }

        pool.mark_needs_relogin("claude-a", &shared, ReloginCause::RefreshGrant);

        assert!(
            pool.needs_relogin("claude-a", &shared),
            "the row that saw the failure was not marked"
        );
        assert!(
            pool.needs_relogin("claude-b", &shared),
            "the sibling row for the same store account was left unmarked, so it \
             keeps retrying the dead credential and reports `available`"
        );
        assert!(
            !pool.needs_relogin("claude-b", &bystander),
            "an unrelated store account was marked"
        );
    }

    /// The fan-out's negative twin, and the reason it is keyed on more than the
    /// name: an account carrying its own `credentials` path is a *different*
    /// credential that merely shares a name with a store account. A failure on
    /// it says nothing about the store file, so it must not condemn it.
    #[test]
    fn a_failure_on_an_inline_credential_never_marks_a_same_named_store_account() {
        let pool = AccountPool::new();
        let store_backed = account("work");
        let own_file = AccountConfig {
            name: "work".to_string(),
            credentials: Some("/tmp/somewhere-else.json".to_string()),
            ..Default::default()
        };
        pool.mark_healthy("claude-a", &store_backed, true);
        pool.mark_healthy("claude-b", &own_file, true);

        pool.mark_needs_relogin("claude-b", &own_file, ReloginCause::ServedRequest);

        assert!(
            pool.needs_relogin("claude-b", &own_file),
            "the account that actually failed was not marked"
        );
        assert!(
            !pool.needs_relogin("claude-a", &store_backed),
            "a same-named store account was condemned by a failure on an unrelated \
             credential file"
        );
    }

    /// The success-path scan is gated on a flag so it does not run on every
    /// served response, and that scan recomputes the flag. The gate may only
    /// ever close when nothing is marked: a success on an *unrelated* account
    /// must leave it open while another account is still condemned, or every
    /// later clear silently stops fanning out.
    #[test]
    fn a_success_on_an_unrelated_account_does_not_close_the_fan_out_gate() {
        let pool = AccountPool::new();
        let dead = account("dead");
        let other = account("other");
        for provider in ["claude-a", "claude-b"] {
            pool.mark_healthy(provider, &dead, true);
            pool.mark_healthy(provider, &other, true);
        }
        pool.mark_needs_relogin("claude-a", &dead, ReloginCause::RefreshGrant);

        // A different store account serving a response recomputes the gate.
        pool.mark_healthy("claude-a", &other, true);
        // The condemned credential then serves one of its own.
        pool.mark_healthy("claude-a", &dead, true);

        assert!(
            !pool.needs_relogin("claude-b", &dead),
            "a success on an unrelated account closed the fan-out gate, so the \
             credential's own success never reached its sibling row"
        );
    }

    /// The gate's other direction: once it has legitimately closed, a later
    /// mark has to re-open it, or the fan-out stops working for the rest of the
    /// process — the first dead credential would be the only one ever reported
    /// across sibling rows.
    #[test]
    fn a_later_mark_reopens_the_fan_out_gate() {
        let pool = AccountPool::new();
        let dead = account("dead");
        for provider in ["claude-a", "claude-b"] {
            pool.mark_healthy(provider, &dead, true);
        }

        pool.mark_needs_relogin("claude-a", &dead, ReloginCause::RefreshGrant);
        pool.mark_healthy("claude-a", &dead, true);
        assert!(
            !pool.needs_relogin("claude-b", &dead),
            "the first clear never reached the sibling row, so the gate was \
             never opened by the mark that preceded it"
        );

        pool.mark_needs_relogin("claude-a", &dead, ReloginCause::RefreshGrant);
        pool.mark_healthy("claude-b", &dead, true);

        assert!(
            !pool.needs_relogin("claude-a", &dead),
            "the gate stayed shut after a later mark, so the sibling clear ran \
             once and never again"
        );
    }

    /// The admin mirror of
    /// `a_fanned_out_mark_is_visible_on_a_sibling_the_pool_has_only_selected`:
    /// the refresh probe's terminal verdict has to survive the snapshot too, on
    /// a row `select_order` created but no response ever answered.
    #[test]
    fn an_admin_recorded_mark_is_visible_on_a_row_the_pool_has_only_selected() {
        let pool = AccountPool::new();
        let accounts = vec![account("work")];
        pool.select_order("claude-a", &accounts, Some("session"), None, None);
        assert!(
            !pool.snapshot("claude-a", &accounts, None, None)[0].has_state,
            "precondition: the row is unobserved, so it renders as unseen"
        );

        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "work", None, true);

        let row = &pool.snapshot("claude-a", &accounts, None, None)[0];
        assert!(
            row.has_state && row.needs_relogin,
            "the admin probe recorded a terminal verdict the dashboard still \
             hides, so the Refresh button reports a dead credential nowhere"
        );
    }

    /// The defect in issue #439: an account the pool has never selected has no
    /// health entry at all, so the admin probe's terminal verdict updated
    /// nothing and `/admin/api/pool` kept reporting the row `unseen`. The verdict is
    /// recorded by store name in the side table instead, and the snapshot's
    /// unseen branch reads it. `has_state` stays `false` — nothing was ever
    /// observed — and both dashboard tables check `needs_relogin` before it, so the
    /// row still renders "needs re-login".
    #[test]
    fn an_admin_verdict_reaches_an_account_the_pool_has_never_selected() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        assert!(
            !pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
            "precondition: nothing is marked yet"
        );

        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        let row = &pool.snapshot("anthropic", &accounts, None, None)[0];
        assert!(
            row.needs_relogin,
            "the probe's terminal verdict is lost for an account no provider \
             table has ever selected"
        );
        assert!(
            !row.has_state,
            "nothing was ever observed for this account, so `has_state` must \
             stay false — the dashboard reads `needs_relogin` before it"
        );
        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "the probe's own read-back must see the verdict it just recorded"
        );
    }

    /// The two clears that answer the verdict above. A re-login
    /// (`set(.., false)`) and a successful refresh probe
    /// (`clear_grant_relogin_for_store_account`) both have to purge the side
    /// table, or a revived account stays condemned with no entry to clear.
    #[test]
    fn both_admin_clears_purge_a_never_selected_account_verdict() {
        let accounts = [account("a")];
        for (label, clear) in [
            (
                "re-login",
                &(|pool: &AccountPool| {
                    pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, false);
                }) as &dyn Fn(&AccountPool),
            ),
            ("successful probe", &|pool: &AccountPool| {
                pool.clear_grant_relogin_for_store_account(StoreFamily::Claude, "a", None);
            }),
        ] {
            let pool = AccountPool::new();
            pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);
            assert!(pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin);

            clear(&pool);

            assert!(
                !pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
                "a {label} left the verdict standing on a never-selected account"
            );
            assert!(
                !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
                "a {label} left the verdict standing for the probe's read-back"
            );
        }
    }

    /// The accept side has to be as wide as the set, too. The probe records
    /// whatever `claude_store::account_uuid` returned — `None` when the
    /// credential file carries no `shuntAccountUuid`, and `None` again when that
    /// read failed (`unwrap_or(None)`). Meanwhile `AccountConfig::uuid` is a
    /// config key an operator can set on the provider entry directly, which keys
    /// the row as `Verified`. Matching the recorded ref against that key alone is
    /// uuid-only, so the verdict would never reach the dashboard and the row
    /// would render `unseen` — issue #439 again, one layer in.
    #[test]
    fn a_uuidless_verdict_reaches_a_uuid_keyed_row_for_the_same_store_name() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        let uuid_keyed = [account_with_uuid("a", "acct-a")];
        assert!(
            pool.snapshot("anthropic", &uuid_keyed, None, None)[0].needs_relogin,
            "a verdict recorded without a uuid never reached the uuid-keyed row for \
             the same store account, so the dashboard still reports it unseen"
        );

        // The narrowing still holds in the other direction: a *different* store
        // account that happens to be uuid-keyed is not condemned by it.
        let bystander = [account_with_uuid("b", "acct-b")];
        assert!(
            !pool.snapshot("anthropic", &bystander, None, None)[0].needs_relogin,
            "an unrelated store account inherited the verdict"
        );

        // Nor does a uuid-less bystander. Both sides carry `None` here, so an
        // accept rule that compared the uuids alone would read `None == None` as
        // agreement and condemn every uuid-less account in the family.
        let uuidless_bystander = [account("b")];
        assert!(
            !pool.snapshot("anthropic", &uuidless_bystander, None, None)[0].needs_relogin,
            "a uuid-less bystander was condemned — `None == None` is not identity"
        );
    }

    /// A clear has to strip at least as much as a set accepts. The set matches a
    /// pool entry on the uuid **or** the name, so removing only the ref that is
    /// equal on all three fields strips less — and a re-login under the same
    /// store name that signs a *different* subscription in is exactly that gap:
    /// the store file reports a new uuid, the recorded verdict still carries the
    /// old one, and the fresh account stays condemned on every name-keyed row.
    #[test]
    fn a_clear_carrying_a_rotated_uuid_still_purges_the_verdict() {
        let accounts = [account("a")];
        for (label, clear) in [
            (
                "re-login",
                &(|pool: &AccountPool| {
                    pool.set_needs_relogin_for_store_account(
                        StoreFamily::Claude,
                        "a",
                        Some("acct-new"),
                        false,
                    );
                }) as &dyn Fn(&AccountPool),
            ),
            ("successful probe", &|pool: &AccountPool| {
                pool.clear_grant_relogin_for_store_account(
                    StoreFamily::Claude,
                    "a",
                    Some("acct-new"),
                );
            }),
        ] {
            let pool = AccountPool::new();
            // The verdict was recorded while the store file still carried the
            // dead subscription's uuid.
            pool.set_needs_relogin_for_store_account(
                StoreFamily::Claude,
                "a",
                Some("acct-old"),
                true,
            );
            assert!(pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin);

            // The operator re-adds `a`, and the new credential file carries a
            // different uuid.
            clear(&pool);

            assert!(
                !pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
                "a {label} under a rotated uuid left the old verdict standing, so the \
                 freshly signed-in account is condemned before it is ever used"
            );
            assert!(
                !pool.store_account_needs_relogin(StoreFamily::Claude, "a", Some("acct-new")),
                "a {label} under a rotated uuid left the old verdict for the read-back"
            );
        }
    }

    /// The widening above must not reach across store accounts. A clear that
    /// carries no uuid matches uuid-less refs only through the *name*: without
    /// that guard `None == None` would strip every uuid-less verdict in the
    /// family, whatever account recorded it.
    #[test]
    fn a_uuidless_clear_does_not_strip_another_accounts_verdict() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "b", None, true);

        pool.clear_grant_relogin_for_store_account(StoreFamily::Claude, "a", None);

        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "the cleared account kept its verdict"
        );
        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "b", None),
            "clearing one uuid-less account stripped a bystander's verdict"
        );
    }

    /// The side table is keyed the same way the entry loop is: a `Verified` row
    /// is reached through the uuid alone. A same-named account carrying a
    /// *different* uuid is a different credential and must not inherit the
    /// verdict — nor may an account in another store family, or one with
    /// another name.
    ///
    /// Regression test: a blank uuid is not an identity. Every production caller
    /// sources its uuid from the store, which already folds a whitespace-only
    /// `shuntAccountUuid` to `None`, so this cannot happen today — but a ref that
    /// reached the set as `Some("")` would match any *other* blank-uuid account
    /// through the uuid arm of `store_relogin_ref_matches`, condemning a
    /// credential that was never probed. `StoreAccountRef::new` normalizes at
    /// construction so no future caller can introduce one.
    #[test]
    fn a_blank_uuid_verdict_does_not_condemn_a_different_account() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", Some(""), true);

        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "a", Some("")),
            "the probed account must still carry its own verdict, by name"
        );
        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "b", Some("")),
            "a blank uuid must not carry one account's verdict onto another"
        );
    }

    /// another name.
    #[test]
    fn a_never_selected_verdict_is_keyed_by_uuid_family_and_name() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", Some("acct-a"), true);

        let marked = vec![account_with_uuid("a", "acct-a")];
        assert!(
            pool.snapshot("anthropic", &marked, None, None)[0].needs_relogin,
            "the uuid-keyed account the probe marked was not reported"
        );

        let other_uuid = vec![account_with_uuid("a", "acct-other")];
        assert!(
            !pool.snapshot("anthropic", &other_uuid, None, None)[0].needs_relogin,
            "a same-named account carrying a different uuid is a different \
             credential and must not inherit the verdict"
        );

        let other_family = vec![AccountConfig {
            name: "a".to_string(),
            store_family: Some(StoreFamily::Chatgpt),
            ..Default::default()
        }];
        assert!(
            !pool.snapshot("codex", &other_family, None, None)[0].needs_relogin,
            "a same-named account in another store family was condemned"
        );

        let bystander = vec![account("b")];
        assert!(
            !pool.snapshot("anthropic", &bystander, None, None)[0].needs_relogin,
            "an unrelated account was condemned"
        );
    }

    /// `mark_healthy_scoped` recomputes `any_needs_relogin` from the entries it
    /// scanned, and that flag gates the only path that ever clears the mark. A
    /// never-selected account has no entry in that scan, so unless the side
    /// table is folded into the recomputed flag, a success on an *unrelated*
    /// account drops the flag to `false` while the verdict is still live — and
    /// no later clear ever runs.
    #[test]
    fn an_unrelated_success_neither_clears_nor_strands_a_never_selected_verdict() {
        let pool = AccountPool::new();
        let marked = vec![account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        let unrelated = account("b");
        pool.mark_healthy("anthropic", &unrelated, true);

        assert!(
            pool.snapshot("anthropic", &marked, None, None)[0].needs_relogin,
            "a success on an unrelated account cleared a verdict it disproves \
             nothing about"
        );
        // The flag has to survive with it: it gates the clear below, so a flag
        // dropped here would strand the verdict forever. Read back through the
        // probe's own predicate rather than the snapshot alone — serving the
        // account creates an observed entry for the row, and the snapshot then
        // answers from that entry whether or not the side table was purged.
        pool.mark_healthy("anthropic", &marked[0], true);
        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "`any_needs_relogin` was dropped by the unrelated success, so the \
             clear that should answer the verdict never ran and the probe still \
             reports a dead account the pool just saw serve"
        );
        assert!(
            !pool.snapshot("anthropic", &marked, None, None)[0].needs_relogin,
            "the row the account actually served on still reports needs-re-login"
        );
    }

    /// Serving the marked account itself is the evidence that answers the
    /// verdict, and it has to reach both records — the snapshot row *and* the
    /// probe's read-back, which is what the Refresh button reports.
    #[test]
    fn serving_the_marked_account_purges_the_verdict() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        pool.mark_healthy("anthropic", &accounts[0], true);

        assert!(
            !pool.snapshot("claude-b", &accounts, None, None)[0].needs_relogin,
            "a row with no entry of its own still reports the verdict a response \
             served through another provider row already disproved"
        );
        assert!(
            !pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
            "a response the account actually served left the verdict standing"
        );
        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "the probe would still report a dead account the pool just saw serve"
        );
    }

    /// The narrow clear reaches the side table too. A relayed non-401 4xx proves
    /// the credential authenticated, which disproves a grant-caused verdict just
    /// as much for an account the pool has no entry for as for one it has.
    #[test]
    fn the_narrow_clear_purges_a_never_selected_account_verdict() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        pool.clear_needs_relogin("anthropic", &accounts[0]);

        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "a response that proved the credential authenticated left the \
             verdict standing on an account with no health entry"
        );
    }

    /// `DELETE /admin/api/accounts/claude/{name}` reaches `forget_identity` through
    /// `forget_pool_health_if_absent`. It drops the health entries; the store
    /// verdict has to go with them, or an account re-added under the same name
    /// would be reported dead the moment it appears, with nothing having failed.
    #[test]
    fn forgetting_an_identity_purges_its_store_verdict() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);
        assert!(pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin);

        // Another family first: the purge is family-scoped like every other
        // store-account path, so this must leave the verdict standing.
        pool.forget_identity(StoreFamily::Chatgpt, "a", Some("a"));
        assert!(
            pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
            "forgetting a same-named identity in another store family dropped \
             this family's verdict"
        );

        pool.forget_identity(StoreFamily::Claude, "a", Some("a"));
        assert!(
            !pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
            "a deleted account left its verdict behind, so a re-add under the \
             same name is condemned before it is ever used"
        );
    }

    /// A delete resolves `identity` to whichever of the uuid or the name the
    /// store gave it, and that need not be the half the verdict was recorded
    /// under: the probe's uuid read can fail into `None` (recording
    /// `(Claude, "a", None)`) while the delete's succeeds (`identity =
    /// "acct-a"`). Without the store name the retain compares both ref fields
    /// against `"acct-a"` alone, the ref survives the delete, and a later
    /// re-add of `"a"` is condemned through `store_relogin_ref_condemns`' name
    /// fallback with nothing having failed.
    #[test]
    fn forgetting_a_uuid_resolved_identity_purges_a_uuidless_verdict_by_name() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);
        // A bystander whose verdict the delete must not touch — the purge is
        // per store account, not per family.
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "b", None, true);

        pool.forget_identity(StoreFamily::Claude, "acct-a", Some("a"));

        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "a delete that resolved the uuid left the name-keyed verdict behind, \
             so a re-add under the same name is condemned before it is ever used"
        );
        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "b", None),
            "deleting one store account dropped a different account's verdict"
        );
    }

    /// The observed branch has to consult the side table too. A verdict
    /// recorded with no uuid reaches a `Verified`-keyed entry through
    /// `StoreAccountRef::matches`, which is uuid-only there — so the set marks
    /// nothing, and reporting the entry alone would answer `false` here while
    /// `store_account_needs_relogin` answers `true` for the same account.
    #[test]
    fn an_observed_row_reports_a_uuidless_store_verdict_the_set_could_not_reach() {
        let pool = AccountPool::new();
        let configured = vec![account_with_uuid("a", "acct-a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);
        // Observed through `cooldown`, which stamps `observed` without touching
        // the side table. `mark_healthy` would purge the very verdict under
        // test and leave this vacuous.
        pool.cooldown("anthropic", &configured[0], Duration::from_secs(60), "test");
        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "precondition: the verdict must still be recorded"
        );
        assert!(
            pool.entries
                .lock()
                .expect("account health lock poisoned")
                .get(&account_key("anthropic", &configured[0]))
                .is_some_and(|health| health.observed && health.needs_relogin.is_none()),
            "precondition: the entry is observed and the set never reached it, \
             so only the side table can carry the verdict"
        );

        let snapshot = pool.snapshot("anthropic", &configured, None, None);

        assert!(
            snapshot[0].has_state,
            "the row is observed, so it must still report its entry's state"
        );
        assert!(
            snapshot[0].needs_relogin,
            "an observed row hid a verdict the pool still holds, so \
             `/admin/api/pool` and the refresh probe contradict each other"
        );
    }

    /// The observed branch carries the same narrowing as the unseen one: an
    /// account with its own `credentials` path is a different credential that
    /// merely shares the store account's name, and serving on it never purges
    /// the verdict — so condemning it here would render "needs re-login" with
    /// nothing able to lift it.
    #[test]
    fn an_observed_row_with_its_own_credentials_is_not_condemned() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);
        let impostor = vec![AccountConfig {
            name: "a".to_string(),
            credentials: Some("/nonexistent/a.json".to_string()),
            ..Default::default()
        }];
        pool.cooldown("claude-b", &impostor[0], Duration::from_secs(60), "test");

        let snapshot = pool.snapshot("claude-b", &impostor, None, None);

        assert!(
            snapshot[0].has_state,
            "precondition: the impostor row is observed"
        );
        assert!(
            !snapshot[0].needs_relogin,
            "an observed row carrying its own credentials was condemned by a \
             store account's verdict it can never clear"
        );
    }

    /// The narrowing `backed_by_same_store_account` already applies to the
    /// fan-out, mirrored onto the side table: an account carrying its own
    /// `credentials` path merely shares a name with the store account. It is a
    /// different credential, so serving on it proves nothing about the store
    /// file and must not clear the store account's verdict.
    ///
    /// The impostor sits in a *second* provider table on purpose. A name-only
    /// entry is keyed `UpstreamInline`, which carries the upstream and the name
    /// and nothing else — so within one table the two would share an
    /// `AccountKey` outright and the entry, not the side table, would answer the
    /// snapshot. Across tables the keys differ and the narrowing is the only
    /// thing standing between the impostor's success and the store account's
    /// verdict.
    #[test]
    fn a_same_named_account_with_its_own_credentials_does_not_purge_the_verdict() {
        let pool = AccountPool::new();
        let store_account = vec![account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        let impostor = AccountConfig {
            name: "a".to_string(),
            credentials: Some("/nonexistent/a.json".to_string()),
            ..Default::default()
        };
        pool.mark_healthy("claude-b", &impostor, true);

        assert!(
            pool.snapshot("anthropic", &store_account, None, None)[0].needs_relogin,
            "a different credential that merely shares the store account's name \
             cleared its verdict by serving a response of its own"
        );
    }

    /// The same narrowing on the *accept* side. `purge_store_relogin` refuses to
    /// clear a store verdict from a response served by an account carrying its
    /// own `credentials` path, so the snapshot must not condemn such a row in
    /// the first place — nothing it can ever do would clear the mark, and the
    /// dashboard would render "needs re-login" for a credential the verdict says
    /// nothing about.
    #[test]
    fn an_account_with_its_own_credentials_is_not_condemned_by_a_store_verdict() {
        let pool = AccountPool::new();
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        let impostor = vec![AccountConfig {
            name: "a".to_string(),
            credentials: Some("/nonexistent/a.json".to_string()),
            ..Default::default()
        }];

        assert!(
            !pool.snapshot("claude-b", &impostor, None, None)[0].needs_relogin,
            "a different credential that merely shares the store account's name \
             was condemned by the store account's verdict, and serving on it \
             would never clear the mark"
        );
        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "the store account's own verdict was lost"
        );
    }

    /// A served response has to strip at least as much as the probe's verdict
    /// accepts, exactly as `backed_by_same_store_account` already does for the
    /// entry fan-out: a `Verified`-keyed account reaches its name-keyed siblings
    /// through the *name*. The probe records `(family, name, uuid)`, and the
    /// uuid is `None` whenever the credential file carried no `shuntAccountUuid`
    /// when the probe ran (or the uuid read failed — the admin path swallows
    /// that into `None`). If the purge matched only the key's own identity, such
    /// a verdict would survive the account serving through a uuid-keyed row and
    /// every name-keyed row would stay condemned forever.
    #[test]
    fn a_uuid_keyed_success_purges_a_uuidless_verdict_for_the_same_store_name() {
        let pool = AccountPool::new();
        let name_only = vec![account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", None, true);

        // The same store account, reached through a row whose config carries the
        // uuid — `account_key` keys it `Verified`, not by name.
        pool.mark_healthy("claude-b", &account_with_uuid("a", "acct-a"), true);

        assert!(
            !pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "a response the store account actually served left its verdict \
             standing because the row that served was uuid-keyed"
        );
        assert!(
            !pool.snapshot("anthropic", &name_only, None, None)[0].needs_relogin,
            "a name-keyed row of an account that just served is still condemned"
        );
    }

    /// The probe's read-back has to answer the same question `/admin/api/pool` does.
    /// The set matches a pool entry on the uuid **or** the name and the clears
    /// strip on either half, so a read that demanded all three fields be equal
    /// is narrower than both: `/admin/api/pool` renders "needs re-login" while the
    /// Refresh button reports the login alive.
    #[test]
    fn the_read_back_matches_a_verdict_recorded_under_a_different_uuid() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        pool.set_needs_relogin_for_store_account(StoreFamily::Claude, "a", Some("acct-a"), true);

        assert!(
            pool.snapshot("anthropic", &accounts, None, None)[0].needs_relogin,
            "precondition: the name-keyed row reports the verdict"
        );
        assert!(
            pool.store_account_needs_relogin(StoreFamily::Claude, "a", None),
            "the read-back reported the login alive for a verdict `/admin/api/pool` \
             still renders"
        );
    }

    /// The fan-out has to survive the snapshot, not just the map. `snapshot`
    /// drops every field of an entry whose `observed` is false and reports it as
    /// `unseen`, and `select_order` creates exactly such an entry for a row it
    /// has picked but that has not answered yet — the row most likely to be a
    /// sibling. Without stamping `observed`, the mark would be set and still
    /// render clean on the dashboard.
    #[test]
    fn a_fanned_out_mark_is_visible_on_a_sibling_the_pool_has_only_selected() {
        let pool = AccountPool::new();
        let accounts = vec![account("work")];
        // `claude-b` has selected the account — a default, unobserved entry —
        // but no response has come back through it.
        pool.select_order("claude-b", &accounts, Some("session"), None, None);
        assert!(
            !pool.snapshot("claude-b", &accounts, None, None)[0].has_state,
            "precondition: the sibling row is unobserved, so it renders as unseen"
        );

        pool.mark_needs_relogin("claude-a", &accounts[0], ReloginCause::RefreshGrant);

        let sibling = &pool.snapshot("claude-b", &accounts, None, None)[0];
        assert!(
            sibling.has_state && sibling.needs_relogin,
            "the sibling row carries the mark in the map but the dashboard still \
             reports it clean, so the fan-out is invisible where it matters"
        );
    }

    /// The mark's own mirror on the success path. A served response proves the
    /// credential is alive, which is as true for the sibling rows as for the one
    /// that carried the request; a clear narrower than the mark leaves a live
    /// credential condemned on every row that has not happened to serve yet.
    #[test]
    fn a_success_on_one_provider_row_clears_the_mark_on_its_siblings() {
        let pool = AccountPool::new();
        let shared = account("work");
        for provider in ["claude-a", "claude-b"] {
            pool.mark_healthy(provider, &shared, true);
        }
        pool.mark_needs_relogin("claude-a", &shared, ReloginCause::RefreshGrant);
        assert!(pool.needs_relogin("claude-b", &shared), "precondition");

        pool.mark_healthy("claude-b", &shared, true);

        assert!(
            !pool.needs_relogin("claude-a", &shared),
            "the sibling row stayed condemned after the credential served a \
             response through another provider row"
        );
    }

    /// The clear must reach exactly what the mark reaches. A relayed non-401 4xx
    /// proves the *credential* authenticated, which is as true for the sibling
    /// rows as for the one that served the request; a narrower clear would strand
    /// a mark the same evidence just disproved.
    #[test]
    fn clearing_the_mark_reaches_the_rows_the_marking_reached() {
        let pool = AccountPool::new();
        let shared = account("work");
        for provider in ["claude-a", "claude-b"] {
            pool.mark_healthy(provider, &shared, true);
        }
        pool.mark_needs_relogin("claude-a", &shared, ReloginCause::RefreshGrant);

        pool.clear_needs_relogin("claude-b", &shared);

        for provider in ["claude-a", "claude-b"] {
            assert!(
                !pool.needs_relogin(provider, &shared),
                "the {provider} row kept a mark the clear should have reached"
            );
        }
    }

    #[test]
    fn shared_identity_is_enabled_when_any_alias_is_enabled() {
        let pool = AccountPool::new();
        let accounts = vec![
            AccountConfig {
                name: "enabled".to_string(),
                uuid: Some("shared".to_string()),
                ..Default::default()
            },
            AccountConfig {
                name: "disabled".to_string(),
                uuid: Some("shared".to_string()),
                disabled: true,
                ..Default::default()
            },
        ];
        pool.select_order("anthropic", &accounts, Some("session"), None, None);

        let entries = pool.entries.lock().expect("account health lock poisoned");
        assert!(entries
            .get(&account_key("anthropic", &accounts[0]))
            .is_some_and(|health| health.enabled));
    }

    #[test]
    fn syncing_enabled_accounts_replaces_upstream_membership() {
        let pool = AccountPool::new();
        let initial = vec![
            account_with_uuid("enabled", "shared"),
            account_with_uuid("removed", "removed-id"),
        ];
        pool.sync_enabled_accounts("anthropic", &initial);

        let current = vec![
            AccountConfig {
                name: "disabled-alias".to_string(),
                uuid: Some("shared".to_string()),
                disabled: true,
                ..Default::default()
            },
            account_with_uuid("enabled-alias", "shared"),
        ];
        pool.sync_enabled_accounts("anthropic", &current);

        let memberships = pool
            .memberships
            .lock()
            .expect("account membership lock poisoned");
        let current_membership = memberships.get("anthropic").unwrap();
        assert_eq!(current_membership.len(), 1);
        assert_eq!(
            current_membership.get(&account_key("anthropic", &current[0])),
            Some(&true)
        );
    }

    #[test]
    fn quota_update_does_not_override_synchronized_alias_state() {
        let pool = AccountPool::new();
        let accounts = vec![
            account_with_uuid("enabled", "shared"),
            AccountConfig {
                name: "disabled".to_string(),
                uuid: Some("shared".to_string()),
                disabled: true,
                ..Default::default()
            },
        ];
        pool.sync_enabled_accounts("anthropic", &accounts);
        pool.note_quota("anthropic", &accounts[1], &HeaderMap::new());

        let memberships = pool
            .memberships
            .lock()
            .expect("account membership lock poisoned");
        assert_eq!(
            memberships["anthropic"].get(&account_key("anthropic", &accounts[0])),
            Some(&true)
        );
    }

    #[test]
    fn pool_utilization_uses_best_enabled_non_stale_account() {
        let now = unix_now();
        let pool = AccountPool::new();
        let accounts = vec![account("best"), account("other")];
        pool.sync_enabled_accounts("anthropic", &accounts);
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "0.2".into()),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 3600).to_string(),
                ),
                ("anthropic-ratelimit-unified-7d-utilization", "0.6".into()),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    (now + 3600).to_string(),
                ),
            ]),
        );
        pool.note_quota(
            "anthropic",
            &accounts[1],
            &quota_headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "0.7".into()),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 3600).to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d_oi-utilization",
                    "0.4".into(),
                ),
                (
                    "anthropic-ratelimit-unified-7d_oi-reset",
                    (now + 3600).to_string(),
                ),
            ]),
        );
        let mut entries = pool.entries.lock().expect("account health lock poisoned");
        let (utilization, expired) = pool.pool_utilization_for("anthropic", &mut entries, now);
        assert_eq!(utilization, [Some(0.2), Some(0.6), Some(0.4)]);
        assert!(!expired, "the non-stale control must not report an expiry");
    }

    #[test]
    fn rotation_reason_is_low_cardinality_and_distinguishes_quota() {
        let mut quota = HeaderMap::new();
        quota.insert(
            "anthropic-ratelimit-unified-5h-status",
            HeaderValue::from_static("rejected"),
        );
        assert_eq!(
            rotation_reason(StatusCode::TOO_MANY_REQUESTS, &quota),
            "quota"
        );
        assert_eq!(
            rotation_reason(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new()),
            "rate_limit"
        );
        assert_eq!(
            rotation_reason(StatusCode::UNAUTHORIZED, &HeaderMap::new()),
            "auth"
        );
        assert_eq!(
            rotation_reason(StatusCode::PAYMENT_REQUIRED, &HeaderMap::new()),
            "membership"
        );
        assert_eq!(
            rotation_reason(StatusCode::BAD_GATEWAY, &HeaderMap::new()),
            "server_error"
        );
    }

    #[test]
    fn classify_xai_rotates_auth_membership_quota_and_server_errors() {
        let headers = HeaderMap::new();
        assert_eq!(
            classify_xai(StatusCode::OK, &headers),
            FailoverAction::Relay
        );
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::PAYMENT_REQUIRED,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert_eq!(
                classify_xai(status, &headers),
                FailoverAction::Rotate,
                "{status} must rotate"
            );
        }
        // 403 relays: an inference 403 can be a content-policy refusal, and
        // the tier gate is handled at token refresh instead.
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::PAYLOAD_TOO_LARGE,
        ] {
            assert_eq!(
                classify_xai(status, &headers),
                FailoverAction::Relay,
                "{status} must relay"
            );
        }
    }

    #[test]
    fn classify_xai_never_asks_for_a_refresh_retry_or_a_pause() {
        for code in 100..=599 {
            let Ok(status) = StatusCode::from_u16(code) else {
                continue;
            };
            let action = classify_xai(status, &HeaderMap::new());
            assert!(
                !matches!(
                    action,
                    FailoverAction::RefreshRetry | FailoverAction::PauseSame
                ),
                "{code} returned {action:?}"
            );
        }
    }

    #[test]
    fn every_classifier_relays_a_403() {
        let headers = HeaderMap::new();
        for (name, action) in [
            ("classify", classify(StatusCode::FORBIDDEN, &headers)),
            (
                "classify_codex",
                classify_codex(StatusCode::FORBIDDEN, &headers),
            ),
            (
                "classify_kimi",
                classify_kimi(StatusCode::FORBIDDEN, &headers),
            ),
            (
                "classify_antigravity",
                classify_antigravity(StatusCode::FORBIDDEN, &headers),
            ),
            (
                "classify_xai",
                classify_xai(StatusCode::FORBIDDEN, &headers),
            ),
        ] {
            assert_eq!(action, FailoverAction::Relay, "{name} must relay a 403");
        }
    }

    /// Reset every provider's round-robin counter, so the next sessionless
    /// selection starts at slot 0.
    fn restart_round_robin(pool: &AccountPool) {
        pool.rr.lock().unwrap().clear();
    }

    /// The account `spread` places an unbound session on when every identity
    /// is healthy: the representative with the highest rendezvous score.
    fn spread_placement(provider: &str, accounts: &[AccountConfig], session: &str) -> usize {
        collapse_representatives(provider, accounts)
            .into_iter()
            .rev()
            .max_by_key(|&index| session_score(session, account_identity(&accounts[index])))
            .expect("non-empty pool")
    }

    #[test]
    fn session_selection_is_stable_and_spreads_across_sessions() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let first = pool.select_order("anthropic", &accounts, Some("session-a"), None, None);
        assert_eq!(
            first,
            pool.select_order("anthropic", &accounts, Some("session-a"), None, None)
        );
        assert_eq!(
            first[0],
            spread_placement("anthropic", &accounts, "session-a"),
            "an unbound session leads with its highest rendezvous weight"
        );
        assert_eq!(first[0], session_ranking("session-a", &accounts)[0]);

        let starts = (0..64)
            .map(|id| {
                pool.select_order(
                    "anthropic",
                    &accounts,
                    Some(&format!("session-{id}")),
                    None,
                    None,
                )[0]
            })
            .collect::<HashSet<_>>();
        assert!(starts.len() > 1);
    }

    #[test]
    fn blank_uuid_falls_back_to_name_instead_of_coalescing() {
        // uuid = "" (or all-whitespace) must not coalesce distinct accounts the
        // way a real shared uuid does — it is treated as absent, like `None`.
        let empty_a = account_with_uuid("empty-a", "");
        let empty_b = account_with_uuid("empty-b", "   ");
        assert_eq!(account_identity(&empty_a), "empty-a");
        assert_eq!(account_identity(&empty_b), "empty-b");

        let pool = AccountPool::new();
        let accounts = vec![empty_a, empty_b];
        let order = pool.select_order("anthropic", &accounts, Some("session"), None, None);
        assert_eq!(order.len(), 2);
    }

    #[test]
    fn same_identity_is_one_selection_candidate() {
        let pool = AccountPool::new();
        let accounts = vec![
            account_with_uuid("alias-a", "shared"),
            account_with_uuid("alias-b", "shared"),
            account_with_uuid("other", "other"),
        ];

        let order = pool.select_order("anthropic", &accounts, Some("session"), None, None);
        assert_eq!(order.len(), 2);
        assert_eq!(
            order
                .iter()
                .map(|&index| account_identity(&accounts[index]))
                .collect::<HashSet<_>>()
                .len(),
            2
        );
        assert_eq!(order.iter().filter(|&&index| index < 2).count(), 1);
    }

    #[test]
    fn shared_identity_cooldown_applies_to_aliases_and_sorts_last() {
        let pool = AccountPool::new();
        let accounts = vec![
            account_with_uuid("alias-a", "shared"),
            account_with_uuid("alias-b", "shared"),
            account_with_uuid("other", "other"),
        ];
        pool.cooldown(
            "anthropic",
            &accounts[0],
            Duration::from_secs(60),
            "transport",
        );

        let snapshots = pool.snapshot("anthropic", &accounts, None, None);
        for snapshot in &snapshots[..2] {
            assert!(snapshot.has_state);
            assert!(!snapshot.available);
            assert!(snapshot.cooldown_secs_remaining.is_some());
        }
        let order = pool.select_order("anthropic", &accounts, Some("session"), None, None);
        assert_eq!(account_identity(&accounts[order[0]]), "other");
        assert_eq!(
            account_identity(&accounts[*order.last().unwrap()]),
            "shared"
        );
    }

    #[test]
    fn shared_identity_quota_is_visible_on_every_alias() {
        let pool = AccountPool::new();
        let accounts = vec![
            account_with_uuid("alias-a", "shared"),
            account_with_uuid("alias-b", "shared"),
        ];
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );

        let snapshots = pool.snapshot("anthropic", &accounts, None, None);
        assert!(snapshots.iter().all(|snapshot| snapshot.near_quota));
        assert!(snapshots
            .iter()
            .all(|snapshot| snapshot.utilization_5h == Some(0.99)));
    }

    #[test]
    fn alias_changes_do_not_move_a_sticky_identity() {
        let pool = AccountPool::new();
        let base = vec![
            account_with_uuid("primary", "shared"),
            account_with_uuid("other", "other"),
        ];
        let expanded = vec![
            account_with_uuid("primary", "shared"),
            account_with_uuid("primary-alias", "shared"),
            account_with_uuid("other", "other"),
        ];

        for session in ["sticky-a", "sticky-b", "sticky-c"] {
            let base_order = pool.select_order("anthropic", &base, Some(session), None, None);
            let expanded_order =
                pool.select_order("anthropic", &expanded, Some(session), None, None);
            assert_eq!(
                account_identity(&base[base_order[0]]),
                account_identity(&expanded[expanded_order[0]])
            );
        }
    }

    #[test]
    fn verified_identity_shares_state_across_upstreams() {
        let pool = AccountPool::new();
        let first = account_with_uuid("explicit", "shared-uuid");
        let second = account_with_uuid("scanned", "shared-uuid");
        pool.cooldown("primary", &first, Duration::from_secs(60), "transport");

        let snapshot = pool.snapshot("secondary", &[second], None, None);
        assert!(snapshot[0].has_state);
        assert!(!snapshot[0].available);
        assert!(snapshot[0].cooldown_secs_remaining.is_some());
    }

    #[test]
    fn store_reference_and_store_scan_share_name_fallback() {
        let pool = AccountPool::new();
        let mut reference = account("acct-1");
        reference.store_entry = true;
        reference.store_family = Some(StoreFamily::Claude);
        let scanned = reference.clone();
        pool.note_quota(
            "explicit-upstream",
            &reference,
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );

        let snapshot = pool.snapshot("whole-store", &[scanned], None, None);
        assert!(snapshot[0].near_quota);
        assert_eq!(snapshot[0].utilization_5h, Some(0.99));
    }

    #[test]
    fn uuidless_inline_name_fallback_is_upstream_scoped() {
        let pool = AccountPool::new();
        let first = account("same-name");
        let second = account("same-name");
        pool.cooldown("primary", &first, Duration::from_secs(60), "transport");

        let snapshot = pool.snapshot("secondary", &[second], None, None);
        assert!(!snapshot[0].has_state);
        assert!(snapshot[0].available);
    }

    #[test]
    fn accounts_without_uuid_remain_distinct() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let order = pool.select_order("anthropic", &accounts, Some("session"), None, None);
        assert_eq!(order.len(), accounts.len());
        assert_eq!(order.iter().copied().collect::<HashSet<_>>().len(), 2);
    }

    #[test]
    fn representative_prefers_enabled_then_priority_then_first_seen() {
        let mut disabled = account_with_uuid("disabled", "shared");
        disabled.disabled = true;
        disabled.priority = 1;
        let mut preferred = account_with_uuid("preferred", "shared");
        preferred.priority = 10;
        let mut later = account_with_uuid("later", "shared");
        later.priority = 10;
        let other = account_with_uuid("other", "other");
        let accounts = vec![disabled, preferred, later, other];

        assert_eq!(collapse_representatives("anthropic", &accounts), vec![1, 3]);

        let mut all_disabled = accounts;
        for account in &mut all_disabled[..3] {
            account.disabled = true;
        }
        let pool = AccountPool::new();
        let order = pool.select_order("anthropic", &all_disabled, Some("session"), None, None);
        assert_eq!(order, vec![3]);
    }

    #[test]
    fn round_robin_advances_over_distinct_identities() {
        let pool = AccountPool::new();
        let accounts = vec![
            account_with_uuid("alias-a", "shared"),
            account_with_uuid("alias-b", "shared"),
            account_with_uuid("other", "other"),
        ];

        let starts = (0..3)
            .map(|_| {
                let order = pool.select_order("anthropic", &accounts, None, None, None);
                account_identity(&accounts[order[0]])
            })
            .collect::<Vec<_>>();
        assert_eq!(starts, vec!["shared", "other", "shared"]);
    }

    #[test]
    fn refresh_locks_are_shared_by_identity() {
        let pool = AccountPool::new();
        let first = account_with_uuid("alias-a", "shared");
        let second = account_with_uuid("alias-b", "shared");
        assert!(Arc::ptr_eq(
            &pool.refresh_lock("anthropic", &first),
            &pool.refresh_lock("anthropic", &second)
        ));
    }

    #[test]
    fn healthy_under_threshold_sticky_account_stays_first() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let session = "healthy-sticky";
        let first = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = first[0];
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.97".to_string(),
            )]),
        );
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(session), None, None),
            first
        );
    }

    #[test]
    fn near_quota_sticky_rotates_to_fresh_account() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let session = "quota-sticky";
        let original = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = original[0];
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.98".to_string(),
            )]),
        );
        let rotated = pool.select_order("anthropic", &accounts, Some(session), None, None);
        assert_ne!(rotated[0], sticky);
        assert_eq!(rotated.last(), Some(&sticky));
    }

    #[test]
    fn snapshot_reports_health_for_seen_accounts() {
        let pool = AccountPool::new();
        let accounts = vec![
            account("seen-near"),
            account("seen-cool"),
            account("unseen"),
        ];

        // One account near its 5h quota, one on cooldown; the third is never
        // touched, so it must report as an unseen, available slot.
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );
        pool.cooldown(
            "anthropic",
            &accounts[1],
            Duration::from_secs(45),
            "transport",
        );

        let snaps = pool.snapshot("anthropic", &accounts, None, None);
        assert_eq!(snaps.len(), 3);

        let near = &snaps[0];
        assert!(near.has_state);
        assert!(near.near_quota);
        assert!(!near.available, "a near-quota account is not available");
        assert!(near.utilization_5h.unwrap() > 0.98);

        let cool = &snaps[1];
        assert!(cool.has_state);
        assert!(!cool.available, "a cooling account is not available");
        assert!(cool.cooldown_secs_remaining.unwrap() > 0);

        let unseen = &snaps[2];
        assert!(!unseen.has_state);
        assert!(unseen.available);
        assert!(unseen.cooldown_secs_remaining.is_none());
    }

    #[test]
    fn codex_weekly_header_group_maps_by_window_minutes() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        let reset = unix_now() + 508_740;
        let headers = quota_headers(&[
            ("x-codex-primary-used-percent", "26".to_string()),
            ("x-codex-primary-window-minutes", "10080".to_string()),
            ("x-codex-primary-reset-at", reset.to_string()),
            ("x-codex-primary-reset-after-seconds", "508740".to_string()),
            ("x-codex-secondary-used-percent", "0".to_string()),
            ("x-codex-secondary-window-minutes", "0".to_string()),
            ("x-codex-secondary-reset-at", String::new()),
            ("x-codex-plan-type", "pro".to_string()),
            ("x-codex-active-limit", "premium".to_string()),
        ]);

        pool.note_codex_quota("codex", &accounts[0], &headers);

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert!(snaps[0].has_state);
        assert_eq!(snaps[0].utilization_7d, Some(0.26));
        assert_eq!(snaps[0].reset_7d, Some(reset));
        assert_eq!(snaps[0].utilization_5h, None);
        assert_eq!(snaps[0].utilization_7d_oi, None);
    }

    #[test]
    fn codex_quota_uses_stable_uuid_identity() {
        let pool = AccountPool::new();
        let accounts = vec![account_with_uuid("pro", "account-uuid")];
        let headers = quota_headers(&[
            ("x-codex-primary-used-percent", "40".to_string()),
            ("x-codex-primary-window-minutes", "300".to_string()),
        ]);

        pool.note_codex_quota("codex", &accounts[0], &headers);

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert!(snaps[0].has_state);
        assert_eq!(snaps[0].utilization_5h, Some(0.4));
    }

    /// The websocket transport's `codex.rate_limits` event carries the same two
    /// windows the headers do, so both must land with their resets.
    #[test]
    fn codex_rate_limits_event_records_both_windows() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        let weekly_reset = unix_now() + 508_740;
        let five_hour_reset = unix_now() + 3_600;
        let event = serde_json::json!({
            "type": "codex.rate_limits",
            "rate_limits": {
                "primary": {
                    "used_percent": 26,
                    "window_minutes": 10080,
                    "reset_at": weekly_reset,
                },
                "secondary": {
                    "used_percent": 40,
                    "window_minutes": 300,
                    "reset_at": five_hour_reset,
                },
            },
        });

        pool.note_codex_rate_limits("codex", &accounts[0], &event);

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert!(snaps[0].has_state);
        assert_eq!(snaps[0].utilization_7d, Some(0.26));
        assert_eq!(snaps[0].reset_7d, Some(weekly_reset));
        assert_eq!(snaps[0].utilization_5h, Some(0.4));
        assert_eq!(snaps[0].reset_5h, Some(five_hour_reset));
    }

    /// `window_minutes` identifies a window's bucket; `primary`/`secondary` is
    /// only a position, so swapping the two must not swap the recorded windows.
    #[test]
    fn codex_rate_limits_event_maps_by_minutes_not_position() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        let event = serde_json::json!({
            "rate_limits": {
                "primary": {"used_percent": 40, "window_minutes": 300},
                "secondary": {"used_percent": 26, "window_minutes": 10080},
            },
        });

        pool.note_codex_rate_limits("codex", &accounts[0], &event);

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert_eq!(snaps[0].utilization_5h, Some(0.4));
        assert_eq!(snaps[0].utilization_7d, Some(0.26));
    }

    /// A missing `rate_limits`, a null window, an unrecognized duration, or an
    /// out-of-range percentage leaves the affected window alone — and must not
    /// disturb a window an earlier observation already recorded.
    #[test]
    fn codex_rate_limits_event_ignores_unusable_windows() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        pool.note_codex_rate_limits(
            "codex",
            &accounts[0],
            &serde_json::json!({
                "rate_limits": {"primary": {"used_percent": 26, "window_minutes": 10080}},
            }),
        );

        for event in [
            serde_json::json!({"type": "codex.rate_limits"}),
            serde_json::json!({"rate_limits": {"primary": null, "secondary": null}}),
            serde_json::json!({
                "rate_limits": {"primary": {"used_percent": 75, "window_minutes": 1440}},
            }),
            serde_json::json!({
                "rate_limits": {"primary": {"used_percent": 150, "window_minutes": 300}},
            }),
        ] {
            pool.note_codex_rate_limits("codex", &accounts[0], &event);
        }

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert_eq!(snaps[0].utilization_5h, None);
        assert_eq!(
            snaps[0].utilization_7d,
            Some(0.26),
            "an unusable event must not clear an earlier observation"
        );
    }

    #[test]
    fn codex_five_hour_header_group_maps_by_window_minutes() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        let headers = quota_headers(&[
            ("x-codex-primary-used-percent", "40".to_string()),
            ("x-codex-primary-window-minutes", "300".to_string()),
        ]);

        pool.note_codex_quota("codex", &accounts[0], &headers);

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert!(snaps[0].has_state);
        assert_eq!(snaps[0].utilization_5h, Some(0.4));
        assert_eq!(snaps[0].utilization_7d, None);
    }

    #[test]
    fn codex_unmatched_window_is_ignored() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        let headers = quota_headers(&[
            ("x-codex-primary-used-percent", "75.0".to_string()),
            ("x-codex-primary-window-minutes", "1440".to_string()),
        ]);

        pool.note_codex_quota("codex", &accounts[0], &headers);

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert!(snaps[0].has_state);
        assert_eq!(snaps[0].utilization_5h, None);
        assert_eq!(snaps[0].utilization_7d, None);
    }

    #[test]
    fn codex_missing_reset_preserves_prior_reset() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        let reset = unix_now() + 3_600;
        pool.note_codex_quota(
            "codex",
            &accounts[0],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "40".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
                ("x-codex-primary-reset-at", reset.to_string()),
            ]),
        );

        let before_second_call = unix_now();
        pool.note_codex_quota(
            "codex",
            &accounts[0],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "41".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
            ]),
        );

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert_eq!(snaps[0].utilization_5h, Some(0.41));
        assert_eq!(snaps[0].reset_5h, Some(reset));

        let entries = pool.entries.lock().unwrap();
        let observed_at_5h = entries
            .get(&account_key("codex", &accounts[0]))
            .unwrap()
            .quota
            .observed_at_5h;
        assert!(
            observed_at_5h.is_some_and(|at| at >= before_second_call),
            "the second call's utilization-only headers still stamp observed_at_5h"
        );
    }

    #[test]
    fn codex_missing_reset_stamps_observation_time() {
        // Both bucket arms stamp their observed_at unconditionally, even when
        // neither carries a reset header at all — not just on a later call
        // that already has a prior reset to preserve (that's
        // `codex_missing_reset_preserves_prior_reset`).
        let pool = AccountPool::new();
        let accounts = [account("pro")];
        let before = unix_now();
        pool.note_codex_quota(
            "codex",
            &accounts[0],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "10".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
                ("x-codex-secondary-used-percent", "20".to_string()),
                ("x-codex-secondary-window-minutes", "10080".to_string()),
            ]),
        );

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("codex", &accounts[0]))
            .unwrap()
            .quota;
        assert!(quota.reset_5h.is_none());
        assert!(quota.reset_7d.is_none());
        assert!(
            quota.observed_at_5h.is_some_and(|at| at >= before),
            "the 5h bucket stamps observed_at even without a reset header"
        );
        assert!(
            quota.observed_at_7d.is_some_and(|at| at >= before),
            "the 7d bucket stamps observed_at even without a reset header"
        );
    }

    #[test]
    fn anthropic_aggregate_status_survives_stale_restored_reset() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "anthropic-aggregate-after-restore";
        let initial = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = initial[0];
        let future_reset = unix_now() + 3_600;
        pool.import_quotas([(
            account_key("anthropic", &accounts[sticky]),
            QuotaState {
                utilization_5h: Some(0.1),
                reset_5h: Some(future_reset),
                observed_at_5h: Some(unix_now()),
                ..Default::default()
            },
        )]);

        // Model the restored window reaching its reset after import. The
        // aggregate status below is then captured through the public header
        // path while the old per-window reset remains in the health entry.
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            entries
                .get_mut(&account_key("anthropic", &accounts[sticky]))
                .expect("restored account exists")
                .quota
                .reset_5h = Some(unix_now().saturating_sub(1));
        }
        let before_status = unix_now();
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[("anthropic-ratelimit-unified-status", "rejected".to_string())]),
        );

        let order = pool.select_order("anthropic", &accounts, Some(session), None, None);
        assert_ne!(
            order[0], sticky,
            "a fresh aggregate rejection remains selection-relevant after restore"
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &accounts[sticky]))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.reset_5h, None);
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        assert!(quota
            .observed_at_status
            .is_some_and(|at| at >= before_status));
    }

    #[test]
    fn codex_aggregate_status_survives_stale_restored_reset() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "codex-aggregate-after-restore";
        let initial = pool.select_order("codex", &accounts, Some(session), None, None);
        let sticky = initial[0];
        let future_reset = unix_now() + 3_600;
        pool.import_quotas([(
            account_key("codex", &accounts[sticky]),
            QuotaState {
                utilization_5h: Some(0.1),
                reset_5h: Some(future_reset),
                observed_at_5h: Some(unix_now()),
                ..Default::default()
            },
        )]);

        // Model the restored window reaching its reset after import, then
        // record Codex's aggregate reached-type status through its public path.
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            entries
                .get_mut(&account_key("codex", &accounts[sticky]))
                .expect("restored account exists")
                .quota
                .reset_5h = Some(unix_now().saturating_sub(1));
        }
        let before_status = unix_now();
        pool.note_codex_quota(
            "codex",
            &accounts[sticky],
            &quota_headers(&[("x-codex-rate-limit-reached-type", "weekly".to_string())]),
        );

        let order = pool.select_order("codex", &accounts, Some(session), None, None);
        assert_eq!(
            order[0], sticky,
            "Codex's display-only weekly status does not rotate the sticky account"
        );
        let snapshots = pool.snapshot("codex", &accounts, None, None);
        let sticky_snapshot = snapshots
            .iter()
            .find(|snapshot| snapshot.name == accounts[sticky].name)
            .expect("sticky account snapshot exists");
        assert!(!sticky_snapshot.near_quota);
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("codex", &accounts[sticky]))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.reset_5h, None);
        assert_eq!(quota.status.as_deref(), Some("weekly"));
        assert!(quota
            .observed_at_status
            .is_some_and(|at| at >= before_status));
    }

    #[test]
    fn codex_write_sweeps_a_passed_reset_before_replacing_utilization() {
        let pool = AccountPool::new();
        let account = account("codex-sweep");
        let now = unix_now();
        pool.note_codex_quota(
            "codex",
            &account,
            &quota_headers(&[
                ("x-codex-primary-used-percent", "40".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
                ("x-codex-primary-reset-at", (now + 3_600).to_string()),
                ("x-codex-rate-limit-reached-type", "rejected".to_string()),
            ]),
        );
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("codex", &account))
                .unwrap()
                .quota;
            // Model an old, unstamped aggregate from before independent
            // aggregate freshness existed, then pass the 5-hour reset before
            // the next Codex response replaces the utilization.
            quota.observed_at_status = None;
            quota.reset_5h = Some(now.saturating_sub(1));
        }

        pool.note_codex_quota(
            "codex",
            &account,
            &quota_headers(&[
                ("x-codex-primary-used-percent", "20".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
            ]),
        );

        let quota = pool
            .raw_quota_for_test(&account_key("codex", &account))
            .unwrap()
            .1;
        assert_eq!(quota.status, None);
        assert_eq!(quota.utilization_5h, Some(0.2));
        assert_eq!(quota.reset_5h, None);
    }

    #[test]
    fn generic_fresh_resetless_utilization_replaces_expired_reset() {
        let pool = AccountPool::new();
        let account = account("anthropic-account");
        let before = unix_now();
        pool.import_quotas([(
            account_key("anthropic", &account),
            QuotaState {
                utilization_5h: Some(0.91),
                reset_5h: Some(before.saturating_sub(1)),
                observed_at_5h: Some(before),
                ..Default::default()
            },
        )]);

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.42".to_string(),
            )]),
        );
        let order = pool.select_order(
            "anthropic",
            std::slice::from_ref(&account),
            None,
            None,
            None,
        );
        assert_eq!(order, [0]);

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, Some(0.42));
        assert_eq!(quota.reset_5h, None);
        assert!(quota.observed_at_5h.is_some_and(|at| at >= before));
    }

    #[test]
    fn codex_fresh_resetless_utilization_replaces_expired_reset() {
        let pool = AccountPool::new();
        let account = account("codex-account");
        let before = unix_now();
        pool.import_quotas([(
            account_key("codex", &account),
            QuotaState {
                utilization_5h: Some(0.91),
                reset_5h: Some(before.saturating_sub(1)),
                observed_at_5h: Some(before),
                ..Default::default()
            },
        )]);

        pool.note_codex_quota(
            "codex",
            &account,
            &quota_headers(&[
                ("x-codex-primary-used-percent", "42".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
            ]),
        );
        let order = pool.select_order("codex", std::slice::from_ref(&account), None, None, None);
        assert_eq!(order, [0]);

        let entries = pool.entries.lock().unwrap();
        let quota = &entries.get(&account_key("codex", &account)).unwrap().quota;
        assert_eq!(quota.utilization_5h, Some(0.42));
        assert_eq!(quota.reset_5h, None);
        assert!(quota.observed_at_5h.is_some_and(|at| at >= before));
    }

    #[test]
    fn generic_status_only_observation_replaces_expired_reset() {
        let pool = AccountPool::new();
        let account = account("status-account");
        let before = unix_now();
        pool.import_quotas([(
            account_key("anthropic", &account),
            QuotaState {
                reset_5h: Some(before.saturating_sub(1)),
                status_5h: Some("allowed".to_string()),
                observed_at_5h: Some(before),
                ..Default::default()
            },
        )]);

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(QUOTA_STATUS_HEADERS[0], "rejected".to_string())]),
        );
        let order = pool.select_order(
            "anthropic",
            std::slice::from_ref(&account),
            None,
            None,
            None,
        );
        assert_eq!(order, [0]);

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.status_5h.as_deref(), Some("rejected"));
        assert_eq!(quota.reset_5h, None);
        assert!(quota.observed_at_status_5h.is_some_and(|at| at >= before));
    }

    #[test]
    fn generic_fresh_resetless_utilization_preserves_future_reset() {
        let pool = AccountPool::new();
        let account = account("future-reset-account");
        let before = unix_now();
        let reset = before + 3_600;
        pool.import_quotas([(
            account_key("anthropic", &account),
            QuotaState {
                utilization_5h: Some(0.2),
                reset_5h: Some(reset),
                observed_at_5h: Some(before),
                ..Default::default()
            },
        )]);

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.42".to_string(),
            )]),
        );
        pool.select_order(
            "anthropic",
            std::slice::from_ref(&account),
            None,
            None,
            None,
        );

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, Some(0.42));
        assert_eq!(quota.reset_5h, Some(reset));
    }

    #[test]
    fn generic_reset_only_header_updates_metadata_without_observation() {
        let pool = AccountPool::new();
        let account = account("metadata-account");
        let reset = unix_now() + 3_600;
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[("anthropic-ratelimit-unified-5h-reset", reset.to_string())]),
        );
        pool.select_order(
            "anthropic",
            std::slice::from_ref(&account),
            None,
            None,
            None,
        );

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.reset_5h, Some(reset));
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.observed_at_5h, None);
    }

    #[test]
    fn codex_reset_only_header_updates_metadata_without_observation() {
        let pool = AccountPool::new();
        let account = account("codex-metadata-account");
        let reset = unix_now() + 3_600;
        pool.note_codex_quota(
            "codex",
            &account,
            &quota_headers(&[
                ("x-codex-primary-window-minutes", "300".to_string()),
                ("x-codex-primary-reset-at", reset.to_string()),
            ]),
        );
        pool.select_order("codex", std::slice::from_ref(&account), None, None, None);

        let entries = pool.entries.lock().unwrap();
        let quota = &entries.get(&account_key("codex", &account)).unwrap().quota;
        assert_eq!(quota.reset_5h, Some(reset));
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.observed_at_5h, None);
    }

    #[test]
    fn codex_invalid_utilization_is_ignored() {
        for utilization in ["NaN", "-1", "101"] {
            let pool = AccountPool::new();
            let accounts = vec![account("pro")];
            let headers = quota_headers(&[
                ("x-codex-primary-used-percent", utilization.to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
            ]);

            pool.note_codex_quota("codex", &accounts[0], &headers);

            let snaps = pool.snapshot("codex", &accounts, None, None);
            assert!(snaps[0].has_state);
            assert_eq!(snaps[0].utilization_5h, None);
        }
    }

    #[test]
    fn codex_rejection_status_is_recorded_for_display_only() {
        let pool = AccountPool::new();
        let accounts = vec![account("pro")];
        pool.note_codex_quota(
            "codex",
            &accounts[0],
            &quota_headers(&[("x-codex-rate-limit-reached-type", "weekly".to_string())]),
        );

        let snaps = pool.snapshot("codex", &accounts, None, None);
        assert_eq!(snaps[0].status.as_deref(), Some("weekly"));
    }

    #[test]
    fn codex_quota_rotates_off_near_quota_sticky_account() {
        // Issue #195: the recorded x-codex-* windows are no longer display-only —
        // an exhausted sticky account proactively yields to the other account
        // even without [server.pool] tuning (legacy 0.98 hard threshold).
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "codex-quota-aware";
        let initial = pool.select_order("codex", &accounts, Some(session), None, None);
        let sticky = initial[0];
        pool.note_codex_quota(
            "codex",
            &accounts[sticky],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "100".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
            ]),
        );

        let order = pool.select_order("codex", &accounts, Some(session), None, None);
        assert_eq!(order.len(), 2);
        assert_ne!(order[0], sticky, "exhausted sticky account must yield");
        assert_eq!(order[1], sticky, "near-quota account stays as fallback");
    }

    #[test]
    fn codex_quota_under_threshold_keeps_sticky_account() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "codex-quota-under";
        let initial = pool.select_order("codex", &accounts, Some(session), None, None);
        let sticky = initial[0];
        pool.note_codex_quota(
            "codex",
            &accounts[sticky],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "50".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
            ]),
        );

        assert_eq!(
            pool.select_order("codex", &accounts, Some(session), None, None),
            initial
        );
    }

    #[test]
    fn account_reenters_selection_after_reset_passes() {
        // Regression: a sticky account exhausted with a future reset must
        // rejoin the head of selection once that reset has actually passed —
        // the pre-fix bug left reset-carrying marks stuck too, not just
        // reset-less ones, whenever the mark outlived its own reset.
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "reenter-reset-passes";
        let initial = pool.select_order("codex", &accounts, Some(session), None, None);
        let sticky = initial[0];
        let reset = unix_now() + 3_600;
        pool.note_codex_quota(
            "codex",
            &accounts[sticky],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "100".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
                ("x-codex-primary-reset-at", reset.to_string()),
            ]),
        );
        let yielded = pool.select_order("codex", &accounts, Some(session), None, None);
        assert_ne!(
            yielded[0], sticky,
            "an exhausted account yields while its reset is still future"
        );

        // Rewind the reset into the past directly — this is the state the
        // account would be in once upstream's window has actually reset, with
        // no need to sleep in the test.
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .get_mut(&account_key("codex", &accounts[sticky]))
                .unwrap();
            health.quota.reset_5h = Some(unix_now() - 1);
        }

        let recovered = pool.select_order("codex", &accounts, Some(session), None, None);
        assert_eq!(
            recovered[0], sticky,
            "the account re-enters selection once its reset has passed"
        );
        let snaps = pool.snapshot("codex", &accounts, None, None);
        let sticky_snap = snaps
            .iter()
            .find(|snap| snap.name == accounts[sticky].name)
            .unwrap();
        assert!(
            sticky_snap.available,
            "the recovered account is available again"
        );
    }

    #[test]
    fn account_reenters_selection_after_reset_less_mark_ages_out() {
        // Reproduces the incident this change fixes: a deployed multi-account
        // codex pool recorded a valid window-minutes group with utilization
        // above threshold but a blank reset-at header, so no reset instant was
        // ever captured and the near-quota mark never expired on its own.
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.80),
            ..Default::default()
        };
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "reenter-reset-less";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        pool.note_codex_quota(
            "codex",
            &accounts[sticky],
            &quota_headers(&[
                ("x-codex-primary-used-percent", "84".to_string()),
                ("x-codex-primary-window-minutes", "300".to_string()),
                ("x-codex-primary-reset-at", String::new()),
            ]),
        );
        let yielded = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_ne!(
            yielded[0], sticky,
            "the near-quota account yields immediately"
        );

        // Rewind the observation past the 5h window length — no restart and no
        // real time passage needed, just the state one window length later
        // would look like.
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .get_mut(&account_key("codex", &accounts[sticky]))
                .unwrap();
            health.quota.observed_at_5h = Some(unix_now() - WINDOW_5H_SECS);
        }

        let recovered = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            recovered[0], sticky,
            "the reset-less mark ages out and the account re-enters selection"
        );
    }

    #[test]
    fn try_admit_caps_concurrency_and_force_bypasses() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        let first = pool
            .clone()
            .try_admit("codex", &acc, 2, false)
            .expect("first admission fits the initial allowance");
        let second = pool
            .clone()
            .try_admit("codex", &acc, 2, false)
            .expect("second admission fits the initial allowance");
        assert!(
            pool.clone().try_admit("codex", &acc, 2, false).is_none(),
            "a saturated identity defers further admissions"
        );
        let forced = pool
            .clone()
            .try_admit("codex", &acc, 2, true)
            .expect("force admits past the allowance for the last candidate");
        drop((first, second, forced));
    }

    #[test]
    fn admit_candidate_rotates_when_saturated_and_forces_the_last() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        assert!(
            matches!(pool.admit_candidate("codex", &acc, None, 0, 2), Some(None)),
            "disabled gating admits without a guard"
        );
        let first = pool
            .admit_candidate("codex", &acc, Some(1), 0, 2)
            .expect("first admission fits the initial allowance")
            .expect("enabled gating returns a guard");
        assert!(
            pool.admit_candidate("codex", &acc, Some(1), 0, 2).is_none(),
            "a saturated identity rotates a non-final candidate"
        );
        let forced = pool
            .admit_candidate("codex", &acc, Some(1), 1, 2)
            .expect("the final candidate is always admitted")
            .expect("forced admission still holds a guard");
        drop((first, forced));
    }

    #[test]
    fn admission_release_frees_the_slot() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        let guard = pool.clone().try_admit("codex", &acc, 1, false).unwrap();
        assert!(pool.clone().try_admit("codex", &acc, 1, false).is_none());
        drop(guard);
        assert!(
            pool.clone().try_admit("codex", &acc, 1, false).is_some(),
            "a released slot admits the next request"
        );
    }

    #[test]
    fn admission_is_shared_across_aliases_of_one_identity() {
        let pool = Arc::new(AccountPool::new());
        let alias_a = account_with_uuid("alias-a", "shared");
        let alias_b = account_with_uuid("alias-b", "shared");
        let guard = pool.clone().try_admit("codex", &alias_a, 1, false).unwrap();
        assert!(
            pool.clone()
                .try_admit("codex", &alias_b, 1, false)
                .is_none(),
            "aliases of one upstream identity share the admission gate"
        );
        drop(guard);
    }

    #[test]
    fn successful_responses_double_admission_allowance() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        let guard = pool.clone().try_admit("codex", &acc, 1, false).unwrap();
        assert!(pool.clone().try_admit("codex", &acc, 1, false).is_none());
        pool.mark_healthy("codex", &acc, true);
        let second = pool
            .clone()
            .try_admit("codex", &acc, 1, false)
            .expect("a successful response doubles the allowance");
        assert!(pool.clone().try_admit("codex", &acc, 1, false).is_none());
        drop((guard, second));
    }

    #[test]
    fn relayed_client_errors_do_not_grow_admission_allowance() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        let guard = pool.clone().try_admit("codex", &acc, 1, false).unwrap();
        pool.mark_healthy("codex", &acc, false);
        assert!(
            pool.clone().try_admit("codex", &acc, 1, false).is_none(),
            "a relayed client error must not grow the slow-start allowance"
        );
        drop(guard);
    }

    #[test]
    fn cooldown_restarts_the_admission_ramp() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        let guard = pool.clone().try_admit("codex", &acc, 1, false).unwrap();
        pool.mark_healthy("codex", &acc, true);
        pool.mark_healthy("codex", &acc, true);
        pool.cooldown("codex", &acc, Duration::from_secs(1), "rate_limit");
        assert!(
            pool.clone().try_admit("codex", &acc, 1, false).is_none(),
            "after a cooldown the ramp restarts at the initial allowance"
        );
        drop(guard);
    }

    #[test]
    fn idle_identity_reenters_slow_start() {
        let pool = Arc::new(AccountPool::new());
        let acc = account("a");
        let guard = pool.clone().try_admit("codex", &acc, 2, false).unwrap();
        pool.mark_healthy("codex", &acc, true);
        drop(guard);
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .get_mut(&account_key("codex", &acc))
                .expect("admitted identity has an entry");
            // Backdate the last activity beyond the idle-reset horizon; `None`
            // (an impossibly early instant) also counts as idle.
            health.ramp_last_activity = Instant::now().checked_sub(RAMP_IDLE_RESET);
        }
        let first = pool.clone().try_admit("codex", &acc, 2, false).unwrap();
        let second = pool.clone().try_admit("codex", &acc, 2, false).unwrap();
        assert!(
            pool.clone().try_admit("codex", &acc, 2, false).is_none(),
            "an idle identity re-enters slow start at the initial allowance"
        );
        drop((first, second));
    }

    #[test]
    fn forget_identity_is_store_family_scoped() {
        let pool = AccountPool::new();
        let mut anthropic = account("main");
        anthropic.store_family = Some(StoreFamily::Claude);
        anthropic.store_entry = true;
        let mut codex = account("main");
        codex.store_family = Some(StoreFamily::Chatgpt);
        codex.store_entry = true;
        pool.cooldown(
            "anthropic",
            &anthropic,
            Duration::from_secs(60),
            "transport",
        );
        pool.cooldown("codex", &codex, Duration::from_secs(60), "transport");
        let old_codex_lock = pool.refresh_lock("codex", &codex);
        let anthropic_lock = pool.refresh_lock("anthropic", &anthropic);

        pool.forget_identity(StoreFamily::Chatgpt, "main", Some("main"));

        let new_codex_lock = pool.refresh_lock("codex", &codex);
        assert!(!Arc::ptr_eq(&old_codex_lock, &new_codex_lock));
        assert!(Arc::ptr_eq(
            &anthropic_lock,
            &pool.refresh_lock("anthropic", &anthropic)
        ));

        assert!(!pool.snapshot("codex", &[codex], None, None)[0].has_state);
        assert!(pool.snapshot("anthropic", &[anthropic], None, None)[0].has_state);
    }

    #[test]
    fn unstamped_account_key_infers_kimi_rather_than_defaulting_to_claude() {
        // `account_key` guesses a store family only when the caller bypassed
        // `resolve_pool_accounts` (which always stamps one). The guess used to
        // be "codex/chatgpt, else Claude", which silently filed a Kimi account
        // under the Claude family — note that `kimi-code`, the preset's own
        // upstream name, does not contain `codex`, so it took the Claude
        // branch, and two same-named store accounts collided on one key.
        //
        // Both accounts are `store_entry`, so their identity is the bare
        // account name with no upstream in it. That makes `store_family` the
        // only component that can distinguish the two keys — an inline account
        // would differ by upstream name alone and prove nothing about family.
        let store_account = |name: &str| AccountConfig {
            store_entry: true,
            ..account(name)
        };
        let kimi = store_account("shared-name");
        let claude = store_account("shared-name");
        assert_eq!(kimi.store_family, None, "the guess only applies unstamped");

        assert_ne!(
            account_key("kimi-code", &kimi),
            account_key("anthropic", &claude),
            "a Kimi account must not share a pool-state key with a Claude account of the same name"
        );

        // The stamped family still wins over the upstream-name guess.
        let stamped = AccountConfig {
            store_family: Some(StoreFamily::Claude),
            ..store_account("shared-name")
        };
        assert_eq!(
            account_key("kimi-code", &stamped),
            account_key("anthropic", &claude),
            "an explicitly stamped family must override the upstream-name guess"
        );
    }

    #[test]
    fn forget_identity_purges_membership_entries() {
        // `forget_identity` must clear the forgotten key from the membership map
        // too, not just `entries`/`refresh_locks` — otherwise a deleted/rotated
        // account leaves dead `AccountKey`s accumulating there.
        let pool = AccountPool::new();
        let mut codex = account("main");
        codex.store_family = Some(StoreFamily::Chatgpt);
        codex.store_entry = true;
        pool.sync_enabled_accounts("codex", std::slice::from_ref(&codex));
        let key = account_key("codex", &codex);
        assert!(
            pool.memberships
                .lock()
                .unwrap()
                .get("codex")
                .is_some_and(|members| members.contains_key(&key)),
            "sync should have recorded the account in the membership map"
        );

        pool.forget_identity(StoreFamily::Chatgpt, "main", Some("main"));

        assert!(
            !pool
                .memberships
                .lock()
                .unwrap()
                .get("codex")
                .is_some_and(|members| members.contains_key(&key)),
            "forget_identity should purge the forgotten key from the membership map"
        );
    }

    #[test]
    fn under_quota_accounts_sort_by_weekly_reset_with_unknown_first() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c"), account("d")];
        let session = "reset-sort";
        let rotation = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = rotation[0];
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[("anthropic-ratelimit-unified-status", "rejected".to_string())]),
        );
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let resets = [now + 300, now + 100, now + 200];
        for (position, (&index, reset)) in rotation[1..].iter().zip(resets).enumerate() {
            // Leave the first available account's reset unknown.
            if position != 0 {
                pool.note_quota(
                    "anthropic",
                    &accounts[index],
                    &quota_headers(&[("anthropic-ratelimit-unified-7d-reset", reset.to_string())]),
                );
            }
        }
        let selected = pool.select_order("anthropic", &accounts, Some(session), None, None);
        assert_eq!(selected[..3], [rotation[1], rotation[2], rotation[3]]);
        assert_eq!(selected[3], sticky);
    }

    #[test]
    fn fable_uses_oi_bucket_while_other_models_use_shared_weekly_bucket() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let session = "model-aware";
        let rotation = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = rotation[0];
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.25".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d_oi-utilization",
                    "1.0".to_string(),
                ),
            ]),
        );
        assert_eq!(
            pool.select_order(
                "anthropic",
                &accounts,
                Some(session),
                Some("claude-opus-4-8"),
                None,
            )[0],
            sticky
        );
        assert_ne!(
            pool.select_order(
                "anthropic",
                &accounts,
                Some(session),
                Some("CLAUDE-FABLE-5"),
                None,
            )[0],
            sticky
        );
    }

    #[test]
    fn fable_scoped_cooldown_only_defers_fable_requests() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "fable-cooldown";
        let rotation = pool.select_order(
            "anthropic",
            &accounts,
            Some(session),
            Some("claude-sonnet-5"),
            None,
        );
        let sticky = rotation[0];
        let headers = quota_headers(&[(QUOTA_STATUS_HEADERS[2], "rejected".to_string())]);
        assert!(is_fable_scoped_rejection(&headers));
        pool.cooldown_scoped(
            "anthropic",
            &accounts[sticky],
            Duration::from_secs(60),
            "quota",
            CooldownScope::Fable,
        );

        let sonnet_order = pool.select_order(
            "anthropic",
            &accounts,
            Some(session),
            Some("claude-sonnet-5"),
            None,
        );
        assert_eq!(
            sonnet_order[0], sticky,
            "a Fable-only cooldown must leave the sticky account available to Sonnet"
        );
        let sonnet_snapshot = &pool.snapshot(
            "anthropic",
            std::slice::from_ref(&accounts[sticky]),
            Some("claude-sonnet-5"),
            None,
        )[0];
        assert!(sonnet_snapshot.available);
        assert!(sonnet_snapshot.cooldown_fable_secs_remaining.is_some());
        assert_eq!(
            pool.select_order(
                "anthropic",
                &accounts,
                Some(session),
                Some("claude-fable-5"),
                None,
            )
            .last(),
            Some(&sticky),
            "the Fable request must put the cooled account in the tail"
        );
    }

    #[test]
    fn model_cooldown_defers_only_that_model_on_that_account() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "model-cooldown";
        let sticky = pool.select_order("codex", &accounts, Some(session), Some("gpt-x"), None)[0];
        let other = 1 - sticky;
        let key = account_key("codex", &accounts[sticky]);
        pool.entries
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .ramp_allowance = 4;

        // Stored case-insensitively: a refusal for `GPT-X` governs `gpt-x`.
        pool.cooldown_model(
            "codex",
            &accounts[sticky],
            "GPT-X",
            Duration::from_secs(120),
            "model_not_supported",
        );

        assert_eq!(
            pool.select_order("codex", &accounts, Some(session), Some("gpt-x"), None),
            vec![other, sticky],
            "the refused model must skip the cooled account for the uncooled one"
        );
        assert_eq!(
            pool.select_order("codex", &accounts, Some(session), Some("gpt-y"), None)[0],
            sticky,
            "another model on the same account must be unaffected"
        );
        {
            let entries = pool.entries.lock().unwrap();
            let health = &entries[&key];
            assert!(health.observed);
            assert_eq!(health.cooldown_until, None, "no account-wide cooldown");
            assert_eq!(health.ramp_allowance, 4, "the storm-control ramp is kept");
        }

        // Every account cooled for the model: the soonest expiry still leads.
        pool.cooldown_model(
            "codex",
            &accounts[other],
            "gpt-x",
            Duration::from_secs(60),
            "model_not_supported",
        );
        assert_eq!(
            pool.select_order("codex", &accounts, Some(session), Some("gpt-x"), None),
            vec![other, sticky]
        );

        // Expired entries are pruned when the next one lands.
        pool.cooldown_model(
            "codex",
            &accounts[sticky],
            "gpt-x",
            Duration::ZERO,
            "model_not_supported",
        );
        pool.cooldown_model(
            "codex",
            &accounts[sticky],
            "gpt-z",
            Duration::from_secs(60),
            "model_not_supported",
        );
        {
            let entries = pool.entries.lock().unwrap();
            let cooled = entries[&key].model_cooldowns.keys().collect::<Vec<_>>();
            assert_eq!(cooled, vec!["gpt-z"]);
        }

        // Expired entries are also pruned by selection, with no later refusal:
        // a selection for any model drops every lapsed per-model entry.
        pool.cooldown_model(
            "codex",
            &accounts[sticky],
            "gpt-z",
            Duration::ZERO,
            "model_not_supported",
        );
        pool.select_order("codex", &accounts, Some(session), Some("gpt-y"), None);
        let entries = pool.entries.lock().unwrap();
        assert!(
            entries[&key].model_cooldowns.is_empty(),
            "selection must prune expired model cooldowns"
        );
    }

    #[test]
    fn model_cooldowns_are_bounded_for_client_supplied_models() {
        let pool = AccountPool::new();
        let account = account("a");
        let key = account_key("codex", &account);
        // A genuine refusal recorded first survives the burst that fills the map.
        pool.cooldown_model(
            "codex",
            &account,
            "gpt-real",
            Duration::from_secs(60),
            "model_not_supported",
        );
        for index in 0..MAX_MODEL_COOLDOWNS {
            pool.cooldown_model(
                "codex",
                &account,
                &format!("bogus-{index}"),
                Duration::from_secs(60 + index as u64),
                "model_not_supported",
            );
        }
        pool.cooldown_model(
            "codex",
            &account,
            &"x".repeat(MAX_MODEL_COOLDOWN_KEY_BYTES + 1),
            Duration::from_secs(600),
            "model_not_supported",
        );
        let entries = pool.entries.lock().unwrap();
        let cooled = &entries[&key].model_cooldowns;
        assert_eq!(cooled.len(), MAX_MODEL_COOLDOWNS, "live entries are capped");
        assert!(cooled.contains_key("gpt-real"), "an earlier entry is kept");
        assert!(
            !cooled.contains_key(&format!("bogus-{}", MAX_MODEL_COOLDOWNS - 1)),
            "a full map records no new model"
        );
        assert!(
            cooled
                .keys()
                .all(|model| model.len() <= MAX_MODEL_COOLDOWN_KEY_BYTES),
            "an overlong model is not stored"
        );
    }

    #[test]
    fn detects_the_codex_model_entitlement_refusal() {
        let refusal =
            "The 'gpt-6-luna' model is not supported when using Codex with a ChatGPT account.";
        for body in [
            serde_json::json!({ "detail": refusal }),
            serde_json::json!({ "error": { "message": refusal } }),
            serde_json::json!({ "message": refusal }),
            serde_json::json!({ "detail": "The model IS NOT SUPPORTED here" }),
        ] {
            assert!(
                is_codex_model_unsupported(StatusCode::BAD_REQUEST, body.to_string().as_bytes()),
                "must match: {body}"
            );
        }
        let refusal_body = serde_json::json!({ "detail": refusal }).to_string();
        assert!(!is_codex_model_unsupported(
            StatusCode::FORBIDDEN,
            refusal_body.as_bytes()
        ));
        for body in [
            serde_json::json!({ "detail": "Invalid value for 'input'." }).to_string(),
            refusal.to_string(),
            serde_json::json!({ "input": refusal }).to_string(),
            serde_json::json!({ "error": { "code": refusal } }).to_string(),
        ] {
            assert!(
                !is_codex_model_unsupported(StatusCode::BAD_REQUEST, body.as_bytes()),
                "must not match: {body}"
            );
        }
    }

    #[test]
    fn shared_rejection_cooldown_defers_both_model_families() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "shared-cooldown";
        let rotation = pool.select_order(
            "anthropic",
            &accounts,
            Some(session),
            Some("claude-sonnet-5"),
            None,
        );
        let sticky = rotation[0];
        let headers = quota_headers(&[(QUOTA_STATUS_HEADERS[0], "rejected".to_string())]);
        assert!(!is_fable_scoped_rejection(&headers));
        pool.cooldown_scoped(
            "anthropic",
            &accounts[sticky],
            Duration::from_secs(60),
            "quota",
            CooldownScope::Account,
        );

        for model in ["claude-sonnet-5", "claude-fable-5"] {
            assert_eq!(
                pool.select_order("anthropic", &accounts, Some(session), Some(model), None,)
                    .last(),
                Some(&sticky),
                "account-wide cooldown must defer {model}"
            );
        }
    }

    #[test]
    fn refusal_cooldown_keeps_the_longer_window() {
        let pool = AccountPool::new();
        let account = account("a");
        let remaining = || {
            pool.snapshot("anthropic", std::slice::from_ref(&account), None, None)[0]
                .cooldown_secs_remaining
                .expect("cooling")
        };
        pool.cooldown_refusal("anthropic", &account, Duration::from_secs(1000), "refusal");
        let standing =
            pool.cooldown_refusal("anthropic", &account, Duration::from_secs(100), "refusal");
        assert!(
            standing > Duration::from_secs(900),
            "the returned window is the one that stands"
        );
        assert!(
            remaining() > 900,
            "a shorter refusal must not shorten the window"
        );
        pool.cooldown_refusal("anthropic", &account, Duration::from_secs(5000), "refusal");
        assert!(remaining() > 4900, "a longer refusal extends the window");
    }

    #[test]
    fn healthy_mark_clears_cooldowns_at_the_request_scope() {
        let pool = AccountPool::new();
        let account = account("a");
        pool.cooldown_scoped(
            "anthropic",
            &account,
            Duration::from_secs(60),
            "quota",
            CooldownScope::Fable,
        );
        pool.mark_healthy("anthropic", &account, true);
        assert!(
            pool.snapshot("anthropic", std::slice::from_ref(&account), None, None)[0]
                .cooldown_fable_secs_remaining
                .is_some(),
            "a non-Fable success proves nothing about the Fable bucket"
        );

        pool.cooldown("anthropic", &account, Duration::from_secs(60), "transport");
        pool.mark_healthy_scoped("anthropic", &account, true, true);
        let snapshot = &pool.snapshot(
            "anthropic",
            std::slice::from_ref(&account),
            Some("claude-fable-5"),
            None,
        )[0];
        assert!(snapshot.cooldown_secs_remaining.is_none());
        assert!(snapshot.cooldown_fable_secs_remaining.is_none());
    }

    #[test]
    fn per_window_rejections_govern_only_their_models() {
        let account = account("a");
        let now = unix_now();
        let fable_rejected = QuotaState {
            utilization_7d_oi: Some(0.1),
            status_7d_oi: Some("rejected".to_string()),
            ..Default::default()
        };
        let fable = assess_quota(&fable_rejected, &account, true, None, now);
        let sonnet = assess_quota(&fable_rejected, &account, false, None, now);
        assert!(fable.near);
        assert_eq!(fable.headroom, f64::NEG_INFINITY);
        assert!(!sonnet.near);
        assert_eq!(sonnet.headroom, f64::INFINITY);

        let five_hour_rejected = QuotaState {
            status_5h: Some("rejected".to_string()),
            ..Default::default()
        };
        for is_fable in [false, true] {
            let assessment = assess_quota(&five_hour_rejected, &account, is_fable, None, now);
            assert!(assessment.near);
            assert_eq!(assessment.headroom, f64::NEG_INFINITY);
        }
    }

    #[test]
    fn fable_rejection_status_does_not_require_utilization() {
        let account = account("a");
        let quota = QuotaState {
            status_7d_oi: Some("rejected".to_string()),
            ..Default::default()
        };

        let fable = assess_quota(&quota, &account, true, None, unix_now());
        assert!(fable.near);
        assert_eq!(fable.headroom, f64::NEG_INFINITY);

        let non_fable = assess_quota(&quota, &account, false, None, unix_now());
        assert!(!non_fable.near);
        assert_eq!(non_fable.headroom, f64::INFINITY);
    }

    #[test]
    fn shared_weekly_rejection_governs_fable_without_oi_data() {
        let quota = QuotaState {
            status_7d: Some("rejected".to_string()),
            ..Default::default()
        };

        // The shared weekly rejection is unconditional: it governs Fable
        // requests (which have no `7d_oi` data to fall back on here) and
        // ordinary requests alike. Folding this term inside the `is_fable`
        // gate would silently stop non-Fable traffic from ever being marked
        // quota-rejected on a shared weekly rejection.
        for is_fable in [false, true] {
            let assessment = assess_quota(&quota, &account("a"), is_fable, None, unix_now());
            assert!(
                assessment.near,
                "shared 7d rejection governs is_fable={is_fable}"
            );
            assert_eq!(assessment.headroom, f64::NEG_INFINITY);
        }
    }

    #[test]
    fn per_window_status_suppresses_legacy_aggregate_rejection() {
        let quota = QuotaState {
            status: Some("rejected".to_string()),
            status_7d: Some("allowed".to_string()),
            ..Default::default()
        };

        for is_fable in [false, true] {
            let assessment = assess_quota(&quota, &account("a"), is_fable, None, unix_now());
            assert!(!assessment.near);
            assert_eq!(assessment.headroom, f64::INFINITY);
        }
    }

    #[test]
    fn aggregate_rejection_is_a_legacy_fallback_without_window_statuses() {
        let quota = QuotaState {
            status: Some("rejected".to_string()),
            ..Default::default()
        };
        for is_fable in [false, true] {
            let assessment = assess_quota(&quota, &account("a"), is_fable, None, unix_now());
            assert!(assessment.near);
            assert_eq!(assessment.headroom, f64::NEG_INFINITY);
        }
    }

    #[test]
    fn stale_window_clears_only_its_status_and_the_legacy_aggregate() {
        let now = unix_now();
        let mut quota = QuotaState {
            utilization_5h: Some(1.0),
            reset_5h: Some(now),
            utilization_7d: Some(0.4),
            reset_7d: Some(now + 60),
            utilization_7d_oi: Some(0.5),
            reset_7d_oi: Some(now + 120),
            status: Some("rejected".to_string()),
            status_5h: Some("rejected".to_string()),
            status_7d: Some("allowed".to_string()),
            status_7d_oi: Some("rejected".to_string()),
            observed_at_5h: None,
            observed_at_7d: None,
            observed_at_7d_oi: None,
            observed_at_status_5h: Some(now),
            observed_at_status_7d: Some(now),
            observed_at_status_7d_oi: Some(now),
            reset_at_status_5h: Some(now),
            reset_at_status_7d: Some(now + 60),
            reset_at_status_7d_oi: Some(now + 120),
            reset_at_status: None,
            observed_at_status: None,
        };
        expire_stale_quota(&mut quota, now);
        assert_eq!(quota.status_5h, None);
        assert_eq!(quota.status_7d.as_deref(), Some("allowed"));
        assert_eq!(quota.status_7d_oi.as_deref(), Some("rejected"));
        assert_eq!(quota.status, None);

        expire_stale_quota(&mut quota, now + 60);
        assert_eq!(quota.status_7d, None);
        assert_eq!(quota.status_7d_oi.as_deref(), Some("rejected"));
        expire_stale_quota(&mut quota, now + 120);
        assert_eq!(quota.status_7d_oi, None);
    }

    #[test]
    fn reset_less_window_expires_one_window_length_after_observation() {
        let now = unix_now();
        let mut quota = QuotaState {
            utilization_7d: Some(0.9),
            observed_at_7d: Some(now - WINDOW_7D_SECS + 1),
            status: Some("rejected".to_string()),
            observed_at_status: Some(now),
            ..Default::default()
        };
        // One second short of the boundary: the reset-less mark is still alive.
        expire_stale_quota(&mut quota, now);
        assert_eq!(quota.utilization_7d, Some(0.9));
        assert_eq!(quota.observed_at_7d, Some(now - WINDOW_7D_SECS + 1));

        // At the boundary (observed_at + window_len == now), only the stale
        // window is cleared. A stamped aggregate has its own independent cap.
        quota.observed_at_7d = Some(now - WINDOW_7D_SECS);
        expire_stale_quota(&mut quota, now);
        assert_eq!(quota.utilization_7d, None);
        assert_eq!(quota.observed_at_7d, None);
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        assert_eq!(quota.observed_at_status, Some(now));
    }

    #[test]
    fn stale_window_preserves_fresh_stamped_aggregate() {
        let now = unix_now();
        let cases = [
            (
                "5h",
                QuotaState {
                    utilization_5h: Some(0.9),
                    reset_5h: Some(now),
                    ..Default::default()
                },
                false,
            ),
            (
                "7d",
                QuotaState {
                    utilization_7d: Some(0.9),
                    reset_7d: Some(now),
                    ..Default::default()
                },
                false,
            ),
            (
                "7d_oi",
                QuotaState {
                    utilization_7d_oi: Some(0.9),
                    reset_7d_oi: Some(now),
                    ..Default::default()
                },
                true,
            ),
        ];

        for (window, mut quota, is_fable) in cases {
            quota.status = Some("rejected".to_string());
            quota.observed_at_status = Some(now);
            expire_stale_quota(&mut quota, now);

            assert!(
                quota.utilization_5h.is_none()
                    && quota.utilization_7d.is_none()
                    && quota.utilization_7d_oi.is_none(),
                "stale {window} utilization must be cleared"
            );
            assert!(
                quota.reset_5h.is_none() && quota.reset_7d.is_none() && quota.reset_7d_oi.is_none(),
                "stale {window} reset must be cleared"
            );
            assert_eq!(
                quota.status.as_deref(),
                Some("rejected"),
                "fresh aggregate status must survive stale {window}"
            );
            assert_eq!(
                quota.observed_at_status,
                Some(now),
                "fresh aggregate timestamp must survive stale {window}"
            );
            assert!(
                assess_quota(&quota, &account("a"), is_fable, None, now).near,
                "aggregate rejection must remain near after stale {window} cleanup"
            );
        }
    }

    #[test]
    fn aggregate_only_status_expires_after_longest_window() {
        let now = unix_now();
        let mut quota = QuotaState {
            status: Some("rejected".to_string()),
            observed_at_status: Some(now - WINDOW_7D_SECS + 1),
            ..Default::default()
        };
        expire_stale_quota(&mut quota, now);
        assert_eq!(
            quota.status.as_deref(),
            Some("rejected"),
            "not yet at the boundary"
        );

        quota.observed_at_status = Some(now - WINDOW_7D_SECS);
        expire_stale_quota(&mut quota, now);
        assert_eq!(quota.status, None);
        assert_eq!(quota.observed_at_status, None);
    }

    #[test]
    fn aggregate_cap_clears_status_even_with_live_window_signal() {
        // Revision 3 (P2-1): a usage poller (or any other path) can keep a
        // window's utilization/reset fresh indefinitely without ever touching
        // `status`, so a stale aggregate-only rejection needs an unconditional
        // lifetime cap independent of whether a window signal is still alive —
        // otherwise it would never expire on its own.
        let now = unix_now();
        let mut quota = QuotaState {
            utilization_7d: Some(0.5),
            reset_7d: Some(now + WINDOW_7D_SECS),
            status: Some("rejected".to_string()),
            observed_at_status: Some(now - WINDOW_7D_SECS),
            ..Default::default()
        };
        expire_stale_quota(&mut quota, now);
        assert_eq!(
            quota.status, None,
            "the aggregate cap fires regardless of window health"
        );
        assert_eq!(quota.observed_at_status, None);
        assert_eq!(
            quota.utilization_7d,
            Some(0.5),
            "the live window signal is untouched"
        );
        assert_eq!(quota.reset_7d, Some(now + WINDOW_7D_SECS));
    }

    fn anthropic_quota(pool: &AccountPool, account: &AccountConfig) -> QuotaState {
        pool.entries
            .lock()
            .unwrap()
            .get(&account_key("anthropic", account))
            .unwrap()
            .quota
            .clone()
    }

    #[test]
    fn aggregate_rejection_expires_at_the_captured_unified_reset() {
        // Issue #918: an aggregate rejection that carries
        // `anthropic-ratelimit-unified-reset` expires at that reset instead of
        // at the seven-day cap. The next test covers the reset-less case.
        let pool = AccountPool::new();
        let account = account("a");
        let reset = unix_now() + 3_600;
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[
                ("anthropic-ratelimit-unified-status", "rejected".to_string()),
                ("anthropic-ratelimit-unified-reset", reset.to_string()),
            ]),
        );
        let quota = anthropic_quota(&pool, &account);
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        assert_eq!(quota.reset_at_status, Some(reset));

        let mut before_reset = quota.clone();
        expire_stale_quota(&mut before_reset, reset - 1);
        assert_eq!(before_reset.status.as_deref(), Some("rejected"));
        assert!(assess_quota(&before_reset, &account, false, None, reset - 1).near);

        let mut at_reset = quota;
        assert!(expire_stale_quota(&mut at_reset, reset));
        assert_eq!(at_reset.status, None);
        assert_eq!(at_reset.observed_at_status, None);
        assert_eq!(at_reset.reset_at_status, None);
        assert!(!assess_quota(&at_reset, &account, false, None, reset).near);
    }

    #[test]
    fn aggregate_rejection_without_unified_reset_keeps_the_observation_cap() {
        let pool = AccountPool::new();
        let account = account("a");
        let reset = unix_now() + 3_600;
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[
                ("anthropic-ratelimit-unified-status", "allowed".to_string()),
                ("anthropic-ratelimit-unified-reset", reset.to_string()),
            ]),
        );
        assert_eq!(
            anthropic_quota(&pool, &account).reset_at_status,
            Some(reset)
        );
        // A later aggregate observation without the header replaces the
        // captured reset instead of inheriting it.
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[("anthropic-ratelimit-unified-status", "rejected".to_string())]),
        );
        let quota = anthropic_quota(&pool, &account);
        assert_eq!(quota.reset_at_status, None);
        let observed = quota.observed_at_status.expect("aggregate is stamped");

        let mut after_old_reset = quota.clone();
        expire_stale_quota(&mut after_old_reset, reset);
        assert_eq!(after_old_reset.status.as_deref(), Some("rejected"));

        let mut at_cap = quota;
        expire_stale_quota(&mut at_cap, observed + WINDOW_7D_SECS);
        assert_eq!(at_cap.status, None);
    }

    #[test]
    fn aggregate_reset_metadata_is_normalized_and_round_trips() {
        let mut orphan = QuotaState {
            reset_at_status: Some(42),
            ..Default::default()
        };
        assert!(normalize_signal_metadata(&mut orphan));
        assert_eq!(orphan.reset_at_status, None);

        let quota = QuotaState {
            status: Some("rejected".to_string()),
            observed_at_status: Some(1),
            reset_at_status: Some(2),
            ..Default::default()
        };
        let json = serde_json::to_string(&quota).unwrap();
        let restored: QuotaState = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.reset_at_status, Some(2));
        // A file written before the field existed loads without a reset.
        let legacy: QuotaState =
            serde_json::from_str(r#"{"status":"rejected","observed_at_status":1}"#).unwrap();
        assert_eq!(legacy.reset_at_status, None);
    }

    #[test]
    fn per_window_status_expires_independently_from_utilization() {
        let now = unix_now();
        let mut quota = QuotaState {
            utilization_5h: Some(0.1),
            reset_5h: Some(now + 3_600),
            observed_at_5h: Some(now),
            status_5h: Some("rejected".to_string()),
            observed_at_status_5h: Some(now - WINDOW_5H_SECS),
            ..Default::default()
        };

        expire_stale_quota(&mut quota, now);

        assert_eq!(quota.utilization_5h, Some(0.1));
        assert_eq!(quota.reset_5h, Some(now + 3_600));
        assert_eq!(quota.status_5h, None);
        assert_eq!(quota.observed_at_status_5h, None);
    }

    #[test]
    fn captured_reset_and_timestamp_cap_use_the_earlier_status_boundary() {
        let now = unix_now();
        let mut cases = [
            QuotaState {
                status_5h: Some("rejected".to_string()),
                observed_at_status_5h: Some(now - WINDOW_5H_SECS + 1),
                reset_at_status_5h: Some(now - 1),
                ..Default::default()
            },
            QuotaState {
                status_5h: Some("rejected".to_string()),
                observed_at_status_5h: Some(now - WINDOW_5H_SECS),
                reset_at_status_5h: Some(now + 3_600),
                ..Default::default()
            },
            QuotaState {
                status_7d: Some("rejected".to_string()),
                observed_at_status_7d: Some(now - WINDOW_7D_SECS),
                reset_at_status_7d: Some(now + 3_600),
                ..Default::default()
            },
            QuotaState {
                status_7d: Some("rejected".to_string()),
                observed_at_status_7d: Some(now - WINDOW_7D_SECS + 1),
                reset_at_status_7d: Some(now - 1),
                ..Default::default()
            },
            QuotaState {
                status_7d_oi: Some("rejected".to_string()),
                observed_at_status_7d_oi: Some(now - WINDOW_7D_SECS),
                reset_at_status_7d_oi: Some(now + 3_600),
                ..Default::default()
            },
            QuotaState {
                status_7d_oi: Some("rejected".to_string()),
                observed_at_status_7d_oi: Some(now - WINDOW_7D_SECS + 1),
                reset_at_status_7d_oi: Some(now - 1),
                ..Default::default()
            },
        ];

        for quota in &mut cases {
            expire_stale_quota(quota, now);
            assert!(quota.status_5h.is_none());
            assert!(quota.status_7d.is_none());
            assert!(quota.status_7d_oi.is_none());
            assert!(quota.observed_at_status_5h.is_none());
            assert!(quota.observed_at_status_7d.is_none());
            assert!(quota.observed_at_status_7d_oi.is_none());
            assert!(quota.reset_at_status_5h.is_none());
            assert!(quota.reset_at_status_7d.is_none());
            assert!(quota.reset_at_status_7d_oi.is_none());
        }
    }

    #[test]
    fn utilization_cap_preserves_a_future_reset_for_each_window() {
        let now = unix_now();
        let future = now + 3_600;
        let mut cases = [
            QuotaState {
                utilization_5h: Some(0.1),
                reset_5h: Some(future),
                observed_at_5h: Some(now - WINDOW_5H_SECS),
                ..Default::default()
            },
            QuotaState {
                utilization_7d: Some(0.2),
                reset_7d: Some(future),
                observed_at_7d: Some(now - WINDOW_7D_SECS),
                ..Default::default()
            },
            QuotaState {
                utilization_7d_oi: Some(0.3),
                reset_7d_oi: Some(future),
                observed_at_7d_oi: Some(now - WINDOW_7D_SECS),
                ..Default::default()
            },
        ];

        for quota in &mut cases {
            expire_stale_quota(quota, now);
        }
        assert_eq!(cases[0].utilization_5h, None);
        assert_eq!(cases[0].observed_at_5h, None);
        assert_eq!(cases[0].reset_5h, Some(future));
        assert_eq!(cases[1].utilization_7d, None);
        assert_eq!(cases[1].observed_at_7d, None);
        assert_eq!(cases[1].reset_7d, Some(future));
        assert_eq!(cases[2].utilization_7d_oi, None);
        assert_eq!(cases[2].observed_at_7d_oi, None);
        assert_eq!(cases[2].reset_7d_oi, Some(future));
    }

    #[test]
    fn stale_status_preserves_fresh_utilization_and_the_reverse() {
        let now = unix_now();
        let mut status_stale = QuotaState {
            utilization_7d: Some(0.2),
            reset_7d: Some(now + 3_600),
            observed_at_7d: Some(now),
            status_7d: Some("rejected".to_string()),
            observed_at_status_7d: Some(now - WINDOW_7D_SECS),
            ..Default::default()
        };
        expire_stale_quota(&mut status_stale, now);
        assert_eq!(status_stale.utilization_7d, Some(0.2));
        assert_eq!(status_stale.status_7d, None);

        let mut utilization_stale = QuotaState {
            utilization_7d_oi: Some(0.2),
            reset_7d_oi: Some(now + 3_600),
            observed_at_7d_oi: Some(now - WINDOW_7D_SECS),
            status_7d_oi: Some("allowed".to_string()),
            observed_at_status_7d_oi: Some(now),
            reset_at_status_7d_oi: Some(now + 3_600),
            ..Default::default()
        };
        expire_stale_quota(&mut utilization_stale, now);
        assert_eq!(utilization_stale.utilization_7d_oi, None);
        assert_eq!(utilization_stale.reset_7d_oi, Some(now + 3_600));
        assert_eq!(utilization_stale.status_7d_oi.as_deref(), Some("allowed"));
        assert_eq!(utilization_stale.reset_at_status_7d_oi, Some(now + 3_600));
    }

    #[test]
    fn stale_status_and_utilization_are_independent_for_each_window() {
        let now = unix_now();
        let future = now + 3_600;
        let mut cases = [
            (
                QuotaState {
                    utilization_5h: Some(0.1),
                    reset_5h: Some(future),
                    observed_at_5h: Some(now),
                    status_5h: Some("rejected".to_string()),
                    observed_at_status_5h: Some(now - WINDOW_5H_SECS),
                    reset_at_status_5h: Some(future),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                QuotaState {
                    utilization_5h: Some(0.1),
                    reset_5h: Some(future),
                    observed_at_5h: Some(now - WINDOW_5H_SECS),
                    status_5h: Some("allowed".to_string()),
                    observed_at_status_5h: Some(now),
                    reset_at_status_5h: Some(future),
                    ..Default::default()
                },
                false,
                true,
            ),
            (
                QuotaState {
                    utilization_7d: Some(0.2),
                    reset_7d: Some(future),
                    observed_at_7d: Some(now),
                    status_7d: Some("rejected".to_string()),
                    observed_at_status_7d: Some(now - WINDOW_7D_SECS),
                    reset_at_status_7d: Some(future),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                QuotaState {
                    utilization_7d: Some(0.2),
                    reset_7d: Some(future),
                    observed_at_7d: Some(now - WINDOW_7D_SECS),
                    status_7d: Some("allowed".to_string()),
                    observed_at_status_7d: Some(now),
                    reset_at_status_7d: Some(future),
                    ..Default::default()
                },
                false,
                true,
            ),
            (
                QuotaState {
                    utilization_7d_oi: Some(0.3),
                    reset_7d_oi: Some(future),
                    observed_at_7d_oi: Some(now),
                    status_7d_oi: Some("rejected".to_string()),
                    observed_at_status_7d_oi: Some(now - WINDOW_7D_SECS),
                    reset_at_status_7d_oi: Some(future),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                QuotaState {
                    utilization_7d_oi: Some(0.3),
                    reset_7d_oi: Some(future),
                    observed_at_7d_oi: Some(now - WINDOW_7D_SECS),
                    status_7d_oi: Some("allowed".to_string()),
                    observed_at_status_7d_oi: Some(now),
                    reset_at_status_7d_oi: Some(future),
                    ..Default::default()
                },
                false,
                true,
            ),
        ];

        for (quota, utilization_live, status_live) in &mut cases {
            expire_stale_quota(quota, now);
            assert_eq!(
                quota.utilization_5h.is_some()
                    || quota.utilization_7d.is_some()
                    || quota.utilization_7d_oi.is_some(),
                *utilization_live
            );
            assert_eq!(
                quota.status_5h.is_some()
                    || quota.status_7d.is_some()
                    || quota.status_7d_oi.is_some(),
                *status_live
            );
        }
    }

    #[test]
    fn stale_rejection_stops_affecting_selection_below_threshold() {
        let pool = AccountPool::new();
        let accounts = [account("a"), account("b")];
        let sticky = pool.select_order("anthropic", &accounts, Some("stale"), None, None)[0];
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "rejected".to_string()),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.1".to_string(),
                ),
            ]),
        );
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("anthropic", &accounts[sticky]))
                .unwrap()
                .quota;
            quota.observed_at_status_5h = Some(unix_now().saturating_sub(WINDOW_5H_SECS));
        }

        let snapshots = pool.snapshot("anthropic", &accounts, None, None);
        let sticky_snapshot = snapshots
            .iter()
            .find(|snapshot| snapshot.name == accounts[sticky].name)
            .unwrap();
        assert!(!sticky_snapshot.near_quota);
        assert_eq!(sticky_snapshot.utilization_5h, Some(0.1));
        assert_eq!(sticky_snapshot.status, None);
    }

    #[test]
    fn usage_replaces_a_passed_reset_only_after_sweeping_old_status() {
        let pool = AccountPool::new();
        let account = account("usage-sweep");
        let now = unix_now();
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "rejected".to_string()),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 3_600).to_string(),
                ),
            ]),
        );
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("anthropic", &account))
                .unwrap()
                .quota;
            quota.reset_5h = Some(now.saturating_sub(1));
            quota.observed_at_status_5h = Some(now.saturating_sub(1));
            quota.reset_at_status_5h = Some(now.saturating_sub(1));
        }

        pool.note_usage(
            "anthropic",
            &account,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.1,
                    resets_at: Some(now + 3_600),
                }),
                ..Default::default()
            },
        );

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.status_5h, None);
        assert_eq!(quota.reset_at_status_5h, None);
        assert_eq!(quota.utilization_5h, Some(0.1));
        assert_eq!(quota.reset_5h, Some(now + 3_600));
    }

    #[test]
    fn old_quota_json_deserializes_without_per_window_statuses() {
        let quota: QuotaState = serde_json::from_str(
            r#"{"utilization_5h":0.5,"reset_5h":1800000000,"status":"rejected"}"#,
        )
        .unwrap();
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        assert_eq!(quota.status_5h, None);
        assert_eq!(quota.status_7d, None);
        assert_eq!(quota.status_7d_oi, None);
    }

    #[test]
    fn legacy_import_migrates_each_window_signal_shape() {
        let now = unix_now();
        let reset = now + 3_600;
        let cases = [
            QuotaState {
                utilization_5h: Some(0.1),
                observed_at_5h: Some(now - 60),
                ..Default::default()
            },
            QuotaState {
                status_7d: Some("rejected".to_string()),
                reset_7d: Some(reset),
                observed_at_7d: Some(now - 60),
                ..Default::default()
            },
            QuotaState {
                utilization_7d_oi: Some(0.2),
                status_7d_oi: Some("allowed".to_string()),
                reset_7d_oi: Some(reset),
                observed_at_7d_oi: Some(now - 60),
                ..Default::default()
            },
            QuotaState {
                reset_5h: Some(reset),
                ..Default::default()
            },
            QuotaState {
                observed_at_5h: Some(now - 60),
                ..Default::default()
            },
        ];
        let pool = AccountPool::new();
        let accounts = (0..cases.len())
            .map(|index| account(&format!("legacy-{index}")))
            .collect::<Vec<_>>();
        pool.import_quotas_legacy(
            accounts
                .iter()
                .zip(cases)
                .map(|(account, quota)| (account_key("anthropic", account), quota)),
        );

        let entries = pool.entries.lock().unwrap();
        let utilization_only = &entries
            .get(&account_key("anthropic", &accounts[0]))
            .unwrap()
            .quota;
        assert!(utilization_only.observed_at_5h.is_some());
        assert_eq!(utilization_only.observed_at_status_5h, None);

        let status_only = &entries
            .get(&account_key("anthropic", &accounts[1]))
            .unwrap()
            .quota;
        assert_eq!(status_only.observed_at_7d, None);
        assert_eq!(status_only.observed_at_status_7d, Some(now - 60));
        assert_eq!(status_only.reset_at_status_7d, Some(reset));

        let both = &entries
            .get(&account_key("anthropic", &accounts[2]))
            .unwrap()
            .quota;
        assert_eq!(both.observed_at_7d_oi, Some(now - 60));
        assert_eq!(both.observed_at_status_7d_oi, Some(now - 60));
        assert_eq!(both.reset_at_status_7d_oi, Some(reset));

        let reset_only = &entries
            .get(&account_key("anthropic", &accounts[3]))
            .unwrap()
            .quota;
        assert_eq!(reset_only.observed_at_5h, None);
        assert_eq!(reset_only.observed_at_status_5h, None);
        assert_eq!(reset_only.reset_at_status_5h, None);

        let signal_free = &entries
            .get(&account_key("anthropic", &accounts[4]))
            .unwrap()
            .quota;
        assert_eq!(signal_free, &QuotaState::default());
    }

    #[test]
    fn legacy_import_preserves_future_reset_after_old_signal_free_timestamp() {
        let now = unix_now();
        let future = now + 3_600;
        let account = account("legacy-reset-only");
        let pool = AccountPool::new();
        pool.import_quotas_legacy([(
            account_key("anthropic", &account),
            QuotaState {
                reset_5h: Some(future),
                observed_at_5h: Some(now - WINDOW_5H_SECS),
                ..Default::default()
            },
        )]);

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.observed_at_5h, None);
        assert_eq!(quota.reset_5h, Some(future));
    }

    #[test]
    fn legacy_import_matrix_keeps_each_window_owner_shape() {
        let now = unix_now();
        let old = now - 60;
        let future = now + 3_600;
        let mut cases = Vec::new();
        for window in 0..3 {
            for shape in 0..5 {
                let mut quota = QuotaState::default();
                match (window, shape) {
                    (0, 0) => {
                        quota.utilization_5h = Some(0.1);
                        quota.observed_at_5h = Some(old);
                    }
                    (0, 1) => {
                        quota.status_5h = Some("rejected".to_string());
                        quota.observed_at_5h = Some(old);
                        quota.reset_5h = Some(future);
                    }
                    (0, 2) => {
                        quota.utilization_5h = Some(0.1);
                        quota.status_5h = Some("allowed".to_string());
                        quota.observed_at_5h = Some(old);
                        quota.reset_5h = Some(future);
                    }
                    (0, 3) => {
                        quota.observed_at_5h = Some(old);
                        quota.reset_5h = Some(future);
                    }
                    (0, 4) => quota.observed_at_5h = Some(old),
                    (1, 0) => {
                        quota.utilization_7d = Some(0.2);
                        quota.observed_at_7d = Some(old);
                    }
                    (1, 1) => {
                        quota.status_7d = Some("rejected".to_string());
                        quota.observed_at_7d = Some(old);
                        quota.reset_7d = Some(future);
                    }
                    (1, 2) => {
                        quota.utilization_7d = Some(0.2);
                        quota.status_7d = Some("allowed".to_string());
                        quota.observed_at_7d = Some(old);
                        quota.reset_7d = Some(future);
                    }
                    (1, 3) => {
                        quota.observed_at_7d = Some(old);
                        quota.reset_7d = Some(future);
                    }
                    (1, 4) => quota.observed_at_7d = Some(old),
                    (2, 0) => {
                        quota.utilization_7d_oi = Some(0.3);
                        quota.observed_at_7d_oi = Some(old);
                    }
                    (2, 1) => {
                        quota.status_7d_oi = Some("rejected".to_string());
                        quota.observed_at_7d_oi = Some(old);
                        quota.reset_7d_oi = Some(future);
                    }
                    (2, 2) => {
                        quota.utilization_7d_oi = Some(0.3);
                        quota.status_7d_oi = Some("allowed".to_string());
                        quota.observed_at_7d_oi = Some(old);
                        quota.reset_7d_oi = Some(future);
                    }
                    (2, 3) => {
                        quota.observed_at_7d_oi = Some(old);
                        quota.reset_7d_oi = Some(future);
                    }
                    (2, 4) => quota.observed_at_7d_oi = Some(old),
                    _ => unreachable!(),
                }
                cases.push((window, shape, quota));
            }
        }
        let pool = AccountPool::new();
        let accounts = (0..cases.len())
            .map(|index| account(&format!("legacy-matrix-{index}")))
            .collect::<Vec<_>>();
        pool.import_quotas_legacy(
            accounts
                .iter()
                .zip(cases.iter().map(|(_, _, quota)| quota.clone()))
                .map(|(account, quota)| (account_key("anthropic", account), quota)),
        );

        let entries = pool.entries.lock().unwrap();
        for (index, (window, shape, _)) in cases.iter().enumerate() {
            let quota = &entries
                .get(&account_key("anthropic", &accounts[index]))
                .unwrap()
                .quota;
            let (utilization, observed_utilization, status, observed_status, captured_reset) =
                match window {
                    0 => (
                        quota.utilization_5h,
                        quota.observed_at_5h,
                        quota.status_5h.as_deref(),
                        quota.observed_at_status_5h,
                        quota.reset_at_status_5h,
                    ),
                    1 => (
                        quota.utilization_7d,
                        quota.observed_at_7d,
                        quota.status_7d.as_deref(),
                        quota.observed_at_status_7d,
                        quota.reset_at_status_7d,
                    ),
                    2 => (
                        quota.utilization_7d_oi,
                        quota.observed_at_7d_oi,
                        quota.status_7d_oi.as_deref(),
                        quota.observed_at_status_7d_oi,
                        quota.reset_at_status_7d_oi,
                    ),
                    _ => unreachable!(),
                };
            match shape {
                0 => {
                    assert!(utilization.is_some());
                    assert_eq!(observed_utilization, Some(old));
                    assert_eq!(status, None);
                    assert_eq!(observed_status, None);
                }
                1 => {
                    assert_eq!(utilization, None);
                    assert_eq!(observed_utilization, None);
                    assert_eq!(status, Some("rejected"));
                    assert_eq!(observed_status, Some(old));
                    assert_eq!(captured_reset, Some(future));
                }
                2 => {
                    assert!(utilization.is_some());
                    assert_eq!(observed_utilization, Some(old));
                    assert_eq!(status, Some("allowed"));
                    assert_eq!(observed_status, Some(old));
                    assert_eq!(captured_reset, Some(future));
                }
                3 => {
                    assert_eq!(utilization, None);
                    assert_eq!(observed_utilization, None);
                    assert_eq!(status, None);
                    assert_eq!(observed_status, None);
                    assert_eq!(captured_reset, None);
                    assert_eq!(
                        quota.reset_5h.or(quota.reset_7d).or(quota.reset_7d_oi),
                        Some(future)
                    );
                }
                4 => assert_eq!(quota, &QuotaState::default()),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn legacy_aggregate_status_uses_the_earliest_reset_and_expires_at_that_boundary() {
        let now = unix_now();
        let earliest = now + 3_600;
        let later = now + 7_200;
        let mut quota = QuotaState {
            status: Some("rejected".to_string()),
            reset_5h: Some(later),
            reset_7d: Some(earliest),
            reset_7d_oi: Some(later + 3_600),
            ..Default::default()
        };

        assert!(migrate_legacy_status_timestamps(&mut quota, now));
        assert_eq!(
            quota.observed_at_status,
            Some(earliest.saturating_sub(WINDOW_7D_SECS))
        );

        expire_stale_quota(&mut quota, earliest - 1);
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        expire_stale_quota(&mut quota, earliest);
        assert_eq!(quota.status, None);
        assert_eq!(quota.observed_at_status, None);
        assert_eq!(quota.reset_5h, Some(later));
        assert_eq!(quota.reset_7d, None);
    }

    #[test]
    fn legacy_aggregate_status_handles_past_reset_reset_only_and_no_reset() {
        let now = unix_now();

        let past = now.saturating_sub(1);
        let mut past_quota = QuotaState {
            status: Some("rejected".to_string()),
            reset_5h: Some(past),
            ..Default::default()
        };
        migrate_legacy_status_timestamps(&mut past_quota, now);
        expire_stale_quota(&mut past_quota, now);
        assert_eq!(past_quota, QuotaState::default());

        let reset_only = now + 3_600;
        let mut reset_only_quota = QuotaState {
            status: Some("rejected".to_string()),
            reset_7d_oi: Some(reset_only),
            ..Default::default()
        };
        migrate_legacy_status_timestamps(&mut reset_only_quota, now);
        assert_eq!(
            reset_only_quota.observed_at_status,
            Some(reset_only.saturating_sub(WINDOW_7D_SECS))
        );
        assert!(reset_only_quota.utilization_7d_oi.is_none());
        expire_stale_quota(&mut reset_only_quota, reset_only);
        assert_eq!(reset_only_quota.status, None);
        assert_eq!(reset_only_quota.reset_7d_oi, None);

        let mut no_reset_quota = QuotaState {
            status: Some("rejected".to_string()),
            ..Default::default()
        };
        migrate_legacy_status_timestamps(&mut no_reset_quota, now);
        assert_eq!(no_reset_quota.observed_at_status, Some(now));
        expire_stale_quota(&mut no_reset_quota, now + WINDOW_7D_SECS - 1);
        assert_eq!(no_reset_quota.status.as_deref(), Some("rejected"));
        expire_stale_quota(&mut no_reset_quota, now + WINDOW_7D_SECS);
        assert_eq!(no_reset_quota.status, None);
    }

    #[test]
    fn legacy_aggregate_status_clamps_far_future_max_and_epoch_near_resets() {
        let now = unix_now();
        for reset in [now + WINDOW_7D_SECS + 1, u64::MAX] {
            let mut quota = QuotaState {
                status: Some("rejected".to_string()),
                reset_5h: Some(reset),
                ..Default::default()
            };
            migrate_legacy_status_timestamps(&mut quota, now);
            assert_eq!(quota.observed_at_status, Some(now));
            expire_stale_quota(&mut quota, now + WINDOW_7D_SECS - 1);
            assert_eq!(quota.status.as_deref(), Some("rejected"));
            expire_stale_quota(&mut quota, now + WINDOW_7D_SECS);
            assert_eq!(quota.status, None);
            assert_eq!(quota.observed_at_status, None);
            assert_eq!(quota.reset_5h, Some(reset));
        }

        let mut epoch_near = QuotaState {
            status: Some("rejected".to_string()),
            reset_5h: Some(WINDOW_7D_SECS - 1),
            ..Default::default()
        };
        migrate_legacy_status_timestamps(&mut epoch_near, now);
        assert_eq!(epoch_near.observed_at_status, Some(0));
        expire_stale_quota(&mut epoch_near, now);
        assert_eq!(epoch_near, QuotaState::default());
    }

    #[test]
    fn legacy_aggregate_deadline_survives_reset_only_and_usage_updates() {
        let pool = AccountPool::new();
        let account = account("legacy-aggregate-updates");
        let key = account_key("anthropic", &account);
        let now = unix_now();
        let captured_reset = now + 3_600;

        pool.import_quotas_legacy([(
            key.clone(),
            QuotaState {
                status: Some("rejected".to_string()),
                reset_5h: Some(captured_reset),
                ..Default::default()
            },
        )]);
        let captured = pool.raw_quota_for_test(&key).unwrap().1;

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-reset",
                (captured_reset + 3_600).to_string(),
            )]),
        );
        let after_reset_only = pool.raw_quota_for_test(&key).unwrap().1;
        assert_eq!(
            after_reset_only.observed_at_status, captured.observed_at_status,
            "a reset-only header must not move the migrated aggregate deadline"
        );

        pool.note_usage(
            "anthropic",
            &account,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.2,
                    resets_at: Some(captured_reset + 7_200),
                }),
                ..Default::default()
            },
        );
        let after_usage = pool.raw_quota_for_test(&key).unwrap().1;
        assert_eq!(
            after_usage.observed_at_status, captured.observed_at_status,
            "a usage update must not move the migrated aggregate deadline"
        );

        let mut swept = after_usage;
        expire_stale_quota(&mut swept, captured_reset);
        assert_eq!(swept.status, None);
        assert_eq!(swept.utilization_5h, Some(0.2));
    }

    #[test]
    fn aggregate_migration_preserves_existing_v2_stamp_and_skips_normal_v3_inference() {
        let now = unix_now();
        let reset = now + 3_600;
        let old_stamp = now.saturating_sub(60);
        let legacy_stamped = account("legacy-stamped");
        let legacy_missing = account("legacy-missing");
        let pool = AccountPool::new();
        pool.import_quotas_legacy([
            (
                account_key("anthropic", &legacy_stamped),
                QuotaState {
                    status: Some("rejected".to_string()),
                    observed_at_status: Some(old_stamp),
                    reset_5h: Some(reset),
                    ..Default::default()
                },
            ),
            (
                account_key("anthropic", &legacy_missing),
                QuotaState {
                    status: Some("rejected".to_string()),
                    reset_5h: Some(reset),
                    ..Default::default()
                },
            ),
        ]);
        assert_eq!(
            pool.raw_quota_for_test(&account_key("anthropic", &legacy_stamped))
                .unwrap()
                .1
                .observed_at_status,
            Some(old_stamp)
        );
        assert_eq!(
            pool.raw_quota_for_test(&account_key("anthropic", &legacy_missing))
                .unwrap()
                .1
                .observed_at_status,
            Some(reset.saturating_sub(WINDOW_7D_SECS))
        );

        let v3_stamped = account("v3-stamped");
        let v3_missing = account("v3-missing");
        let before = unix_now();
        let v3_pool = AccountPool::new();
        v3_pool.import_quotas([
            (
                account_key("anthropic", &v3_stamped),
                QuotaState {
                    status: Some("rejected".to_string()),
                    observed_at_status: Some(old_stamp),
                    reset_5h: Some(reset),
                    ..Default::default()
                },
            ),
            (
                account_key("anthropic", &v3_missing),
                QuotaState {
                    status: Some("rejected".to_string()),
                    reset_5h: Some(reset),
                    ..Default::default()
                },
            ),
        ]);
        assert_eq!(
            v3_pool
                .raw_quota_for_test(&account_key("anthropic", &v3_stamped))
                .unwrap()
                .1
                .observed_at_status,
            Some(old_stamp)
        );
        let v3_missing_stamp = v3_pool
            .raw_quota_for_test(&account_key("anthropic", &v3_missing))
            .unwrap()
            .1
            .observed_at_status
            .expect("normal v3 import stamps missing aggregate status");
        assert!(v3_missing_stamp >= before);
        assert_ne!(
            v3_missing_stamp,
            reset.saturating_sub(WINDOW_7D_SECS),
            "normal v3 import must not infer a timestamp from reset metadata"
        );
    }

    #[test]
    fn aggregate_migration_is_independent_per_account_and_shared_by_aliases() {
        let now = unix_now();
        let first = account_with_uuid("first", "physical-first");
        let first_alias = account_with_uuid("first-alias", "physical-first");
        let second = account_with_uuid("second", "physical-second");
        let first_reset = now + 3_600;
        let second_reset = now + 7_200;
        let pool = AccountPool::new();
        pool.import_quotas_legacy([
            (
                account_key("anthropic", &first),
                QuotaState {
                    status: Some("rejected".to_string()),
                    reset_5h: Some(first_reset),
                    ..Default::default()
                },
            ),
            (
                account_key("anthropic", &second),
                QuotaState {
                    status: Some("rejected".to_string()),
                    reset_5h: Some(second_reset),
                    ..Default::default()
                },
            ),
        ]);

        let first_key = account_key("anthropic", &first);
        let alias_key = account_key("anthropic", &first_alias);
        let second_key = account_key("anthropic", &second);
        assert_eq!(first_key, alias_key);
        assert_eq!(
            pool.raw_quota_for_test(&first_key)
                .unwrap()
                .1
                .observed_at_status,
            Some(first_reset.saturating_sub(WINDOW_7D_SECS))
        );
        assert_eq!(
            pool.raw_quota_for_test(&second_key)
                .unwrap()
                .1
                .observed_at_status,
            Some(second_reset.saturating_sub(WINDOW_7D_SECS))
        );

        pool.note_usage(
            "anthropic",
            &first_alias,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.3,
                    resets_at: Some(first_reset + 3_600),
                }),
                ..Default::default()
            },
        );
        assert_eq!(
            pool.raw_quota_for_test(&alias_key)
                .unwrap()
                .1
                .observed_at_status,
            Some(first_reset.saturating_sub(WINDOW_7D_SECS))
        );
        assert_eq!(
            pool.raw_quota_for_test(&second_key)
                .unwrap()
                .1
                .observed_at_status,
            Some(second_reset.saturating_sub(WINDOW_7D_SECS))
        );
    }

    #[test]
    fn note_quota_records_each_window_status_when_present() {
        let pool = AccountPool::new();
        let account = account("a");
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "allowed".to_string()),
                (QUOTA_STATUS_HEADERS[1], "rejected".to_string()),
                (QUOTA_STATUS_HEADERS[2], "allowed".to_string()),
            ]),
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.status_5h.as_deref(), Some("allowed"));
        assert_eq!(quota.status_7d.as_deref(), Some("rejected"));
        assert_eq!(quota.status_7d_oi.as_deref(), Some("allowed"));
        assert!(quota.observed_at_status_5h.is_some());
        assert!(quota.observed_at_status_7d.is_some());
        assert!(quota.observed_at_status_7d_oi.is_some());
        assert_eq!(quota.reset_at_status_5h, None);
        assert_eq!(quota.reset_at_status_7d, None);
        assert_eq!(quota.reset_at_status_7d_oi, None);
    }

    #[test]
    fn usage_refreshes_only_utilization_freshness_and_keeps_status_boundaries() {
        let pool = AccountPool::new();
        let account = account("status-boundaries");
        let now = unix_now();
        let reset_5h = now + 300;
        let reset_7d = now + 600;
        let reset_7d_oi = now + 900;
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "rejected".to_string()),
                (QUOTA_STATUS_HEADERS[1], "allowed".to_string()),
                (QUOTA_STATUS_HEADERS[2], "rejected".to_string()),
                ("anthropic-ratelimit-unified-5h-reset", reset_5h.to_string()),
                ("anthropic-ratelimit-unified-7d-reset", reset_7d.to_string()),
                (
                    "anthropic-ratelimit-unified-7d_oi-reset",
                    reset_7d_oi.to_string(),
                ),
            ]),
        );
        let key = account_key("anthropic", &account);
        let before = pool.raw_quota_for_test(&key).unwrap().1;

        pool.note_usage(
            "anthropic",
            &account,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.1,
                    resets_at: Some(now + 1_200),
                }),
                seven_day: Some(UsageWindow {
                    utilization: 0.2,
                    resets_at: Some(now + 1_500),
                }),
                seven_day_oi: Some(UsageWindow {
                    utilization: 0.3,
                    resets_at: Some(now + 1_800),
                }),
            },
        );

        let after = pool.raw_quota_for_test(&key).unwrap().1;
        assert_eq!(after.observed_at_status_5h, before.observed_at_status_5h);
        assert_eq!(after.observed_at_status_7d, before.observed_at_status_7d);
        assert_eq!(
            after.observed_at_status_7d_oi,
            before.observed_at_status_7d_oi
        );
        assert_eq!(after.reset_at_status_5h, Some(reset_5h));
        assert_eq!(after.reset_at_status_7d, Some(reset_7d));
        assert_eq!(after.reset_at_status_7d_oi, Some(reset_7d_oi));
        assert_eq!(after.utilization_5h, Some(0.1));
    }

    #[test]
    fn note_quota_parses_preserves_and_expires_fields() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "expiry";
        let rotation = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = rotation[0];
        let past = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(1);
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.99".to_string(),
                ),
                ("anthropic-ratelimit-unified-5h-reset", past.to_string()),
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.42".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    "invalid".to_string(),
                ),
                ("anthropic-ratelimit-unified-status", "rejected".to_string()),
            ]),
        );

        let selected = pool.select_order("anthropic", &accounts, Some(session), None, None);
        assert_ne!(
            selected[0], sticky,
            "a fresh aggregate rejection remains near after the 5h window expires"
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &accounts[sticky]))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.reset_5h, None);
        assert_eq!(quota.utilization_7d, Some(0.42));
        assert_eq!(quota.reset_7d, None);
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        assert!(quota.observed_at_status.is_some());
    }

    #[test]
    fn note_quota_stamps_observation_per_window_and_aggregate() {
        // Utilization-only, status-only, and aggregate-only writes each stamp
        // their own observation time independently of one another.
        let pool = AccountPool::new();
        let account = account("a");
        let before = unix_now();

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.3".to_string(),
            )]),
        );
        {
            let entries = pool.entries.lock().unwrap();
            let quota = &entries
                .get(&account_key("anthropic", &account))
                .unwrap()
                .quota;
            assert!(quota.observed_at_5h.is_some_and(|at| at >= before));
            assert!(quota.observed_at_7d.is_none());
            assert!(quota.observed_at_status_5h.is_none());
            assert!(quota.observed_at_status.is_none());
        }

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(QUOTA_STATUS_HEADERS[1], "rejected".to_string())]),
        );
        {
            let entries = pool.entries.lock().unwrap();
            let quota = &entries
                .get(&account_key("anthropic", &account))
                .unwrap()
                .quota;
            assert!(quota.observed_at_status_7d.is_some_and(|at| at >= before));
            assert!(quota.observed_at_7d.is_none());
            assert!(quota.observed_at_status.is_none());
        }

        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[("anthropic-ratelimit-unified-status", "rejected".to_string())]),
        );
        {
            let entries = pool.entries.lock().unwrap();
            let quota = &entries
                .get(&account_key("anthropic", &account))
                .unwrap()
                .quota;
            assert!(quota.observed_at_status.is_some_and(|at| at >= before));
        }
    }

    #[test]
    fn anthropic_header_inputs_sweep_a_passed_window_before_replacement() {
        let now = unix_now();
        let future = now + 3_600;
        let stale = now.saturating_sub(1);

        let pool = AccountPool::new();
        let utilization_only = account("header-utilization");
        pool.note_quota(
            "anthropic",
            &utilization_only,
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "rejected".to_string()),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.4".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 1_000).to_string(),
                ),
            ]),
        );
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("anthropic", &utilization_only))
                .unwrap()
                .quota;
            quota.reset_5h = Some(stale);
            quota.reset_at_status_5h = Some(stale);
        }
        pool.note_quota(
            "anthropic",
            &utilization_only,
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.2".to_string(),
                ),
                ("anthropic-ratelimit-unified-5h-reset", future.to_string()),
            ]),
        );
        let quota = pool
            .raw_quota_for_test(&account_key("anthropic", &utilization_only))
            .unwrap()
            .1;
        assert_eq!(quota.status_5h, None);
        assert_eq!(quota.reset_at_status_5h, None);
        assert_eq!(quota.utilization_5h, Some(0.2));
        assert_eq!(quota.reset_5h, Some(future));

        let status_only = account("header-status");
        pool.note_quota(
            "anthropic",
            &status_only,
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.4".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 1_000).to_string(),
                ),
            ]),
        );
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("anthropic", &status_only))
                .unwrap()
                .quota;
            quota.reset_5h = Some(stale);
        }
        pool.note_quota(
            "anthropic",
            &status_only,
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "allowed".to_string()),
                ("anthropic-ratelimit-unified-5h-reset", future.to_string()),
            ]),
        );
        let quota = pool
            .raw_quota_for_test(&account_key("anthropic", &status_only))
            .unwrap()
            .1;
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.status_5h.as_deref(), Some("allowed"));
        assert_eq!(quota.reset_at_status_5h, Some(future));

        let reset_only = account("header-reset-only");
        pool.note_quota(
            "anthropic",
            &reset_only,
            &quota_headers(&[
                (QUOTA_STATUS_HEADERS[0], "rejected".to_string()),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.4".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 1_000).to_string(),
                ),
            ]),
        );
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("anthropic", &reset_only))
                .unwrap()
                .quota;
            quota.reset_5h = Some(stale);
            quota.reset_at_status_5h = Some(stale);
        }
        pool.note_quota(
            "anthropic",
            &reset_only,
            &quota_headers(&[("anthropic-ratelimit-unified-5h-reset", future.to_string())]),
        );
        let quota = pool
            .raw_quota_for_test(&account_key("anthropic", &reset_only))
            .unwrap()
            .1;
        assert_eq!(quota.utilization_5h, None);
        assert_eq!(quota.status_5h, None);
        assert_eq!(quota.observed_at_5h, None);
        assert_eq!(quota.observed_at_status_5h, None);
        assert_eq!(quota.reset_5h, Some(future));
        assert_eq!(quota.reset_at_status_5h, None);
    }

    #[test]
    fn note_usage_applies_snapshot_and_drives_selection() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        let session = "usage";
        let rotation = pool.select_order("anthropic", &accounts, Some(session), None, None);
        let sticky = rotation[0];
        let future = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;

        // An authoritative usage snapshot puts the sticky account over the shared
        // weekly threshold, so the next selection must rotate away from it.
        pool.note_usage(
            "anthropic",
            &accounts[sticky],
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.33,
                    resets_at: Some(future),
                }),
                seven_day: Some(UsageWindow {
                    utilization: 0.99,
                    resets_at: Some(future),
                }),
                seven_day_oi: None,
            },
        );

        let snaps = pool.snapshot("anthropic", &accounts, None, None);
        let sticky_snap = snaps
            .iter()
            .find(|s| s.name == accounts[sticky].name)
            .unwrap();
        assert!(sticky_snap.has_state);
        assert!(sticky_snap.near_quota);
        assert_eq!(sticky_snap.utilization_7d, Some(0.99));
        assert_eq!(sticky_snap.utilization_5h, Some(0.33));
        assert_eq!(sticky_snap.reset_7d, Some(future));

        let rotated = pool.select_order("anthropic", &accounts, Some(session), None, None);
        assert_ne!(rotated[0], sticky);
    }

    #[test]
    fn note_usage_omitted_window_leaves_prior_header_value() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        // A prior header records a fable (7d_oi) utilization.
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-7d_oi-utilization",
                "0.5".to_string(),
            )]),
        );
        // The usage snapshot reports only 5h/7d — the omitted 7d_oi survives.
        pool.note_usage(
            "anthropic",
            &accounts[0],
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.1,
                    resets_at: None,
                }),
                seven_day: Some(UsageWindow {
                    utilization: 0.2,
                    resets_at: None,
                }),
                seven_day_oi: None,
            },
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &accounts[0]))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, Some(0.1));
        assert_eq!(quota.utilization_7d, Some(0.2));
        assert_eq!(quota.utilization_7d_oi, Some(0.5));
    }

    #[test]
    fn claude_usage_omitted_window_preserves_all_prior_bucket_and_aggregate_fields() {
        let pool = AccountPool::new();
        let account = account("a");
        let future = unix_now() + 3_600;
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.6".to_string(),
                ),
                ("anthropic-ratelimit-unified-7d-reset", future.to_string()),
                (QUOTA_STATUS_HEADERS[1], "rejected".to_string()),
                ("anthropic-ratelimit-unified-status", "rejected".to_string()),
            ]),
        );
        let observed_at = unix_now();
        {
            let mut entries = pool.entries.lock().unwrap();
            let quota = &mut entries
                .get_mut(&account_key("anthropic", &account))
                .unwrap()
                .quota;
            quota.observed_at_7d = Some(observed_at);
            quota.observed_at_status = Some(observed_at);
        }

        pool.note_usage(
            "anthropic",
            &account,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.2,
                    resets_at: None,
                }),
                seven_day: None,
                seven_day_oi: None,
            },
        );

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_7d, Some(0.6));
        assert_eq!(quota.reset_7d, Some(future));
        assert_eq!(quota.status_7d.as_deref(), Some("rejected"));
        assert_eq!(quota.observed_at_7d, Some(observed_at));
        assert_eq!(quota.status.as_deref(), Some("rejected"));
        assert_eq!(quota.observed_at_status, Some(observed_at));
    }

    #[test]
    fn note_usage_stamps_observation() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        let before = unix_now();
        pool.note_usage(
            "anthropic",
            &accounts[0],
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.1,
                    resets_at: None,
                }),
                seven_day: Some(UsageWindow {
                    utilization: 0.2,
                    resets_at: None,
                }),
                seven_day_oi: Some(UsageWindow {
                    utilization: 0.3,
                    resets_at: None,
                }),
            },
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &accounts[0]))
            .unwrap()
            .quota;
        assert!(quota.observed_at_5h.is_some_and(|at| at >= before));
        assert!(quota.observed_at_7d.is_some_and(|at| at >= before));
        assert!(quota.observed_at_7d_oi.is_some_and(|at| at >= before));
    }

    #[test]
    fn usage_only_poll_preserves_per_window_status_freshness() {
        let pool = AccountPool::new();
        let account = account("status-freshness");
        pool.note_quota(
            "anthropic",
            &account,
            &quota_headers(&[(QUOTA_STATUS_HEADERS[0], "rejected".to_string())]),
        );
        let key = account_key("anthropic", &account);
        let status_observed_at = unix_now().saturating_sub(60);
        {
            let mut entries = pool.entries.lock().unwrap();
            entries
                .get_mut(&key)
                .expect("status observation was recorded")
                .quota
                .observed_at_status_5h = Some(status_observed_at);
        }

        pool.note_usage(
            "anthropic",
            &account,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.1,
                    resets_at: None,
                }),
                seven_day: None,
                seven_day_oi: None,
            },
        );

        let quota = pool.raw_quota_for_test(&key).unwrap().1;
        assert_eq!(quota.observed_at_status_5h, Some(status_observed_at));
        assert!(quota
            .observed_at_5h
            .is_some_and(|at| at >= status_observed_at));
    }

    #[test]
    fn codex_usage_only_reconciles_utilization_and_observation_fields() {
        let pool = AccountPool::new();
        let provider = "codex-usage-field-preservation";
        let target = account("codex-target");
        let sibling = account("codex-sibling");
        pool.sync_enabled_accounts(provider, &[target.clone(), sibling.clone()]);

        let now = unix_now();
        let future = now + 3_600;
        let target_quota = QuotaState {
            utilization_5h: Some(0.11),
            reset_5h: Some(future),
            utilization_7d: Some(0.22),
            reset_7d: Some(future + 3_600),
            utilization_7d_oi: Some(0.33),
            reset_7d_oi: Some(future + 7_200),
            status: Some("aggregate".to_string()),
            status_5h: Some("rejected".to_string()),
            status_7d: Some("allowed".to_string()),
            status_7d_oi: Some("rejected".to_string()),
            observed_at_5h: Some(now),
            observed_at_7d: Some(now),
            observed_at_7d_oi: Some(now),
            observed_at_status_5h: Some(now),
            observed_at_status_7d: Some(now),
            observed_at_status_7d_oi: Some(now),
            reset_at_status_5h: Some(future),
            reset_at_status_7d: Some(future + 3_600),
            reset_at_status_7d_oi: Some(future + 7_200),
            reset_at_status: None,
            observed_at_status: Some(now),
        };
        let sibling_quota = QuotaState {
            utilization_5h: Some(0.44),
            reset_5h: Some(now.saturating_sub(1)),
            status_5h: Some("stale".to_string()),
            observed_at_5h: Some(now.saturating_sub(WINDOW_5H_SECS)),
            observed_at_status_5h: Some(now.saturating_sub(WINDOW_5H_SECS)),
            reset_at_status_5h: Some(now.saturating_sub(1)),
            status: Some("stale-aggregate".to_string()),
            observed_at_status: Some(now),
            ..Default::default()
        };
        {
            let mut entries = pool.entries.lock().unwrap();
            let target_health = entries.entry(account_key(provider, &target)).or_default();
            target_health.observed = true;
            target_health.quota = target_quota.clone();
            let sibling_health = entries.entry(account_key(provider, &sibling)).or_default();
            sibling_health.observed = true;
            sibling_health.quota = sibling_quota.clone();
        }

        pool.note_codex_usage(
            provider,
            &target,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.44,
                    resets_at: Some(future + 9_000),
                }),
                seven_day: None,
                seven_day_oi: None,
            },
            false,
            true,
        );

        let target_after = pool
            .raw_quota_for_test(&account_key(provider, &target))
            .unwrap()
            .1;
        let sibling_after = pool
            .raw_quota_for_test(&account_key(provider, &sibling))
            .unwrap()
            .1;
        let mut expected_target = target_quota;
        expected_target.utilization_5h = Some(0.44);
        expected_target.observed_at_5h = target_after.observed_at_5h;
        expected_target.utilization_7d = None;
        expected_target.observed_at_7d = None;
        assert_eq!(target_after, expected_target);
        assert_eq!(sibling_after, sibling_quota);
        assert_eq!(
            crate::metrics::pool_utilization_value_for_tests(provider, "5h"),
            Some(0.44)
        );
        assert_eq!(
            crate::metrics::pool_utilization_value_for_tests(provider, "7d"),
            None
        );
        assert_eq!(
            crate::metrics::pool_utilization_value_for_tests(provider, "7d_oi"),
            Some(0.33)
        );
    }

    #[test]
    fn note_antigravity_usage_applies_buckets_and_replaces_wholesale() {
        let pool = AccountPool::new();
        let provider = "antigravity-usage-buckets";
        let target = account("agy-target");
        let sibling = account("agy-sibling");
        pool.sync_enabled_accounts(provider, &[target.clone(), sibling.clone()]);

        pool.note_quota_buckets(
            provider,
            &target,
            vec![
                QuotaBucketSnapshot {
                    label: "Gemini Models · 5h".to_string(),
                    remaining: Some(0.7),
                    reset_time: Some("2026-09-24T00:00:00Z".to_string()),
                },
                QuotaBucketSnapshot {
                    label: "Claude + GPT Models · 5h".to_string(),
                    remaining: Some(0.92),
                    reset_time: None,
                },
            ],
        );

        let snaps = pool.snapshot(provider, &[target.clone(), sibling.clone()], None, None);
        let target_snap = snaps.iter().find(|s| s.name == target.name).unwrap();
        assert!(target_snap.has_state);
        assert_eq!(target_snap.quota_buckets.len(), 2);
        assert_eq!(target_snap.quota_buckets[0].label, "Gemini Models · 5h");
        assert_eq!(target_snap.quota_buckets[0].remaining, Some(0.7));
        // Display-only: the aggregate quota state is untouched, so selection
        // behavior is unchanged.
        assert_eq!(target_snap.utilization_5h, None);
        assert_eq!(target_snap.utilization_7d, None);
        assert!(!target_snap.near_quota);
        let sibling_snap = snaps.iter().find(|s| s.name == sibling.name).unwrap();
        assert!(!sibling_snap.has_state);
        assert!(sibling_snap.quota_buckets.is_empty());

        // A second poll fully replaces the first bucket list — Google's
        // response is authoritative each call, so nothing merges.
        pool.note_quota_buckets(
            provider,
            &target,
            vec![QuotaBucketSnapshot {
                label: "Claude + GPT Models · weekly".to_string(),
                remaining: Some(0.5),
                reset_time: None,
            }],
        );
        let snaps = pool.snapshot(provider, std::slice::from_ref(&target), None, None);
        assert_eq!(snaps[0].quota_buckets.len(), 1);
        assert_eq!(
            snaps[0].quota_buckets[0].label,
            "Claude + GPT Models · weekly"
        );
    }

    #[test]
    fn codex_usage_drops_elapsed_resets_before_fresh_utilization() {
        let pool = AccountPool::new();
        let provider = "codex-usage-expired-reset-regression";
        let mut target = account("codex-expired-target");
        target.priority = 100;
        let mut sibling = account("codex-fable-sibling");
        sibling.priority = 1;
        let accounts = [target.clone(), sibling.clone()];
        pool.sync_enabled_accounts(provider, &accounts);

        let now = unix_now();
        let past = now.saturating_sub(1);
        let future = now + 3_600;
        let target_quota = QuotaState {
            utilization_5h: Some(0.11),
            reset_5h: Some(past),
            utilization_7d: Some(0.22),
            reset_7d: Some(past),
            utilization_7d_oi: Some(0.72),
            reset_7d_oi: Some(future + 7_200),
            status: Some("aggregate".to_string()),
            status_5h: Some("allowed".to_string()),
            status_7d: Some("allowed".to_string()),
            status_7d_oi: Some("rejected".to_string()),
            observed_at_5h: Some(now.saturating_sub(30)),
            observed_at_7d: Some(now.saturating_sub(30)),
            observed_at_7d_oi: Some(now.saturating_sub(30)),
            observed_at_status_5h: Some(now.saturating_sub(30)),
            observed_at_status_7d: Some(now.saturating_sub(30)),
            observed_at_status_7d_oi: Some(now.saturating_sub(30)),
            reset_at_status_5h: Some(future),
            reset_at_status_7d: Some(future + 3_600),
            reset_at_status_7d_oi: Some(future + 7_200),
            reset_at_status: None,
            observed_at_status: Some(now.saturating_sub(30)),
        };
        let sibling_quota = QuotaState {
            utilization_7d_oi: Some(0.55),
            reset_7d_oi: Some(future + 7_200),
            observed_at_7d_oi: Some(now),
            ..Default::default()
        };
        {
            let mut entries = pool.entries.lock().unwrap();
            let target_health = entries.entry(account_key(provider, &target)).or_default();
            target_health.observed = true;
            target_health.quota = target_quota.clone();
            let sibling_health = entries.entry(account_key(provider, &sibling)).or_default();
            sibling_health.observed = true;
            sibling_health.quota = sibling_quota.clone();
        }

        pool.note_codex_usage(
            provider,
            &target,
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.995,
                    resets_at: Some(future + 12_345),
                }),
                seven_day: Some(UsageWindow {
                    utilization: 0.99,
                    resets_at: Some(future + 16_789),
                }),
                seven_day_oi: None,
            },
            false,
            false,
        );

        let target_after = pool
            .raw_quota_for_test(&account_key(provider, &target))
            .unwrap()
            .1;
        let sibling_after = pool
            .raw_quota_for_test(&account_key(provider, &sibling))
            .unwrap()
            .1;
        let mut expected_target = target_quota.clone();
        expected_target.utilization_5h = Some(0.995);
        expected_target.reset_5h = None;
        expected_target.observed_at_5h = target_after.observed_at_5h;
        expected_target.utilization_7d = Some(0.99);
        expected_target.reset_7d = None;
        expected_target.observed_at_7d = target_after.observed_at_7d;
        assert!(target_after.observed_at_5h.is_some_and(|at| at >= now));
        assert!(target_after.observed_at_7d.is_some_and(|at| at >= now));
        assert_eq!(target_after, expected_target);
        assert_eq!(sibling_after, sibling_quota);
        assert_eq!(
            crate::metrics::pool_utilization_value_for_tests(provider, "5h"),
            Some(0.995)
        );
        assert_eq!(
            crate::metrics::pool_utilization_value_for_tests(provider, "7d"),
            Some(0.99)
        );
        assert_eq!(
            crate::metrics::pool_utilization_value_for_tests(provider, "7d_oi"),
            Some(0.55)
        );

        let snapshots = pool.snapshot(provider, &accounts, None, None);
        let target_snapshot = &snapshots[0];
        assert!(target_snapshot.has_state);
        assert!(target_snapshot.near_quota);
        assert!(!target_snapshot.available);
        assert_eq!(target_snapshot.utilization_5h, Some(0.995));
        assert_eq!(target_snapshot.reset_5h, None);
        assert_eq!(target_snapshot.utilization_7d, Some(0.99));
        assert_eq!(target_snapshot.reset_7d, None);
        let sibling_snapshot = &snapshots[1];
        assert!(sibling_snapshot.has_state);
        assert!(sibling_snapshot.available);
        assert!(!sibling_snapshot.near_quota);

        let order = pool.select_order(provider, &accounts, None, None, None);
        assert_eq!(order, vec![1, 0]);

        let target_final = pool
            .raw_quota_for_test(&account_key(provider, &target))
            .unwrap()
            .1;
        assert_eq!(target_final, expected_target);
        let exported = pool.export_quotas();
        assert_eq!(exported.len(), 2);
        assert_eq!(
            exported
                .iter()
                .find(|(key, _)| *key == account_key(provider, &target))
                .map(|(_, quota)| quota),
            Some(&expected_target)
        );
        assert_eq!(
            exported
                .iter()
                .find(|(key, _)| *key == account_key(provider, &sibling))
                .map(|(_, quota)| quota),
            Some(&sibling_quota)
        );
    }

    #[test]
    fn usage_without_reset_preserves_header_reset() {
        let pool = AccountPool::new();
        let accounts = [account("a")];
        let future = unix_now() + 3_600;
        // A prior header records a future 5h reset.
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.5".to_string(),
                ),
                ("anthropic-ratelimit-unified-5h-reset", future.to_string()),
            ]),
        );
        // The usage poll applies without a resets_at — the future header reset
        // must survive.
        pool.note_usage(
            "anthropic",
            &accounts[0],
            &UsageSnapshot {
                five_hour: Some(UsageWindow {
                    utilization: 0.6,
                    resets_at: None,
                }),
                seven_day: None,
                seven_day_oi: None,
            },
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &accounts[0]))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_5h, Some(0.6));
        assert_eq!(quota.reset_5h, Some(future));
    }

    #[test]
    fn usage_without_reset_clears_past_stored_reset() {
        // Revision-3 fix (P2-3): a past stored reset must not survive an
        // omitted resets_at, or the next expire_stale_quota sweep would erase
        // the utilization this same call just wrote, and the next poll would
        // write it right back — an indefinite write/expire/rewrite cycle.
        let pool = AccountPool::new();
        let accounts = [account("a")];
        let past = unix_now().saturating_sub(1);
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.5".to_string(),
                ),
                ("anthropic-ratelimit-unified-7d-reset", past.to_string()),
            ]),
        );
        pool.note_usage(
            "anthropic",
            &accounts[0],
            &UsageSnapshot {
                five_hour: None,
                seven_day: Some(UsageWindow {
                    utilization: 0.7,
                    resets_at: None,
                }),
                seven_day_oi: None,
            },
        );
        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &accounts[0]))
            .unwrap()
            .quota;
        assert_eq!(quota.utilization_7d, Some(0.7));
        assert_eq!(quota.reset_7d, None);
    }

    #[test]
    fn cooldown_skips_accounts_and_all_cooled_uses_soonest_expiry() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c")];
        let sticky = pool.select_order("anthropic", &accounts, Some("sticky"), None, None)[0];
        pool.cooldown(
            "anthropic",
            &accounts[sticky],
            Duration::from_secs(30),
            "transport",
        );
        let available = pool.select_order("anthropic", &accounts, Some("sticky"), None, None);
        assert_eq!(available.len(), 3);
        assert_eq!(available[2], sticky);

        for (index, seconds) in [(0, 30), (1, 20), (2, 10)] {
            pool.cooldown(
                "anthropic",
                &accounts[index],
                Duration::from_secs(seconds),
                "transport",
            );
        }
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some("sticky"), None, None),
            vec![2, 1, 0]
        );
    }

    #[test]
    fn round_robin_counters_are_independent_per_provider() {
        let pool = AccountPool::new();
        let accounts = accounts();
        assert_eq!(pool.select_order("one", &accounts, None, None, None)[0], 0);
        assert_eq!(pool.select_order("one", &accounts, None, None, None)[0], 1);
        assert_eq!(pool.select_order("two", &accounts, None, None, None)[0], 0);
        assert_eq!(pool.select_order("one", &accounts, None, None, None)[0], 2);
        assert_eq!(pool.select_order("two", &accounts, None, None, None)[0], 1);
    }

    /// A blank `x-claude-code-session-id` is not a conversation.
    ///
    /// Non-vacuity: delete the `!session_id.is_empty()` filter in
    /// `select_order_inner` and every call here hashes `""` to the same
    /// constant slot, so the three assertions collapse onto one index.
    #[test]
    fn a_blank_session_id_round_robins_instead_of_pinning_one_account() {
        let pool = AccountPool::new();
        let accounts = accounts();
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(""), None, None)[0],
            0
        );
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(""), None, None)[0],
            1
        );
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(""), None, None)[0],
            2
        );
    }

    /// The blank id must not merely be *different* from a real one — it must
    /// share the round-robin counter a session-less request uses, or blank and
    /// session-less callers would still be two separate rotations.
    #[test]
    fn a_blank_session_id_shares_the_session_less_rotation() {
        let pool = AccountPool::new();
        let accounts = accounts();
        assert_eq!(
            pool.select_order("anthropic", &accounts, None, None, None)[0],
            0
        );
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(""), None, None)[0],
            1
        );
        assert_eq!(
            pool.select_order("anthropic", &accounts, None, None, None)[0],
            2
        );
    }

    #[test]
    fn classifies_upstream_responses() {
        let mut rejected = HeaderMap::new();
        rejected.insert(
            "anthropic-ratelimit-unified-5h-status",
            HeaderValue::from_static("rejected"),
        );
        assert_eq!(
            classify(StatusCode::TOO_MANY_REQUESTS, &rejected),
            FailoverAction::Rotate
        );
        assert_eq!(
            classify(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new()),
            FailoverAction::PauseSame
        );
        assert_eq!(
            classify(StatusCode::UNAUTHORIZED, &HeaderMap::new()),
            FailoverAction::RefreshRetry
        );
        assert_eq!(
            classify(StatusCode::SERVICE_UNAVAILABLE, &HeaderMap::new()),
            FailoverAction::Rotate
        );
        assert_eq!(
            classify(StatusCode::OK, &HeaderMap::new()),
            FailoverAction::Relay
        );
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &HeaderMap::new()),
            FailoverAction::Relay
        );
    }

    #[test]
    fn classifies_upstream_responses_kimi() {
        // classify_kimi mirrors classify except for the added 402 case: a
        // Kimi account with an inactive subscription membership returns 402
        // on every request, so it must rotate rather than relay.
        assert_eq!(
            classify_kimi(StatusCode::PAYMENT_REQUIRED, &HeaderMap::new()),
            FailoverAction::Rotate
        );
        assert_eq!(
            classify_kimi(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new()),
            FailoverAction::PauseSame
        );
        assert_eq!(
            classify_kimi(StatusCode::UNAUTHORIZED, &HeaderMap::new()),
            FailoverAction::RefreshRetry
        );
        assert_eq!(
            classify_kimi(StatusCode::SERVICE_UNAVAILABLE, &HeaderMap::new()),
            FailoverAction::Rotate
        );
        assert_eq!(
            classify_kimi(StatusCode::OK, &HeaderMap::new()),
            FailoverAction::Relay
        );
        assert_eq!(
            classify_kimi(StatusCode::BAD_REQUEST, &HeaderMap::new()),
            FailoverAction::Relay
        );
    }

    #[test]
    fn classifies_upstream_responses_codex() {
        // Codex quota/rejection headers are display-only, so every 429 rotates
        // rather than taking Anthropic's PauseSame path.
        assert_eq!(
            classify_codex(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new()),
            FailoverAction::Rotate
        );
        assert_eq!(
            classify_codex(StatusCode::UNAUTHORIZED, &HeaderMap::new()),
            FailoverAction::RefreshRetry
        );
        assert_eq!(
            classify_codex(StatusCode::SERVICE_UNAVAILABLE, &HeaderMap::new()),
            FailoverAction::Rotate
        );
        assert_eq!(
            classify_codex(StatusCode::OK, &HeaderMap::new()),
            FailoverAction::Relay
        );
        assert_eq!(
            classify_codex(StatusCode::BAD_REQUEST, &HeaderMap::new()),
            FailoverAction::Relay
        );
    }

    #[test]
    fn parses_numeric_retry_after() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("42"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(42)));
    }

    #[test]
    fn parses_decimal_retry_after_with_upward_rounding() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static(" 1.01 "));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(2)));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("0"));
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("0.0"));
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("0.5"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(1)));
    }

    #[test]
    fn preserves_extreme_retry_after_unclamped_and_saturates() {
        // Callers bound the value themselves; the parser must hand back the
        // requested deadline so retry policy can see it exceeds its budget.
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("7200"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(7200)));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("999999999999"));
        assert_eq!(
            retry_after(&headers),
            Some(Duration::from_secs(999_999_999_999))
        );

        // Past u64 seconds (with or without a fraction, and past u128 too),
        // a valid delta saturates rather than being discarded.
        for value in [
            "18446744073709551615.5",
            "18446744073709551616",
            "1234567890123456789012345678901234567890",
        ] {
            headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
            assert_eq!(
                retry_after(&headers),
                Some(Duration::from_secs(u64::MAX)),
                "{value} must saturate"
            );
        }
    }

    #[test]
    fn rejects_malformed_and_overlong_retry_after() {
        let mut headers = HeaderMap::new();
        for value in ["1e3", ".5", "1.", "-1", "nan", ""] {
            headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
            assert_eq!(retry_after(&headers), None, "{value} must be rejected");
        }
        let long = "1".repeat(129);
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&long).unwrap());
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn parses_http_date_retry_after() {
        // RFC 7231 date form: a deadline ~1h in the future is honored as a
        // positive wait rather than silently ignored (which would fall through
        // to computed backoff and retry before the server's requested deadline).
        let deadline = SystemTime::now() + Duration::from_secs(3600);
        let mut headers = HeaderMap::new();
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_str(&httpdate::fmt_http_date(deadline)).unwrap(),
        );
        let wait = retry_after(&headers).expect("http-date retry-after is honored");
        // HTTP-date has 1s resolution; allow a small slack around the ~3600s wait.
        assert!(
            wait <= Duration::from_secs(3600) && wait >= Duration::from_secs(3595),
            "expected ~3600s, got {wait:?}"
        );
    }

    #[test]
    fn past_http_date_retry_after_is_zero() {
        // A deadline already in the past means "retry now", not a fall-through.
        let deadline = SystemTime::now() - Duration::from_secs(3600);
        let mut headers = HeaderMap::new();
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_str(&httpdate::fmt_http_date(deadline)).unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
    }

    #[test]
    fn unparseable_retry_after_is_none() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-date"));
        assert_eq!(retry_after(&headers), None);
    }

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// Overwrite one account's observed quota directly, with a far-future reset
    /// so nothing in the test depends on wall-clock expiry.
    fn set_quota(
        pool: &AccountPool,
        provider: &str,
        account: &AccountConfig,
        edit: impl FnOnce(&mut QuotaState),
    ) {
        let mut entries = pool.entries.lock().expect("account health lock poisoned");
        let health = entries.entry(account_key(provider, account)).or_default();
        edit(&mut health.quota);
    }

    #[test]
    fn shared_window_exhausted_follows_the_per_window_rejection_rules() {
        let quota = |edit: &dyn Fn(&mut QuotaState)| {
            let mut quota = QuotaState::default();
            edit(&mut quota);
            shared_window_exhausted(&quota)
        };
        assert!(!quota(&|_| {}), "no observation is not exhausted");
        assert!(
            quota(&|q| q.status_7d = Some("rejected".into())),
            "weekly rejected"
        );
        assert!(
            quota(&|q| q.status_5h = Some("rejected".into())),
            "5-hour rejected"
        );
        assert!(
            quota(&|q| q.utilization_7d = Some(1.0)),
            "weekly observed at 100%"
        );
        assert!(
            !quota(&|q| q.utilization_5h = Some(0.99)),
            "99% can still serve"
        );
        assert!(
            !quota(&|q| q.status_7d_oi = Some("rejected".into())),
            "a Fable-only rejection leaves other models served"
        );
        // A stale aggregate rejection is ignored once per-window statuses
        // exist, exactly as selection ignores it.
        assert!(!quota(&|q| {
            q.status = Some("rejected".into());
            q.status_7d = Some("allowed".into());
        }));
        assert!(
            quota(&|q| q.status = Some("rejected".into())),
            "with no per-window status the aggregate is all there is"
        );
    }

    #[test]
    fn snapshot_reports_exhausted_only_for_a_used_up_shared_window() {
        let pool = AccountPool::new();
        let accounts = vec![account("spent"), account("warned"), account("fable-out")];
        set_quota(&pool, "anthropic", &accounts[0], |q| {
            q.utilization_7d = Some(1.0);
            q.status_7d = Some("rejected".into());
        });
        set_quota(&pool, "anthropic", &accounts[1], |q| {
            q.utilization_5h = Some(0.99);
            q.status_5h = Some("allowed_warning".into());
        });
        set_quota(&pool, "anthropic", &accounts[2], |q| {
            q.utilization_7d_oi = Some(1.0);
            q.status_7d_oi = Some("rejected".into());
        });
        // The snapshot reports observed accounts only; `set_quota` writes the
        // quota alone.
        for health in pool.entries.lock().unwrap().values_mut() {
            health.observed = true;
        }
        let snaps = pool.snapshot("anthropic", &accounts, None, None);
        assert!(snaps[0].exhausted);
        assert!(!snaps[1].exhausted, "near its threshold, not out");
        assert!(snaps[1].near_quota);
        assert!(!snaps[2].exhausted, "Fable-only");
    }

    const FABLE: Option<&str> = Some("claude-fable-5");
    const OPUS: Option<&str> = Some("claude-opus-4-8");

    #[test]
    fn max_utilization_resolution_has_no_default_and_no_clamp() {
        let mut acct = account("a");
        assert_eq!(
            resolved_max_utilization(QuotaWindow::Weekly, &acct, None),
            None
        );
        let pool = PoolConfig {
            hard_threshold: 0.5,
            default_max_utilization: Some(0.9),
            default_max_utilization_5h: Some(0.8),
            ..Default::default()
        };
        // Pool window default beats pool default; neither is clamped to hard.
        assert_eq!(
            resolved_max_utilization(QuotaWindow::FiveHour, &acct, Some(&pool)),
            Some(0.8)
        );
        assert_eq!(
            resolved_max_utilization(QuotaWindow::Fable, &acct, Some(&pool)),
            Some(0.9)
        );
        acct.max_utilization = Some(0.7);
        assert_eq!(
            resolved_max_utilization(QuotaWindow::FiveHour, &acct, Some(&pool)),
            Some(0.7)
        );
        acct.max_utilization_5h = Some(0.6);
        assert_eq!(
            resolved_max_utilization(QuotaWindow::FiveHour, &acct, Some(&pool)),
            Some(0.6)
        );
        // Account-level caps apply with no [server.pool].
        assert_eq!(
            resolved_max_utilization(QuotaWindow::Weekly, &acct, None),
            Some(0.7)
        );
    }

    #[test]
    fn fable_cap_excludes_for_fable_only_and_needs_observation() {
        // AE1 + AE3.
        let pool = AccountPool::new();
        let mut accts = accounts();
        accts[0].max_utilization_fable = Some(0.5);
        let reset = unix_now() + 3_600;
        // Unobserved 7d_oi never excludes (AE3, first half).
        for model in [FABLE, OPUS] {
            assert!(pool
                .select_order("anthropic", &accts, None, model, None)
                .contains(&0));
        }
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_7d_oi = Some(0.55);
            q.reset_7d_oi = Some(reset);
        });
        for session in ["s1", "s2", "s3", "s4", "s5"] {
            let fable = pool.select_order("anthropic", &accts, Some(session), FABLE, None);
            assert!(!fable.contains(&0), "capped for Fable: {fable:?}");
            assert_eq!(fable.len(), 3);
        }
        let opus = pool.select_order("anthropic", &accts, None, OPUS, None);
        assert!(opus.contains(&0), "Opus still selects the account");
    }

    #[test]
    fn five_hour_cap_excludes_for_every_model_and_returns_after_reset() {
        // AE4 + re-entry on reset.
        let pool = AccountPool::new();
        let mut accts = accounts();
        accts[1].max_utilization_5h = Some(0.8);
        set_quota(&pool, "anthropic", &accts[1], |q| {
            q.utilization_5h = Some(0.8);
            q.reset_5h = Some(unix_now() + 3_600);
        });
        for model in [None, OPUS, FABLE] {
            let order = pool.select_order("anthropic", &accts, None, model, None);
            assert!(!order.contains(&1), "{model:?}: {order:?}");
        }
        // The window resets: stale utilization is dropped and the account returns.
        set_quota(&pool, "anthropic", &accts[1], |q| {
            q.reset_5h = Some(unix_now() - 1);
        });
        let order = pool.select_order("anthropic", &accts, None, OPUS, None);
        assert!(order.contains(&1), "{order:?}");
    }

    #[test]
    fn fable_requests_also_honor_the_shared_weekly_cap() {
        let pool = AccountPool::new();
        let mut accts = accounts();
        accts[2].max_utilization_7d = Some(0.6);
        set_quota(&pool, "anthropic", &accts[2], |q| {
            q.utilization_7d = Some(0.6);
            q.reset_7d = Some(unix_now() + 3_600);
            // Fable bucket observed and low: the 7d cap must still apply.
            q.utilization_7d_oi = Some(0.1);
            q.reset_7d_oi = Some(unix_now() + 3_600);
        });
        for model in [OPUS, FABLE] {
            let order = pool.select_order("anthropic", &accts, None, model, None);
            assert!(!order.contains(&2), "{model:?}: {order:?}");
        }
    }

    #[test]
    fn soft_threshold_deprioritizes_below_the_hard_cap() {
        // AE5.
        let pool = AccountPool::new();
        let mut accts = vec![account("a"), account("b")];
        accts[0].threshold_fable = Some(0.4);
        accts[0].max_utilization_fable = Some(0.6);
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_7d_oi = Some(0.45);
            q.reset_7d_oi = Some(unix_now() + 3_600);
        });
        let order = pool.select_order("anthropic", &accts, Some("s"), FABLE, None);
        assert_eq!(order, vec![1, 0], "deprioritized but present");
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_7d_oi = Some(0.6);
        });
        let order = pool.select_order("anthropic", &accts, Some("s"), FABLE, None);
        assert_eq!(order, vec![1], "absent at the cap");
    }

    #[test]
    fn fable_cap_does_not_affect_codex_accounts() {
        // AE6: Codex reports no 7d_oi window, so the cap never fires.
        let pool = AccountPool::new();
        let mut accts = vec![account("a"), account("b")];
        accts[0].max_utilization_fable = Some(0.0);
        let order = pool.select_order("codex", &accts, None, FABLE, None);
        assert!(order.contains(&0));
        set_quota(&pool, "codex", &accts[0], |q| {
            q.utilization_5h = Some(0.3);
            q.utilization_7d = Some(0.3);
        });
        let order = pool.select_order("codex", &accts, None, FABLE, None);
        assert!(order.contains(&0));
    }

    #[test]
    fn capped_sticky_account_is_not_returned_by_the_fast_path() {
        let pool = AccountPool::new();
        let mut accts = accounts();
        let session = "capped-sticky";
        let sticky = pool.select_order("anthropic", &accts, Some(session), OPUS, None)[0];
        accts[sticky].max_utilization_5h = Some(0.5);
        set_quota(&pool, "anthropic", &accts[sticky], |q| {
            q.utilization_5h = Some(0.7);
            q.reset_5h = Some(unix_now() + 3_600);
        });
        let order = pool.select_order("anthropic", &accts, Some(session), OPUS, None);
        assert!(!order.contains(&sticky), "{order:?}");
        assert_eq!(order.len(), 3);
    }

    #[test]
    fn pool_level_caps_apply_and_all_capped_yields_empty_order() {
        let pool = AccountPool::new();
        let accts = accounts();
        let cfg = PoolConfig {
            default_max_utilization: Some(0.9),
            ..Default::default()
        };
        for acct in &accts {
            set_quota(&pool, "anthropic", acct, |q| {
                q.utilization_7d = Some(0.95);
                q.reset_7d = Some(unix_now() + 3_600);
            });
        }
        assert!(pool
            .select_order("anthropic", &accts, None, OPUS, Some(&cfg))
            .is_empty());
        // No cap configured: unchanged behavior, all four still selectable.
        assert_eq!(
            pool.select_order("anthropic", &accts, None, OPUS, None)
                .len(),
            4
        );
    }

    #[test]
    fn cap_exhaustion_reports_earliest_eligibility_and_ignores_uncapped_pools() {
        let pool = AccountPool::new();
        let mut accts = vec![account("a"), account("b"), account("c")];
        let now = unix_now();
        // Nothing capped (and one account merely paused): no exhaustion.
        accts[2].max_utilization_5h = Some(0.5);
        assert_eq!(pool.cap_exhaustion("anthropic", &accts, OPUS, None), None);
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_5h = Some(0.9);
            q.reset_5h = Some(now + 7_200);
        });
        // Unconfigured cap on account a: still not capped.
        assert_eq!(pool.cap_exhaustion("anthropic", &accts, OPUS, None), None);
        accts[0].max_utilization_5h = Some(0.5);
        accts[1].max_utilization_5h = Some(0.5);
        set_quota(&pool, "anthropic", &accts[1], |q| {
            q.utilization_5h = Some(0.9);
            q.reset_5h = Some(now + 1_800);
        });
        assert_eq!(
            pool.cap_exhaustion("anthropic", &accts, OPUS, None),
            Some(CapExhaustion {
                eligible_at: Some(now + 1_800)
            })
        );
        // A disabled capped account does not count.
        accts[0].disabled = true;
        accts[1].disabled = true;
        assert_eq!(pool.cap_exhaustion("anthropic", &accts, OPUS, None), None);
    }

    #[test]
    fn select_order_with_cap_reports_cap_exhaustion_only_while_capped() {
        let pool = AccountPool::new();
        let now = unix_now();
        let mut accts = vec![account("a"), account("b")];
        for (acct, reset) in accts.iter_mut().zip([now + 7_200, now + 1_800]) {
            acct.max_utilization_5h = Some(0.5);
            set_quota(&pool, "anthropic", acct, |q| {
                q.utilization_5h = Some(0.9);
                q.reset_5h = Some(reset);
            });
        }
        let (order, verdict) = pool.select_order_with_cap("anthropic", &accts, None, OPUS, None);
        let capped = Some(CapExhaustion {
            eligible_at: Some(now + 1_800),
        });
        assert!(order.is_empty());
        assert_eq!(verdict, capped);
        // Positive twin: with the quota cleared a fresh selection sees an uncapped pool.
        for acct in &accts {
            set_quota(&pool, "anthropic", acct, |q| q.utilization_5h = Some(0.1));
        }
        let (order, verdict) = pool.select_order_with_cap("anthropic", &accts, None, OPUS, None);
        assert!(!order.is_empty());
        assert_eq!(verdict, None);
    }

    #[test]
    fn cap_exhaustion_uses_only_the_selection_representative_of_aliases() {
        let pool = AccountPool::new();
        let now = unix_now();
        let mut rep = account_with_uuid("rep", "shared");
        rep.priority = 0;
        rep.max_utilization_7d = Some(0.5);
        let mut alias = account_with_uuid("alias", "shared");
        alias.priority = 1;
        alias.max_utilization_5h = Some(0.5);
        let accts = vec![alias, rep];
        set_quota(&pool, "anthropic", &accts[1], |q| {
            q.utilization_7d = Some(0.9);
            q.reset_7d = Some(now + 86_400);
            q.utilization_5h = Some(0.9);
            q.reset_5h = Some(now + 600);
        });
        assert_eq!(
            pool.cap_exhaustion("anthropic", &accts, OPUS, None),
            Some(CapExhaustion {
                eligible_at: Some(now + 86_400)
            })
        );
    }

    #[test]
    fn cap_exhaustion_skips_paused_accounts() {
        let pool = AccountPool::new();
        let mut accts = vec![account("a"), account("b")];
        accts[0].max_utilization_5h = Some(0.5);
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_5h = Some(0.9);
            q.reset_5h = Some(unix_now() + 1_800);
        });
        set_quota(&pool, "anthropic", &accts[1], |_| {});
        {
            let mut entries = pool.entries.lock().unwrap();
            for acct in &accts {
                entries
                    .get_mut(&account_key("anthropic", acct))
                    .unwrap()
                    .paused_providers
                    .insert("anthropic".to_string());
            }
        }
        assert_eq!(pool.cap_exhaustion("anthropic", &accts, OPUS, None), None);
    }

    #[test]
    fn snapshot_reports_cap_flags_and_scopes_availability_by_model() {
        let pool = AccountPool::new();
        let mut accts = vec![account("a"), account("b"), account("unseen")];
        accts[0].max_utilization_fable = Some(0.5);
        accts[1].max_utilization_5h = Some(0.5);
        accts[2].max_utilization = Some(0.0);
        let reset = unix_now() + 3_600;
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_7d_oi = Some(0.6);
            q.reset_7d_oi = Some(reset);
        });
        set_quota(&pool, "anthropic", &accts[1], |q| {
            q.utilization_5h = Some(0.6);
            q.reset_5h = Some(reset);
        });
        {
            let mut entries = pool.entries.lock().unwrap();
            for acct in &accts[..2] {
                entries
                    .get_mut(&account_key("anthropic", acct))
                    .unwrap()
                    .observed = true;
            }
        }
        // model = None: the Fable flag is still reported, but only the shared
        // cap removes availability.
        let none = pool.snapshot("anthropic", &accts, None, None);
        assert_eq!(
            (none[0].capped, none[0].capped_fable, none[0].available),
            (false, true, true)
        );
        assert_eq!(
            (none[1].capped, none[1].capped_fable, none[1].available),
            (true, false, false)
        );
        // Fable model: the Fable cap now removes availability too.
        let fable = pool.snapshot("anthropic", &accts, FABLE, None);
        assert_eq!((fable[0].capped_fable, fable[0].available), (true, false));
        assert!(!fable[1].available);
        // Unseen accounts are never capped.
        assert_eq!(
            (none[2].capped, none[2].capped_fable, none[2].available),
            (false, false, true)
        );
    }

    #[test]
    fn snapshot_cap_clearing_time_folds_observation_expiry() {
        // `expire_stale_quota` drops a capping observation at the end of its
        // lifetime, so the cap clears then when no earlier reset is known:
        // a reset-less 7d cap, and a Fable cap whose reset lies past it.
        let pool = AccountPool::new();
        let mut accts = vec![account("weekly"), account("fable")];
        accts[0].max_utilization_7d = Some(0.5);
        accts[1].max_utilization_fable = Some(0.5);
        let observed = unix_now() - 100;
        set_quota(&pool, "anthropic", &accts[0], |q| {
            q.utilization_7d = Some(0.6);
            q.observed_at_7d = Some(observed);
        });
        set_quota(&pool, "anthropic", &accts[1], |q| {
            q.utilization_7d_oi = Some(0.6);
            q.reset_7d_oi = Some(observed + 2 * WINDOW_7D_SECS);
            q.observed_at_7d_oi = Some(observed);
        });
        {
            let mut entries = pool.entries.lock().unwrap();
            for acct in &accts {
                entries
                    .get_mut(&account_key("anthropic", acct))
                    .unwrap()
                    .observed = true;
            }
        }
        let snapshot = pool.snapshot("anthropic", &accts, None, None);
        let expiry = Some(observed + WINDOW_7D_SECS);
        assert_eq!(
            (snapshot[0].cap_clears_at, snapshot[0].cap_clears_at_fable),
            (expiry, expiry)
        );
        assert_eq!(
            (snapshot[1].cap_clears_at, snapshot[1].cap_clears_at_fable),
            (None, expiry)
        );
    }

    #[test]
    fn snapshot_reports_the_resolved_cap_of_every_window_seen_or_not() {
        let pool = AccountPool::new();
        let config = PoolConfig {
            default_max_utilization: Some(0.9),
            default_max_utilization_fable: Some(0.4),
            ..Default::default()
        };
        // `window`: the 5h account-window override beats the account-level cap;
        // 7d and Fable fall back to the account-level cap, which in turn beats
        // the pool's per-window Fable default.
        let mut window = account("window");
        window.max_utilization = Some(0.7);
        window.max_utilization_5h = Some(0.5);
        // `plain` sets nothing: every window resolves to the pool defaults.
        let plain = account("plain");
        // `unseen` has no traffic at all, yet its caps are config.
        let mut unseen = account("unseen");
        unseen.max_utilization_7d = Some(0.25);
        let accts = vec![window, plain, unseen];
        for acct in &accts[..2] {
            set_quota(&pool, "anthropic", acct, |_| {});
        }
        {
            let mut entries = pool.entries.lock().unwrap();
            for acct in &accts[..2] {
                entries
                    .get_mut(&account_key("anthropic", acct))
                    .unwrap()
                    .observed = true;
            }
        }
        let caps = |s: &AccountSnapshot| {
            (
                s.has_state,
                s.max_utilization_5h,
                s.max_utilization_7d,
                s.max_utilization_fable,
            )
        };
        let snaps = pool.snapshot("anthropic", &accts, None, Some(&config));
        assert_eq!(caps(&snaps[0]), (true, Some(0.5), Some(0.7), Some(0.7)));
        assert_eq!(caps(&snaps[1]), (true, Some(0.9), Some(0.9), Some(0.4)));
        assert_eq!(caps(&snaps[2]), (false, Some(0.9), Some(0.25), Some(0.4)));

        // Without `[server.pool]` only account-level caps remain; absent ones
        // serialize as null, not as a missing key.
        let bare = pool.snapshot("anthropic", &accts, None, None);
        assert_eq!(caps(&bare[0]), (true, Some(0.5), Some(0.7), Some(0.7)));
        assert_eq!(caps(&bare[1]), (true, None, None, None));
        assert_eq!(caps(&bare[2]), (false, None, Some(0.25), None));
        let json = serde_json::to_value(&bare[1]).unwrap();
        assert!(json["max_utilization_5h"].is_null() && json["max_utilization_fable"].is_null());
    }

    #[test]
    fn cap_exclusion_reports_latest_reset_among_capping_windows() {
        let mut acct = account("a");
        acct.max_utilization = Some(0.5);
        let quota = QuotaState {
            utilization_5h: Some(0.6),
            reset_5h: Some(1_000),
            utilization_7d: Some(0.7),
            reset_7d: Some(5_000),
            utilization_7d_oi: Some(0.1),
            reset_7d_oi: Some(9_000),
            ..Default::default()
        };
        assert_eq!(
            cap_exclusion(&quota, &acct, true, None),
            Some(CapExhaustion {
                eligible_at: Some(5_000)
            })
        );
        let unknown = QuotaState {
            reset_7d: None,
            ..quota.clone()
        };
        assert_eq!(
            cap_exclusion(&unknown, &acct, false, None),
            Some(CapExhaustion { eligible_at: None })
        );
        // No reset but an observation: the lifetime end is the deadline.
        let observed = QuotaState {
            observed_at_7d: Some(100),
            ..unknown.clone()
        };
        assert_eq!(
            cap_exclusion(&observed, &acct, false, None),
            Some(CapExhaustion {
                eligible_at: Some(100 + WINDOW_7D_SECS)
            })
        );
        // A reset later than the observation lifetime is capped by it.
        let late = QuotaState {
            reset_7d: Some(100 + WINDOW_7D_SECS + 50_000),
            ..observed.clone()
        };
        assert_eq!(
            cap_exclusion(&late, &acct, false, None),
            Some(CapExhaustion {
                eligible_at: Some(100 + WINDOW_7D_SECS)
            })
        );
        assert_eq!(
            cap_exclusion(&QuotaState::default(), &acct, true, None),
            None
        );
    }

    #[test]
    fn threshold_resolution_prefers_most_specific_and_caps_at_hard() {
        let pool = PoolConfig {
            hard_threshold: 0.9,
            default_threshold: Some(0.5),
            default_threshold_5h: Some(0.6),
            ..Default::default()
        };
        let mut acct = account("a");
        // Pool defaults: the per-window value wins over the shared default.
        assert_eq!(
            resolved_threshold(QuotaWindow::FiveHour, &acct, Some(&pool)),
            0.6
        );
        assert_eq!(
            resolved_threshold(QuotaWindow::Weekly, &acct, Some(&pool)),
            0.5
        );
        assert_eq!(
            resolved_threshold(QuotaWindow::Fable, &acct, Some(&pool)),
            0.5
        );
        // An account-level threshold beats every pool default…
        acct.threshold = Some(0.7);
        assert_eq!(
            resolved_threshold(QuotaWindow::FiveHour, &acct, Some(&pool)),
            0.7
        );
        // …and the account's per-window value beats the account default, but
        // never escapes the hard backstop.
        acct.threshold_5h = Some(0.95);
        assert_eq!(
            resolved_threshold(QuotaWindow::FiveHour, &acct, Some(&pool)),
            0.9
        );
        // Without [server.pool] the account threshold still applies, capped at
        // the legacy 0.98 backstop; nothing configured resolves to the backstop.
        assert_eq!(resolved_threshold(QuotaWindow::Weekly, &acct, None), 0.7);
        assert_eq!(
            resolved_threshold(QuotaWindow::Weekly, &account("bare"), None),
            SWITCH_THRESHOLD
        );
    }

    fn usage_5h(utilization: f64, resets_at: u64) -> UsageSnapshot {
        UsageSnapshot {
            five_hour: Some(UsageWindow {
                utilization,
                resets_at: Some(resets_at),
            }),
            seven_day: None,
            seven_day_oi: None,
        }
    }

    fn headroom(pool: &AccountPool, provider: &str, window: &str, now: u64) -> Option<f64> {
        pool.pool_headroom_seconds(now)
            .into_iter()
            .find(|(upstream, w, _)| upstream == provider && *w == window)
            .map(|(_, _, value)| value)
    }

    fn headroom_5h(pool: &AccountPool, provider: &str, now: u64) -> Option<f64> {
        headroom(pool, provider, "5h", now)
    }

    #[test]
    fn pool_headroom_is_the_maximum_across_enabled_accounts() {
        let pool = AccountPool::new();
        let provider = "headroom-max";
        let (tight, loose) = (account("tight"), account("loose"));
        pool.sync_enabled_accounts(provider, &[tight.clone(), loose.clone()]);
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(provider, &tight, &usage_5h(0.5, reset));
        pool.note_usage(provider, &loose, &usage_5h(0.1, reset));

        let expected = window_headroom(0.1, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, now);
        assert!(expected > 0.0);
        assert_eq!(headroom_5h(&pool, provider, now), Some(expected));
        assert_eq!(headroom(&pool, provider, "7d", now), None);
    }

    #[test]
    fn pool_headroom_excludes_disabled_and_paused_accounts() {
        let pool = AccountPool::new();
        let provider = "headroom-excluded";
        let tight = account("tight");
        let disabled = AccountConfig {
            disabled: true,
            ..account("disabled")
        };
        let paused = account("paused");
        let all = [tight.clone(), disabled.clone(), paused.clone()];
        pool.sync_enabled_accounts(provider, &all);
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(provider, &tight, &usage_5h(0.5, reset));
        pool.note_usage(provider, &disabled, &usage_5h(0.1, reset));
        pool.note_usage(provider, &paused, &usage_5h(0.05, reset));
        pool.set_paused(provider, &paused, true);

        let expected = window_headroom(0.5, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, now);
        assert_eq!(headroom_5h(&pool, provider, now), Some(expected));

        pool.set_paused(provider, &paused, false);
        let resumed = window_headroom(0.05, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, now);
        assert_eq!(headroom_5h(&pool, provider, now), Some(resumed));
    }

    #[test]
    fn pool_headroom_omits_series_when_unconstrained() {
        let pool = AccountPool::new();
        let provider = "headroom-infinite";
        let acct = account("a");
        pool.sync_enabled_accounts(provider, std::slice::from_ref(&acct));
        let now = unix_now();
        pool.note_usage(provider, &acct, &usage_5h(0.0, now + 9_000));
        assert_eq!(headroom_5h(&pool, provider, now), None);

        // Positive utilization with no reset projects nothing either.
        let no_reset = account("no-reset");
        let no_reset_provider = "headroom-no-reset";
        pool.sync_enabled_accounts(no_reset_provider, std::slice::from_ref(&no_reset));
        pool.note_quota(
            no_reset_provider,
            &no_reset,
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.4".to_string(),
            )]),
        );
        assert_eq!(headroom_5h(&pool, no_reset_provider, now), None);
    }

    #[test]
    fn pool_headroom_counts_an_account_without_utilization_as_unconstrained() {
        let pool = AccountPool::new();
        let provider = "headroom-unobserved";
        let (fresh, exhausted) = (account("fresh"), account("exhausted"));
        pool.sync_enabled_accounts(provider, &[fresh.clone(), exhausted.clone()]);
        let now = unix_now();
        pool.note_usage(provider, &fresh, &usage_5h(0.5, now + 9_000));
        pool.entries
            .lock()
            .unwrap()
            .get_mut(&account_key(provider, &fresh))
            .unwrap()
            .quota
            .utilization_5h = None;
        pool.note_usage(provider, &exhausted, &usage_5h(0.99, now + 1_800));
        assert_eq!(headroom_5h(&pool, provider, now), None);
    }

    #[test]
    fn pool_headroom_refreshes_every_provider_sharing_an_account() {
        let pool = AccountPool::new();
        let (alias_a, alias_b) = ("headroom-alias-a", "headroom-alias-b");
        let mut shared = account("shared");
        shared.store_family = Some(StoreFamily::Chatgpt);
        shared.store_entry = true;
        assert_eq!(account_key(alias_a, &shared), account_key(alias_b, &shared));
        pool.sync_enabled_accounts(alias_a, std::slice::from_ref(&shared));
        pool.sync_enabled_accounts(alias_b, std::slice::from_ref(&shared));
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(alias_a, &shared, &usage_5h(0.5, reset));
        let expected = window_headroom(0.5, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, now);
        assert_eq!(headroom_5h(&pool, alias_a, now), Some(expected));
        assert_eq!(headroom_5h(&pool, alias_b, now), Some(expected));
    }

    #[test]
    fn pool_headroom_exhausted_window_reports_negative_time_to_reset() {
        let pool = AccountPool::new();
        let provider = "headroom-exhausted";
        let acct = account("a");
        pool.sync_enabled_accounts(provider, std::slice::from_ref(&acct));
        let now = unix_now();
        pool.note_usage(provider, &acct, &usage_5h(0.99, now + 1_800));
        assert_eq!(headroom_5h(&pool, provider, now), Some(-1_800.0));
    }

    #[test]
    fn pool_headroom_is_emitted_without_pool_config_and_follows_hard_threshold() {
        let pool = AccountPool::new();
        let provider = "headroom-no-pool";
        let acct = account("a");
        pool.sync_enabled_accounts(provider, std::slice::from_ref(&acct));
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(provider, &acct, &usage_5h(0.985, reset));
        assert_eq!(headroom_5h(&pool, provider, now), Some(-9_000.0));

        let strict = PoolConfig {
            hard_threshold: 0.99,
            ..Default::default()
        };
        pool.note_pool_config(Some(&strict));
        pool.note_usage(provider, &acct, &usage_5h(0.985, reset));
        let expected = window_headroom(0.985, Some(reset), WINDOW_5H_SECS, 0.99, now);
        assert_eq!(headroom_5h(&pool, provider, now), Some(expected));
    }

    #[test]
    fn pool_headroom_follows_membership_changes_and_forgotten_identities() {
        let pool = AccountPool::new();
        let provider = "headroom-membership";
        let (tight, loose) = (account("tight"), account("loose"));
        pool.sync_enabled_accounts(provider, &[tight.clone(), loose.clone()]);
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(provider, &tight, &usage_5h(0.5, reset));
        pool.note_usage(provider, &loose, &usage_5h(0.1, reset));

        let disabled = AccountConfig {
            disabled: true,
            ..loose.clone()
        };
        pool.sync_enabled_accounts(provider, &[tight.clone(), disabled]);
        let expected = window_headroom(0.5, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, now);
        assert_eq!(headroom_5h(&pool, provider, now), Some(expected));

        pool.sync_enabled_accounts(provider, &[]);
        assert_eq!(headroom_5h(&pool, provider, now), None);

        let forgotten_provider = "headroom-forgotten";
        let mut stored = account("stored");
        stored.store_family = Some(StoreFamily::Chatgpt);
        stored.store_entry = true;
        pool.sync_enabled_accounts(forgotten_provider, std::slice::from_ref(&stored));
        pool.note_usage(forgotten_provider, &stored, &usage_5h(0.5, reset));
        assert!(headroom_5h(&pool, forgotten_provider, now).is_some());
        pool.forget_identity(StoreFamily::Chatgpt, "stored", Some("stored"));
        assert_eq!(headroom_5h(&pool, forgotten_provider, now), None);
    }

    #[test]
    fn pool_headroom_expires_at_the_observation_cap_when_it_precedes_the_reset() {
        let pool = AccountPool::new();
        let provider = "headroom-cap";
        let acct = account("a");
        pool.sync_enabled_accounts(provider, std::slice::from_ref(&acct));
        let now = unix_now();
        pool.note_usage(provider, &acct, &usage_5h(0.5, now + 9_000));
        pool.entries
            .lock()
            .unwrap()
            .get_mut(&account_key(provider, &acct))
            .unwrap()
            .quota
            .observed_at_5h = Some(now + 100 - WINDOW_5H_SECS);

        assert!(headroom_5h(&pool, provider, now + 50).is_some());
        assert_eq!(headroom_5h(&pool, provider, now + 200), None);
    }

    #[test]
    fn pool_headroom_reads_the_live_hard_threshold() {
        let pool = AccountPool::new();
        let provider = "headroom-live-threshold";
        let acct = account("a");
        pool.sync_enabled_accounts(provider, std::slice::from_ref(&acct));
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(provider, &acct, &usage_5h(0.5, reset));
        let before = window_headroom(0.5, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, now);
        assert_eq!(headroom_5h(&pool, provider, now), Some(before));

        let strict = PoolConfig {
            hard_threshold: 0.4,
            ..Default::default()
        };
        pool.note_pool_config(Some(&strict));
        assert_eq!(headroom_5h(&pool, provider, now), Some(-9_000.0));
    }

    #[test]
    fn pool_headroom_is_computed_at_collection_time() {
        let pool = AccountPool::new();
        let provider = "headroom-fresh";
        let acct = account("a");
        pool.sync_enabled_accounts(provider, std::slice::from_ref(&acct));
        let now = unix_now();
        let reset = now + 9_000;
        pool.note_usage(provider, &acct, &usage_5h(0.5, reset));

        let at_start = headroom_5h(&pool, provider, now).unwrap();
        let later = now + 3_000;
        let at_later = headroom_5h(&pool, provider, later).unwrap();
        assert_eq!(
            at_later,
            window_headroom(0.5, Some(reset), WINDOW_5H_SECS, SWITCH_THRESHOLD, later)
        );
        assert_ne!(at_start, at_later);
        assert_eq!(headroom_5h(&pool, provider, reset), None);
    }

    #[test]
    fn window_headroom_projects_exhaustion_minus_reset() {
        let now = 1_000_000;
        // Already at/past the threshold: no headroom at all.
        assert_eq!(
            window_headroom(0.6, Some(now + 100), WINDOW_5H_SECS, 0.5, now),
            f64::NEG_INFINITY
        );
        // No usage yet, or no reset instant: no evidence of pressure.
        assert_eq!(
            window_headroom(0.0, Some(now + 100), WINDOW_5H_SECS, 0.5, now),
            f64::INFINITY
        );
        assert_eq!(
            window_headroom(0.4, None, WINDOW_5H_SECS, 0.5, now),
            f64::INFINITY
        );
        // Halfway through the 5h window at 0.25 of a 1.0 threshold: exhaustion
        // in 3× the elapsed 9000s, reset in 9000s → +18000s of margin.
        let headroom = window_headroom(0.25, Some(now + 9_000), WINDOW_5H_SECS, 1.0, now);
        assert!((headroom - 18_000.0).abs() < 1e-6, "got {headroom}");
        // 0.9 burned in the first 1800s of the window: the 0.98 threshold is
        // ~160s away but the reset is 16200s away → deeply negative.
        let headroom = window_headroom(0.9, Some(now + 16_200), WINDOW_5H_SECS, 0.98, now);
        assert!(headroom < -15_000.0, "got {headroom}");
    }

    #[test]
    fn observation_time_never_feeds_headroom() {
        // F2 (a reset synthesized from observed_at) was rejected during design
        // because it would corrupt window_headroom's burn-rate math.
        // observed_at_5h must have zero effect on headroom or `near`: this
        // holds reset at None and utilization under threshold, with
        // burn_rate_avoidance on, so any headroom leak from observed_at would
        // flip `near` to true.
        let quota = QuotaState {
            utilization_5h: Some(0.3),
            reset_5h: None,
            observed_at_5h: Some(unix_now().saturating_sub(60)),
            ..Default::default()
        };
        let pool_cfg = PoolConfig {
            burn_rate_avoidance: true,
            ..Default::default()
        };
        let assessment = assess_quota(&quota, &account("a"), false, Some(&pool_cfg), unix_now());
        assert!(
            !assessment.near,
            "a reset-less window under threshold is never near, regardless of observed_at"
        );
        assert_eq!(
            assessment.headroom,
            f64::INFINITY,
            "observed_at must not feed headroom"
        );
    }

    #[test]
    fn account_threshold_override_rotates_backup_account_early() {
        let pool = AccountPool::new();
        let mut accounts = accounts();
        let session = "acct-threshold";
        let cfg = PoolConfig::default();
        let rotation = pool.select_order("anthropic", &accounts, Some(session), None, Some(&cfg));
        let sticky = rotation[0];
        // A backup account keeps a low personal threshold; 0.6 utilization is
        // fine for everyone else but "near" for it.
        accounts[sticky].threshold = Some(0.5);
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.6".to_string(),
            )]),
        );
        let order = pool.select_order("anthropic", &accounts, Some(session), None, Some(&cfg));
        assert_ne!(order[0], sticky);
        assert_eq!(order.last(), Some(&sticky));
    }

    #[test]
    fn burn_rate_avoidance_rotates_fast_burning_sticky_account() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let session = "burn-rate";
        let ordering_only = PoolConfig::default();
        let avoid = PoolConfig {
            burn_rate_avoidance: true,
            ..Default::default()
        };
        let rotation = pool.select_order(
            "anthropic",
            &accounts,
            Some(session),
            None,
            Some(&ordering_only),
        );
        let sticky = rotation[0];
        // 0.9 burned just 30 minutes into the 5h window: projected to exhaust
        // the backstop long before the reset 4.5h away.
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.9".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (unix_now() + 16_200).to_string(),
                ),
            ]),
        );
        // Headroom only orders; without avoidance the sticky account stays.
        assert_eq!(
            pool.select_order(
                "anthropic",
                &accounts,
                Some(session),
                None,
                Some(&ordering_only)
            )[0],
            sticky
        );
        let avoided = pool.select_order("anthropic", &accounts, Some(session), None, Some(&avoid));
        assert_ne!(avoided[0], sticky);
        assert_eq!(avoided.last(), Some(&sticky));
    }

    #[test]
    fn priority_orders_available_accounts_in_both_modes() {
        for cfg in [None, Some(PoolConfig::default())] {
            let pool = AccountPool::new();
            let mut accounts = accounts();
            // Sessionless: the failover sort is observed on a request whose
            // round-robin start slot (0 on a fresh pool) is the near account. A
            // session's head is its rendezvous placement instead (ADR-0008), so
            // a session request no longer shows this sort at the front.
            let rotation: Vec<usize> = (0..accounts.len()).collect();
            let sticky = rotation[0];
            pool.note_quota(
                "anthropic",
                &accounts[sticky],
                &quota_headers(&[(
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.99".to_string(),
                )]),
            );
            // Prefer what would otherwise be the last rotation slot.
            let preferred = *rotation.last().unwrap();
            accounts[preferred].priority = 1;
            let order = pool.select_order("anthropic", &accounts, None, None, cfg.as_ref());
            assert_eq!(order[0], preferred, "pool config: {cfg:?}");
            assert_eq!(order.last(), Some(&sticky), "pool config: {cfg:?}");
        }
    }

    #[test]
    fn all_near_accounts_fall_back_to_headroom_order() {
        // Every account trips burn-rate avoidance: instead of emptying the
        // pool (or piling up in rotation order), selection degrades to
        // best-projected-margin first.
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig {
            burn_rate_avoidance: true,
            ..Default::default()
        };
        let now = unix_now();
        // Same 0.9 utilization, increasingly distant resets: the further the
        // reset, the earlier in the window the burn happened and the worse the
        // projected margin.
        for (index, reset_in) in [(0usize, 16_200u64), (1, 9_000), (2, 3_600)] {
            pool.note_quota(
                "anthropic",
                &accounts[index],
                &quota_headers(&[
                    (
                        "anthropic-ratelimit-unified-5h-utilization",
                        "0.9".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-5h-reset",
                        (now + reset_in).to_string(),
                    ),
                ]),
            );
        }
        // Session-less: the first request's round-robin slot is account 0.
        assert_eq!(
            pool.select_order("anthropic", &accounts, None, None, Some(&cfg)),
            vec![2, 1, 0]
        );
        // A session keeps its own ranking among near accounts, so it does not
        // follow headroom from one account to the next. This one ranks
        // account 0 first, where headroom puts it last.
        let session = session_sticky_to(0, &accounts);
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg)),
            session_ranking(&session, &accounts)
        );
    }

    #[test]
    fn all_near_bucket_honors_priority_before_headroom() {
        // The near_soft fallback tiebreaks on priority first (mirroring
        // available_under): a configured primary stays preferred even when its
        // burn-rate headroom is the worst of the pool, so a backup never
        // overtakes it on a tiny margin slip.
        let pool = AccountPool::new();
        let mut accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig {
            burn_rate_avoidance: true,
            ..Default::default()
        };
        let now = unix_now();
        // Same utilization, resets chosen so headroom order alone would sort
        // [2, 1, 0] (account 0 last — see the test above).
        for (index, reset_in) in [(0usize, 16_200u64), (1, 9_000), (2, 3_600)] {
            pool.note_quota(
                "anthropic",
                &accounts[index],
                &quota_headers(&[
                    (
                        "anthropic-ratelimit-unified-5h-utilization",
                        "0.9".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-5h-reset",
                        (now + reset_in).to_string(),
                    ),
                ]),
            );
        }
        // Designate the worst-headroom account as the primary: priority wins.
        // Session-less, so headroom orders the rest; the first request's
        // round-robin slot is account 0.
        accounts[0].priority = 1;
        assert_eq!(
            pool.select_order("anthropic", &accounts, None, None, Some(&cfg)),
            vec![0, 2, 1]
        );
        // A session ranks the rest its own way, but never above the primary.
        // This one ranks account 1 first, where headroom puts it last.
        let session = session_sticky_to(1, &accounts);
        let rest = session_ranking(&session, &accounts)
            .into_iter()
            .filter(|&index| index != 0);
        assert_eq!(
            pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg)),
            std::iter::once(0).chain(rest).collect::<Vec<_>>()
        );
    }

    #[test]
    fn available_accounts_order_by_burn_rate_headroom() {
        // With [server.pool] set, equal-priority accounts still under their soft
        // threshold order by largest projected headroom first — the headline
        // burn-rate-aware ordering. (Distinct from the near_soft bucket, which
        // all_near_accounts_fall_back_to_headroom_order covers.) Session-less:
        // a session keeps its own ranking instead, which
        // a_displaced_session_keeps_one_fallback_while_headroom_shifts covers.
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig::default();
        // Push account 0, the first request's round-robin slot, near quota so
        // the available_under sort runs (a healthy round-robin account
        // short-circuits to rotation order).
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );
        // Both remaining accounts stay well under threshold (0.3) but burn at
        // different rates. The faster one comes first in rotation order, so
        // only the headroom sort can put the slower one ahead of it.
        let (fast, slow) = (1, 2);
        note_5h(&pool, &accounts[fast], "0.3", 16_200);
        note_5h(&pool, &accounts[slow], "0.3", 3_600);
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(order[0], slow, "larger-headroom account sorts first");
        assert_eq!(order[1], fast, "faster-burning account sorts after");
        assert_eq!(
            order.last(),
            Some(&0),
            "near round-robin account sorts last"
        );
    }

    #[test]
    fn a_displaced_session_keeps_one_fallback_while_headroom_shifts() {
        // Headroom changes after every response. A session that has left its
        // sticky account must not follow it from one account to the next:
        // each move is a full prompt-cache miss on the new account.
        let accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig::default();
        // Account 0 is both this session's sticky account and the first
        // session-less request's round-robin slot, so one fixture compares
        // the two.
        let session = session_sticky_to(0, &accounts);
        let ranking = session_ranking(&session, &accounts);
        let (next, last) = (ranking[1], ranking[2]);
        // Headroom favours one fallback, then the other; a fresh pool each
        // time keeps the round-robin slot on account 0.
        for (roomier, tighter) in [(last, next), (next, last)] {
            let pool = AccountPool::new();
            pool.note_quota(
                "anthropic",
                &accounts[0],
                &quota_headers(&[(
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.99".to_string(),
                )]),
            );
            note_5h(&pool, &accounts[roomier], "0.3", 3_600);
            note_5h(&pool, &accounts[tighter], "0.3", 16_200);
            assert_eq!(
                pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg)),
                vec![next, last, 0],
                "the session keeps its own fallback whichever account has more headroom"
            );
            assert_eq!(
                pool.select_order("anthropic", &accounts, None, None, Some(&cfg)),
                vec![roomier, tighter, 0],
                "a session-less request still takes the larger headroom first"
            );
        }
    }

    #[test]
    fn a_session_settles_where_its_failover_went() {
        // A 429 on the sticky account fails the request over to the next
        // account in the session's order, and cools the sticky account. The
        // next request must go to that same account, not to a third one on
        // headroom: two moves would cost the session its cache twice.
        let accounts = accounts();
        let cfg = PoolConfig::default();
        for id in 0..32 {
            let session = format!("failover-{id}");
            let pool = AccountPool::new();
            let ranking =
                pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg));
            assert_eq!(ranking, session_ranking(&session, &accounts));
            pool.cooldown(
                "anthropic",
                &accounts[ranking[0]],
                Duration::from_secs(60),
                "transport",
            );
            // Give the failover target the least headroom of the rest, so
            // headroom alone would send the session elsewhere.
            for (offset, &index) in ranking[1..].iter().enumerate() {
                let reset_in = [16_200u64, 9_000, 3_600][offset];
                note_5h(&pool, &accounts[index], "0.3", reset_in);
            }
            let order = pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg));
            assert_eq!(order[..3], ranking[1..], "session {session}");
            assert_eq!(order[3], ranking[0], "the cooled sticky account sorts last");
        }
    }

    #[test]
    fn adding_or_removing_an_account_moves_only_its_own_sessions() {
        // The sticky account comes from rendezvous hashing, not a hash modulo
        // the account count: adding an account moves only the sessions that
        // now rank it first, and removing it moves only those back.
        let pool = AccountPool::new();
        let before = accounts();
        // Inserted mid-list, so every later index shifts: configuration order
        // must not matter either.
        let mut after = before.clone();
        after.insert(1, account("e"));
        let sessions = 400;
        let mut moved = 0;
        for id in 0..sessions {
            let session = format!("session-{id}");
            let old =
                &before[pool.select_order("anthropic", &before, Some(&session), None, None)[0]];
            let new = &after[pool.select_order("anthropic", &after, Some(&session), None, None)[0]];
            if old.name != new.name {
                assert_eq!(
                    new.name, "e",
                    "{session} moved to an account that was already there"
                );
                moved += 1;
            }
        }
        // About one in five; a hash modulo the account count moves about
        // four in five.
        assert!(
            (sessions / 10..sessions / 3).contains(&moved),
            "{moved} of {sessions} sessions moved"
        );
    }

    #[test]
    fn session_ranking_is_pinned_rendezvous_over_identities() {
        // Recomputed here independently of `rank_for_session`, so a change to
        // the scoring (which would move every session at once on upgrade)
        // fails here. An alias scores as the account it aliases.
        let accounts = vec![
            account("named"),
            account_with_uuid("verified", "uuid-1"),
            account_with_uuid("alias", "uuid-1"),
            account("c"),
            account("d"),
            account("e"),
            account("f"),
        ];
        let digest = Sha256::digest(b"pinned");
        let session = u64::from_be_bytes(digest[..8].try_into().unwrap());
        let score = |identity: &str| {
            // FNV-1a 64, then the SplitMix64 finalizer.
            let hash = identity.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            });
            let mut z = session ^ hash;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        };
        let mut expected = [
            (0, "named"),
            (1, "uuid-1"),
            (3, "c"),
            (4, "d"),
            (5, "e"),
            (6, "f"),
        ]
        .map(|(index, identity)| (score(identity), index));
        expected.sort_by_key(|&(score, _)| std::cmp::Reverse(score));
        assert_eq!(
            session_ranking("pinned", &accounts),
            expected
                .into_iter()
                .map(|(_, index)| index)
                .collect::<Vec<_>>()
        );
        assert_eq!(session_score("pinned", "uuid-1"), score("uuid-1"));
    }

    #[test]
    fn cached_identity_hashes_score_exactly_as_session_score() {
        // Selection scores each identity from the hashes its first session
        // selection cached on the health entry. They must give exactly the
        // scores `session_score` and the kind-aware tie score compute from
        // the strings, or a session would rank differently in selection than
        // in `rank_for_session`.
        let pool = AccountPool::new();
        let accounts = vec![
            account("first"),
            account_with_uuid("second", "first"),
            account_with_uuid("verified", "uuid-1"),
            account_with_uuid("alias", "uuid-1"),
        ];
        for session in ["pinned", "session-7", "another"] {
            pool.select_order("anthropic", &accounts, Some(session), None, None);
            let entries = pool.entries.lock().unwrap();
            for (index, account) in accounts.iter().enumerate() {
                let key = account_key("anthropic", account);
                let hashes = entries[&key]
                    .identity_hashes
                    .expect("a session selection caches the hashes");
                let (score, tie) = hashes.score(session_key(session));
                let identity = account_identity(account);
                assert_eq!(score, session_score(session, identity), "account #{index}");
                let tied = format!("{}\0{identity}", identity_kind(&key.identity));
                assert_eq!(tie, session_score(session, &tied), "account #{index}");
            }
        }
    }

    #[test]
    fn identities_sharing_one_string_split_sessions_whatever_the_order() {
        // An explicit uuid equal to another account's name: two distinct
        // identities that score the same for every session.
        let forward = vec![account("first"), account_with_uuid("second", "first")];
        let reversed = vec![forward[1].clone(), forward[0].clone()];
        // An alias of the uuid account inserted ahead of both changes which
        // representative comes first, and must not move a session either.
        let aliased = vec![
            account_with_uuid("second-alias", "first"),
            forward[0].clone(),
            forward[1].clone(),
        ];
        let pool = AccountPool::new();
        let sticky_name = |accounts: &[AccountConfig], session: &str| {
            let order = pool.select_order("anthropic", accounts, Some(session), None, None);
            let sticky = &accounts[order[0]];
            // An alias stands for the uuid account.
            if sticky.uuid.is_some() {
                "second"
            } else {
                "first"
            }
        };
        let mut first = 0;
        for id in 0..200 {
            let session = format!("session-{id}");
            let expected = sticky_name(&forward, &session);
            assert_eq!(sticky_name(&reversed, &session), expected, "{session}");
            assert_eq!(sticky_name(&aliased, &session), expected, "{session}");
            first += usize::from(expected == "first");
        }
        assert!(
            (50..150).contains(&first),
            "{first} of 200 on the name-keyed account"
        );
    }

    #[test]
    fn accounts_past_hard_threshold_sort_after_soft_near_accounts() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let cfg = PoolConfig {
            default_threshold: Some(0.5),
            ..Default::default()
        };
        // Sessionless: the failover sort is observed on a request whose
        // round-robin start slot (0 on a fresh pool) is the near account. A
        // session's head is its rendezvous placement instead (ADR-0008), so
        // a session request no longer shows this sort at the front.
        let rotation: Vec<usize> = (0..accounts.len()).collect();
        // Sticky account past the hard backstop, the next one past only the
        // soft threshold, the rest untouched.
        for (offset, utilization) in [(0usize, "0.99"), (1, "0.6")] {
            pool.note_quota(
                "anthropic",
                &accounts[rotation[offset]],
                &quota_headers(&[(
                    "anthropic-ratelimit-unified-5h-utilization",
                    utilization.to_string(),
                )]),
            );
        }
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(order[..2], [rotation[2], rotation[3]]);
        assert_eq!(order[2], rotation[1], "soft-near sorts before hard-over");
        assert_eq!(order[3], rotation[0], "hard-over sorts last");
    }

    #[test]
    fn disabled_accounts_are_excluded_from_selection() {
        for cfg in [None, Some(PoolConfig::default())] {
            let pool = AccountPool::new();
            let mut accounts = accounts();
            let session = "disabled";
            let rotation =
                pool.select_order("anthropic", &accounts, Some(session), None, cfg.as_ref());
            let sticky = rotation[0];
            accounts[sticky].disabled = true;
            let order =
                pool.select_order("anthropic", &accounts, Some(session), None, cfg.as_ref());
            assert_eq!(order.len(), 3, "pool config: {cfg:?}");
            assert!(!order.contains(&sticky), "pool config: {cfg:?}");
        }
    }

    #[test]
    fn all_disabled_accounts_yield_empty_order() {
        // A non-empty account list with every account disabled selects nothing
        // (callers turn this into a distinct config error rather than a generic
        // "all accounts failed").
        for cfg in [None, Some(PoolConfig::default())] {
            let pool = AccountPool::new();
            let mut accounts = accounts();
            for account in &mut accounts {
                account.disabled = true;
            }
            let order = pool.select_order(
                "anthropic",
                &accounts,
                Some("all-disabled"),
                None,
                cfg.as_ref(),
            );
            assert!(order.is_empty(), "pool config: {cfg:?}");
        }
    }

    #[test]
    fn snapshot_reports_pool_fields() {
        let pool = AccountPool::new();
        let mut accounts = vec![account("seen"), account("standby")];
        accounts[1].disabled = true;
        accounts[1].priority = 200;
        pool.note_quota(
            "anthropic",
            &accounts[0],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.5".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (unix_now() + 9_000).to_string(),
                ),
            ]),
        );
        let cfg = PoolConfig::default();
        let snaps = pool.snapshot("anthropic", &accounts, None, Some(&cfg));
        let seen = &snaps[0];
        assert_eq!(seen.priority, 100, "the default priority");
        assert!(!seen.disabled);
        assert!(
            seen.headroom_secs.is_some(),
            "finite projection is reported with [server.pool] set"
        );
        let standby = &snaps[1];
        assert!(standby.disabled);
        assert_eq!(standby.priority, 200);
        assert!(!standby.available, "a disabled account is never available");
        // Without [server.pool], the projection is not surfaced.
        let legacy = pool.snapshot("anthropic", &accounts, None, None);
        assert!(legacy[0].headroom_secs.is_none());
    }

    #[test]
    fn export_import_round_trips_quota() {
        let pool = AccountPool::new();
        let acct = account("a");
        pool.note_quota(
            "anthropic",
            &acct,
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.5".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (unix_now() + 9_000).to_string(),
                ),
            ]),
        );
        let exported = pool.export_quotas();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].0, account_key("anthropic", &acct));

        // A fresh pool seeded from the export reports the same utilization and
        // re-exports an identical snapshot.
        let restored = AccountPool::new();
        restored.import_quotas(exported.clone());
        let snaps = restored.snapshot("anthropic", &[acct], None, None);
        assert!(snaps[0].has_state);
        assert_eq!(snaps[0].utilization_5h, Some(0.5));
        assert_eq!(restored.export_quotas(), exported);
    }

    #[test]
    fn export_import_round_trips_status_only_quota() {
        let pool = AccountPool::new();
        pool.import_quotas([(
            account_key("anthropic", &account("a")),
            QuotaState {
                status: Some("rejected".to_string()),
                ..Default::default()
            },
        )]);

        let exported = pool.export_quotas();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].1.status.as_deref(), Some("rejected"));

        let restored = AccountPool::new();
        restored.import_quotas(exported);
        let snapshots = restored.snapshot("anthropic", &[account("a")], None, None);
        assert!(snapshots[0].near_quota);
        assert_eq!(snapshots[0].status.as_deref(), Some("rejected"));
    }

    #[test]
    fn export_import_round_trips_reset_only_quota() {
        let reset = unix_now() + 9_000;
        let pool = AccountPool::new();
        pool.import_quotas([(
            account_key("anthropic", &account("a")),
            QuotaState {
                reset_7d: Some(reset),
                ..Default::default()
            },
        )]);

        let exported = pool.export_quotas();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].1.reset_7d, Some(reset));

        let restored = AccountPool::new();
        restored.import_quotas(exported);
        let snapshots = restored.snapshot("anthropic", &[account("a")], None, None);
        assert_eq!(snapshots[0].reset_7d, Some(reset));
    }

    #[test]
    fn import_stamps_observation_for_legacy_reset_less_quota() {
        // A state file written before observed_at_* existed has a window and
        // an aggregate signal but no observation timestamps at all. Importing
        // it must backdate both to boot time rather than leave them None,
        // which for a reset-less mark would mean "expire immediately" on the
        // very next sweep — the opposite of the intended warm start.
        let before = unix_now();
        let pool = AccountPool::new();
        pool.import_quotas([(
            account_key("anthropic", &account("a")),
            QuotaState {
                utilization_7d: Some(0.9),
                status: Some("rejected".to_string()),
                ..Default::default()
            },
        )]);

        let entries = pool.entries.lock().unwrap();
        let quota = &entries
            .get(&account_key("anthropic", &account("a")))
            .unwrap()
            .quota;
        assert!(quota.observed_at_7d.is_some_and(|at| at >= before));
        assert!(quota.observed_at_status.is_some_and(|at| at >= before));
    }

    #[test]
    fn import_sweeps_expired_legacy_aggregate_before_stamping() {
        let account = account("expired-legacy");
        let pool = AccountPool::new();
        let corrected = pool.import_quotas([(
            account_key("anthropic", &account),
            QuotaState {
                utilization_5h: Some(0.9),
                reset_5h: Some(unix_now().saturating_sub(1)),
                status: Some("rejected".to_string()),
                ..Default::default()
            },
        )]);

        assert!(corrected, "import reports the expired quota mutation");
        let entries = pool.entries.lock().unwrap();
        let health = entries
            .get(&account_key("anthropic", &account))
            .expect("restored account exists");
        assert!(health.observed);
        assert_eq!(health.quota, QuotaState::default());
    }

    #[test]
    fn export_skips_accounts_without_quota_signal() {
        // A cooldown marks the account observed but records no quota, so there
        // is nothing worth persisting.
        let pool = AccountPool::new();
        pool.cooldown("anthropic", &account("a"), Duration::from_secs(60), "test");
        assert!(pool.export_quotas().is_empty());
    }

    #[test]
    fn forgetting_persisted_quota_marks_dirty_and_removes_export() {
        let pool = AccountPool::new();
        let mut stored = account("a");
        stored.store_entry = true;
        stored.store_family = Some(StoreFamily::Claude);
        pool.import_quotas([(
            account_key("anthropic", &stored),
            QuotaState {
                utilization_5h: Some(0.5),
                ..Default::default()
            },
        )]);
        assert!(!pool.take_dirty(), "restored quota starts clean");
        assert_eq!(pool.export_quotas().len(), 1);

        pool.forget_identity(StoreFamily::Claude, "a", Some("a"));

        assert!(pool.take_dirty(), "removing persisted quota marks dirty");
        assert!(pool.export_quotas().is_empty());
    }

    #[test]
    fn forgetting_cooldown_only_state_does_not_mark_dirty() {
        let pool = AccountPool::new();
        let mut stored = account("a");
        stored.store_entry = true;
        stored.store_family = Some(StoreFamily::Claude);
        pool.cooldown("anthropic", &stored, Duration::from_secs(60), "test");

        pool.forget_identity(StoreFamily::Claude, "a", Some("a"));

        assert!(!pool.take_dirty(), "cooldowns are not persisted");
    }

    #[test]
    fn quota_mutation_marks_dirty_and_take_clears_it() {
        let pool = AccountPool::new();
        assert!(!pool.take_dirty(), "a fresh pool is clean");
        pool.note_quota(
            "anthropic",
            &account("a"),
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.5".to_string(),
            )]),
        );
        assert!(pool.take_dirty(), "a quota mutation marks the pool dirty");
        assert!(!pool.take_dirty(), "take_dirty clears the flag");
    }

    /// Stamp a near-quota utilization (0.9, comfortably under the hard 0.98
    /// backstop but past the 0.5 `default_threshold` these tests use) with an
    /// explicit `observed_at_5h`, bypassing the header-parsing path so the
    /// exact observation time is under test control. Used by the
    /// opportunistic re-probe (Change B) tests below.
    fn stamp_near_quota(
        pool: &AccountPool,
        provider: &str,
        account: &AccountConfig,
        observed_at: u64,
    ) {
        let mut entries = pool.entries.lock().expect("account health lock poisoned");
        let health = entries.entry(account_key(provider, account)).or_default();
        health.quota.utilization_5h = Some(0.9);
        health.quota.observed_at_5h = Some(observed_at);
    }

    #[test]
    fn reprobe_interval_boundaries() {
        let cases = [
            ("pool absent", None, None),
            ("zero", Some(Some(0)), None),
            ("unset", Some(None), Some(REPROBE_DEFAULT_SECS)),
            ("one", Some(Some(1)), Some(REPROBE_FLOOR_SECS)),
            ("below floor", Some(Some(59)), Some(REPROBE_FLOOR_SECS)),
            ("at floor", Some(Some(60)), Some(REPROBE_FLOOR_SECS)),
            ("above floor", Some(Some(61)), Some(61)),
        ];

        for (label, configured, expected_seconds) in cases {
            let pool = configured.map(|reprobe_seconds| PoolConfig {
                reprobe_seconds,
                ..Default::default()
            });
            assert_eq!(
                reprobe_interval(pool.as_ref()),
                expected_seconds.map(Duration::from_secs),
                "{label}"
            );
        }
    }

    #[test]
    fn stale_near_codex_account_probes_ahead_once() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = Arc::new(AccountPool::new());
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "reprobe-once";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let stale = initial[0];
        stamp_near_quota(&pool, "codex", &accounts[stale], unix_now() - 61);

        let (order, reservation) =
            pool.select_order_deferred("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order[0], stale,
            "a stale near-quota account is promoted to the front for one probe"
        );
        assert!(reservation.is_some(), "promotion must carry a reservation");

        let (order, second_reservation) =
            pool.select_order_deferred("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_ne!(
            order[0], stale,
            "the same account does not reserve again while the first dispatch is pending"
        );
        assert!(second_reservation.is_none());
        drop(reservation);
    }

    #[test]
    fn reprobe_reservation_commit_cancel_and_drop_are_single_use() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let accounts = || {
            let mut stale = account("reprobe-stale");
            stale.store_family = Some(StoreFamily::Chatgpt);
            let mut healthy = account("reprobe-healthy");
            healthy.store_family = Some(StoreFamily::Chatgpt);
            vec![stale, healthy]
        };

        let commit_provider = "reprobe-lifecycle-commit";
        let commit_pool = Arc::new(AccountPool::new());
        let commit_accounts = accounts();
        let initial = commit_pool.select_order(
            commit_provider,
            &commit_accounts,
            Some("reprobe-lifecycle-commit-session"),
            None,
            Some(&pool_cfg),
        );
        let stale = initial[0];
        let observed_at = unix_now() - 61;
        stamp_near_quota(
            &commit_pool,
            commit_provider,
            &commit_accounts[stale],
            observed_at,
        );
        let (order, reservation) = commit_pool.select_order_deferred(
            commit_provider,
            &commit_accounts,
            Some("reprobe-lifecycle-commit-session"),
            None,
            Some(&pool_cfg),
        );
        assert_eq!(order[0], stale);
        let mut reservation = reservation.expect("stale selection reserves once");
        assert_eq!(
            commit_pool.last_probe_at_for_test(commit_provider, &commit_accounts[stale]),
            None,
            "selection alone must not stamp dispatch time"
        );
        let before = crate::metrics::pool_reprobe_count_for_tests(commit_provider);
        assert!(reservation.commit());
        assert!(!reservation.commit(), "a reservation commits at most once");
        assert!(commit_pool
            .last_probe_at_for_test(commit_provider, &commit_accounts[stale])
            .is_some());
        assert_eq!(
            crate::metrics::pool_reprobe_count_for_tests(commit_provider),
            before + 1,
            "one committed dispatch records one provider counter"
        );
        let committed_quota = commit_pool
            .entries
            .lock()
            .expect("account health lock poisoned")
            .get(&account_key(commit_provider, &commit_accounts[stale]))
            .expect("committed account health remains observable")
            .quota
            .clone();
        assert_eq!(
            committed_quota.observed_at_5h,
            Some(observed_at),
            "committing a reprobe must not rewrite quota observation time"
        );
        drop(reservation);

        let cancel_provider = "reprobe-lifecycle-cancel";
        let cancel_pool = Arc::new(AccountPool::new());
        let cancel_accounts = accounts();
        let initial = cancel_pool.select_order(
            cancel_provider,
            &cancel_accounts,
            Some("reprobe-lifecycle-cancel-session"),
            None,
            Some(&pool_cfg),
        );
        let stale = initial[0];
        stamp_near_quota(
            &cancel_pool,
            cancel_provider,
            &cancel_accounts[stale],
            unix_now() - 61,
        );
        let (_, reservation) = cancel_pool.select_order_deferred(
            cancel_provider,
            &cancel_accounts,
            Some("reprobe-lifecycle-cancel-session"),
            None,
            Some(&pool_cfg),
        );
        let mut reservation = reservation.expect("stale selection reserves once");
        let before = crate::metrics::pool_reprobe_count_for_tests(cancel_provider);
        reservation.cancel();
        assert!(
            !reservation.commit(),
            "a cancelled reservation cannot commit"
        );
        assert_eq!(
            cancel_pool.last_probe_at_for_test(cancel_provider, &cancel_accounts[stale]),
            None
        );
        assert_eq!(
            crate::metrics::pool_reprobe_count_for_tests(cancel_provider),
            before,
            "cancellation does not record a dispatch"
        );
        drop(reservation);
        let (_, retry) = cancel_pool.select_order_deferred(
            cancel_provider,
            &cancel_accounts,
            Some("reprobe-lifecycle-cancel-session"),
            None,
            Some(&pool_cfg),
        );
        assert!(
            retry.is_some(),
            "cancelling a reservation makes the stale account immediately eligible again"
        );
        drop(retry);

        let drop_provider = "reprobe-lifecycle-drop";
        let drop_pool = Arc::new(AccountPool::new());
        let drop_accounts = accounts();
        let initial = drop_pool.select_order(
            drop_provider,
            &drop_accounts,
            Some("reprobe-lifecycle-drop-session"),
            None,
            Some(&pool_cfg),
        );
        let stale = initial[0];
        stamp_near_quota(
            &drop_pool,
            drop_provider,
            &drop_accounts[stale],
            unix_now() - 61,
        );
        let (order, reservation) = drop_pool.select_order_deferred(
            drop_provider,
            &drop_accounts,
            Some("reprobe-lifecycle-drop-session"),
            None,
            Some(&pool_cfg),
        );
        assert_eq!(order[0], stale);
        drop(reservation);
        assert_eq!(
            drop_pool.last_probe_at_for_test(drop_provider, &drop_accounts[stale]),
            None,
            "dropping before dispatch cancels the reservation"
        );
        let (_, retry) = drop_pool.select_order_deferred(
            drop_provider,
            &drop_accounts,
            Some("reprobe-lifecycle-drop-session"),
            None,
            Some(&pool_cfg),
        );
        assert!(
            retry.is_some(),
            "a dropped reservation leaves the account eligible"
        );
        drop(retry);
    }

    #[test]
    fn fresh_near_observation_suppresses_probe() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = AccountPool::new();
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "fresh-observation";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        let other = initial[1];
        stamp_near_quota(&pool, "codex", &accounts[sticky], unix_now());

        let order = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order,
            vec![other, sticky],
            "a freshly observed near-quota account sorts normally, with no promotion"
        );
    }

    #[test]
    fn fresh_per_window_status_rejection_suppresses_probe() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = Arc::new(AccountPool::new());
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "per-window-status-rejection";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        let other = initial[1];

        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .entry(account_key("codex", &accounts[sticky]))
                .or_default();
            health.quota.status_5h = Some("rejected".to_string());
            health.quota.observed_at_status_5h = Some(unix_now());
        }

        let (order, reservation) =
            pool.select_order_deferred("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(order, vec![other, sticky]);
        assert!(
            reservation.is_none(),
            "a fresh 5h status must suppress probing"
        );
    }

    #[test]
    fn recent_aggregate_rejection_suppresses_probe() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = Arc::new(AccountPool::new());
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "aggregate-rejection";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        let other = initial[1];

        // Only the aggregate `status` is set (no per-window utilization or
        // status), so `assess_quota`'s `has_window_status` fallback is what
        // marks this account near -- and `observed_at_status` alone must
        // govern this candidate's freshness.
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .entry(account_key("codex", &accounts[sticky]))
                .or_default();
            health.quota.status = Some("rejected".to_string());
            health.quota.observed_at_status = Some(unix_now());
        }
        let order = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order,
            vec![other, sticky],
            "a freshly rejected aggregate status is not probed yet"
        );

        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .get_mut(&account_key("codex", &accounts[sticky]))
                .unwrap();
            health.quota.observed_at_status = Some(unix_now() - 61);
        }
        let (order, reservation) =
            pool.select_order_deferred("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order[0], sticky,
            "the stamp aging past the interval unblocks the probe"
        );
        assert!(reservation.is_some());
    }

    /// Concurrent deferred selections reserve the same stale account at most
    /// once while the first request is waiting to dispatch.
    #[test]
    fn concurrent_stale_probe_selection_never_double_promotes() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Barrier,
        };

        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = Arc::new(AccountPool::new());
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "concurrent-probe-race";

        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let stale = initial[0];
        // Keep the observation inside the 5-hour lifetime bound while making
        // it older than the configured reprobe interval.
        stamp_near_quota(&pool, "codex", &accounts[stale], unix_now() - 61);

        const ROUNDS: usize = 200;
        const RACERS: usize = 8;
        for round in 0..ROUNDS {
            {
                let mut entries = pool.entries.lock().expect("account health lock poisoned");
                let health = entries
                    .get_mut(&account_key("codex", &accounts[stale]))
                    .expect("stamp_near_quota above already inserted this entry");
                health.last_probe_at = None;
                health.reprobe_reservation = None;
            }
            let promotions = AtomicUsize::new(0);
            let barrier = Arc::new(Barrier::new(RACERS + 1));
            std::thread::scope(|scope| {
                for _ in 0..RACERS {
                    let pool = &pool;
                    let accounts = &accounts;
                    let pool_cfg = &pool_cfg;
                    let promotions = &promotions;
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        let (order, reservation) = pool.select_order_deferred(
                            "codex",
                            accounts,
                            Some(session),
                            None,
                            Some(pool_cfg),
                        );
                        if reservation.is_some() && order[0] == stale {
                            promotions.fetch_add(1, Ordering::SeqCst);
                        }
                        barrier.wait();
                        drop(reservation);
                    });
                }
                barrier.wait();
            });
            assert_eq!(
                promotions.load(Ordering::SeqCst),
                1,
                "round {round}: exactly one concurrent select_order call must promote \
                 the stale account -- select and stamp happen inside the same lock \
                 acquisition, so no other racing call in this round can still observe \
                 it unprobed"
            );
        }
    }

    #[test]
    fn claude_family_accounts_are_never_probed() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = AccountPool::new();
        let mut a = account("claude-a");
        a.store_family = Some(StoreFamily::Claude);
        let mut b = account("claude-b");
        b.store_family = Some(StoreFamily::Claude);
        let accounts = vec![a, b];
        let session = "claude-never-probed";
        let initial =
            pool.select_order("anthropic", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        let other = initial[1];
        stamp_near_quota(&pool, "anthropic", &accounts[sticky], unix_now() - 10_000);

        let order = pool.select_order("anthropic", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order,
            vec![other, sticky],
            "a stale near-quota Claude account is never promoted, no matter how stale"
        );
    }

    #[test]
    fn probe_candidates_come_from_rotation_representatives() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = Arc::new(AccountPool::new());
        let mut alias1 = account_with_uuid("codex-alias-1", "shared-uuid");
        alias1.store_family = Some(StoreFamily::Chatgpt);
        let mut alias2 = account_with_uuid("codex-alias-2", "shared-uuid");
        alias2.store_family = Some(StoreFamily::Chatgpt);
        let mut other = account("codex-other");
        other.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![alias1, alias2, other];
        let session = "shared-identity-probe";

        // Both aliases resolve to the same `AccountKey` (identical uuid and
        // store_family), so this single stamp covers whichever alias
        // `collapse_representatives` picks as the representative too.
        stamp_near_quota(&pool, "codex", &accounts[0], unix_now() - 61);

        let (order, reservation) =
            pool.select_order_deferred("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order.len(),
            2,
            "the two aliases collapse to one rotation slot, plus the other account"
        );
        assert!(
            !order.contains(&1),
            "the non-representative alias never enters the rotation at all"
        );
        assert_eq!(
            order[0], 0,
            "the promoted index is the rotation representative (index 0 wins equal priority/disabled ties)"
        );
        assert!(reservation.is_some());
        let mut seen = HashSet::new();
        for &index in &order {
            assert!(seen.insert(index), "no index appears twice in the order");
        }
    }

    #[test]
    fn cooling_or_disabled_account_never_probes() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };

        let pool = AccountPool::new();
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "cooling-never-probes";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        stamp_near_quota(&pool, "codex", &accounts[sticky], unix_now() - 61);
        pool.cooldown("codex", &accounts[sticky], Duration::from_secs(300), "test");

        let order = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_ne!(
            order[0], sticky,
            "a cooling-down account is never probed even when stale and near"
        );

        // A disabled account never enters `rotation` at all, so it is
        // structurally unreachable as a probe candidate -- checked directly
        // with an isolated pool.
        let pool2 = AccountPool::new();
        let mut disabled = account("codex-disabled");
        disabled.store_family = Some(StoreFamily::Chatgpt);
        disabled.disabled = true;
        let mut enabled = account("codex-enabled");
        enabled.store_family = Some(StoreFamily::Chatgpt);
        let disabled_accounts = vec![disabled, enabled];
        stamp_near_quota(&pool2, "codex", &disabled_accounts[0], unix_now() - 61);

        let order2 = pool2.select_order(
            "codex",
            &disabled_accounts,
            Some(session),
            None,
            Some(&pool_cfg),
        );
        assert!(
            !order2.contains(&0),
            "a disabled account is never a probe candidate"
        );
    }

    #[test]
    fn reprobe_zero_disables_probing() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(0),
            ..Default::default()
        };
        let pool = AccountPool::new();
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "reprobe-zero";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        let other = initial[1];
        // Stale well past any reasonable reprobe interval, but still inside
        // `WINDOW_5H_SECS` so `expire_stale_quota` does not wipe the mark
        // itself before `assess_quota` ever sees it.
        stamp_near_quota(&pool, "codex", &accounts[sticky], unix_now() - 3_600);

        let order = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order,
            vec![other, sticky],
            "reprobe_seconds = 0 disables probing entirely, however stale"
        );
    }

    #[test]
    fn absent_pool_config_disables_probing() {
        let pool = AccountPool::new();
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "no-pool-config";
        let initial = pool.select_order("codex", &accounts, Some(session), None, None);
        let sticky = initial[0];
        let other = initial[1];
        // Without `[server.pool]`, the legacy 0.98 hard threshold alone still
        // marks very high utilization "near" (the pre-#135 contract), but
        // that must never translate into a probe promotion. Stale well past
        // any reasonable reprobe interval, but still inside `WINDOW_5H_SECS`
        // so `expire_stale_quota` does not wipe the mark itself first.
        {
            let mut entries = pool.entries.lock().expect("account health lock poisoned");
            let health = entries
                .entry(account_key("codex", &accounts[sticky]))
                .or_default();
            health.quota.utilization_5h = Some(0.99);
            health.quota.observed_at_5h = Some(unix_now() - 3_600);
        }

        let order = pool.select_order("codex", &accounts, Some(session), None, None);
        assert_eq!(
            order,
            vec![other, sticky],
            "an absent [server.pool] disables probing regardless of staleness (pre-#135 behavior)"
        );
    }

    #[test]
    fn probe_promotes_over_healthy_sticky_fast_path() {
        let pool_cfg = PoolConfig {
            default_threshold: Some(0.5),
            reprobe_seconds: Some(60),
            ..Default::default()
        };
        let pool = Arc::new(AccountPool::new());
        let mut a = account("codex-a");
        a.store_family = Some(StoreFamily::Chatgpt);
        let mut b = account("codex-b");
        b.store_family = Some(StoreFamily::Chatgpt);
        let accounts = vec![a, b];
        let session = "fast-path-promotion";
        let initial = pool.select_order("codex", &accounts, Some(session), None, Some(&pool_cfg));
        let sticky = initial[0];
        let other = initial[1];
        // The non-sticky account is stale and near; sticky itself stays
        // healthy, so without Change B this takes the sticky fast path and
        // returns `rotation` (sticky first) completely untouched.
        stamp_near_quota(&pool, "codex", &accounts[other], unix_now() - 61);

        let (order, reservation) =
            pool.select_order_deferred("codex", &accounts, Some(session), None, Some(&pool_cfg));
        assert_eq!(
            order,
            vec![other, sticky],
            "the stale near candidate is promoted even over a healthy sticky account"
        );
        assert!(reservation.is_some());
    }
    #[test]
    fn paused_account_is_excluded_from_select_order() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b")];
        pool.set_paused("anthropic", &accounts[0], true);
        for _ in 0..10 {
            let order = pool.select_order("anthropic", &accounts, None, None, None);
            assert!(
                !order.contains(&0),
                "paused account must not appear in selection"
            );
            assert_eq!(order, vec![1]);
        }
    }

    #[test]
    fn paused_account_shows_in_snapshot_as_paused_and_unavailable() {
        // A pause issued before the account was ever selected must still be
        // visible on the dashboard, not just enforced in `select_order`.
        let pool = AccountPool::new();
        let accounts = vec![account("a")];
        pool.set_paused("anthropic", &accounts[0], true);
        let snaps = pool.snapshot("anthropic", &accounts, None, None);
        assert!(snaps[0].paused);
        assert!(!snaps[0].available, "a paused account is not available");
    }

    #[test]
    fn unpause_restores_selection() {
        let pool = AccountPool::new();
        let accounts = vec![account("a")];
        pool.set_paused("anthropic", &accounts[0], true);
        assert!(pool.is_paused("anthropic", &accounts[0]));
        assert!(pool
            .select_order("anthropic", &accounts, None, None, None)
            .is_empty());

        pool.set_paused("anthropic", &accounts[0], false);
        assert!(!pool.is_paused("anthropic", &accounts[0]));
        assert_eq!(
            pool.select_order("anthropic", &accounts, None, None, None),
            vec![0]
        );
    }

    #[test]
    fn paused_sticky_still_ranks_the_remaining_accounts() {
        // A session-sticky account that is otherwise healthy (no cooldown, not
        // near quota) used to take the fast path regardless of `paused`: the
        // paused account itself never appeared (it is filtered out of
        // `rotation` earlier), but the *other* accounts came back in raw
        // rotation order instead of properly ranked.
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c"), account("d")];
        let cfg = PoolConfig::default();
        // Sessionless: the failover sort is observed on a request whose
        // round-robin start slot (0 on a fresh pool) is the near account. A
        // session's head is its rendezvous placement instead (ADR-0008), so
        // a session request no longer shows this sort at the front.
        let rotation: Vec<usize> = (0..accounts.len()).collect();
        let sticky = rotation[0];
        let others: Vec<usize> = rotation[1..].to_vec();
        // The first fallback is near quota: ranked, it sorts after the other
        // two; in raw rotation order it would come first.
        pool.note_quota(
            "anthropic",
            &accounts[others[0]],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );

        // Sanity: while the sticky account is healthy and un-paused, it still
        // takes the fast path, so `others` stay in raw rotation order.
        restart_round_robin(&pool);
        let baseline = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(
            baseline, rotation,
            "a healthy sticky account takes the fast path"
        );

        pool.set_paused("anthropic", &accounts[sticky], true);
        restart_round_robin(&pool);
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert!(!order.contains(&sticky), "the paused account never appears");
        assert_eq!(
            order,
            vec![others[1], others[2], others[0]],
            "pausing the sticky account must not skip ranking the remaining ones"
        );

        // The same holds session-less, where the ranking is by headroom. The
        // first such request's round-robin slot is account 0.
        let pool = AccountPool::new();
        for (index, reset_in) in [(1usize, 16_200u64), (2, 9_000), (3, 3_600)] {
            note_5h(&pool, &accounts[index], "0.3", reset_in);
        }
        pool.set_paused("anthropic", &accounts[0], true);
        assert_eq!(
            pool.select_order("anthropic", &accounts, None, None, Some(&cfg)),
            vec![3, 2, 1],
            "pausing the round-robin account must not skip ranking by headroom"
        );
    }

    #[test]
    fn effective_sort_by_reset_is_false_without_pool_config_even_if_overridden() {
        // `[server.pool]` absent means the legacy branch of `select_order_inner`
        // runs, which never consults `sort_by_reset` at all. Reporting the
        // runtime override as active in that state (e.g. on `GET
        // /admin/api/pool`) would claim an effect selection does not have.
        let pool = AccountPool::new();
        pool.set_sort_by_reset_override(Some(true));
        assert!(!pool.effective_sort_by_reset(None));
        assert!(pool.effective_sort_by_reset(Some(&PoolConfig {
            sort_by_reset: true,
            ..Default::default()
        })));
    }

    #[test]
    fn sort_by_reset_ranks_soonest_reset_first() {
        // Mirrors `available_accounts_order_by_burn_rate_headroom`, but with
        // `sort_by_reset` on: ordering follows the nearest reset instead of
        // burn-rate headroom, even though headroom here would rank the
        // opposite way (the soonest-reset account also has the least margin).
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig {
            sort_by_reset: true,
            ..Default::default()
        };
        let now = unix_now();
        // Sessionless: the failover sort is observed on a request whose
        // round-robin start slot (0 on a fresh pool) is the near account. A
        // session's head is its rendezvous placement instead (ADR-0008), so
        // a session request no longer shows this sort at the front.
        let sticky = 0;
        // Push the sticky account near quota so the available_under sort runs.
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );
        let others: Vec<usize> = (0..accounts.len()).filter(|&i| i != sticky).collect();
        let (soonest, latest) = (others[0], others[1]);
        pool.note_quota(
            "anthropic",
            &accounts[soonest],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.3".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 3_600).to_string(),
                ),
            ]),
        );
        pool.note_quota(
            "anthropic",
            &accounts[latest],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.3".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 16_200).to_string(),
                ),
            ]),
        );
        restart_round_robin(&pool);
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(order[0], soonest, "soonest-resetting account sorts first");
        assert_eq!(order[1], latest, "later-resetting account sorts after");
        assert_eq!(order.last(), Some(&sticky), "near sticky sorts last");
    }

    #[test]
    fn sort_by_reset_ignores_a_stale_fable_reset_on_a_non_fable_request() {
        // An account that previously served Fable traffic can carry a stale,
        // near `reset_7d_oi` alongside an unrelated (and later) shared weekly
        // `reset_7d`. For an ordinary (non-Fable) request, `min_reset` must
        // track the same governing window `assess_quota` does — shared
        // weekly, not the Fable-only one — or the leftover Fable reset wins
        // the sort on a window this request does not consume from.
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig {
            sort_by_reset: true,
            ..Default::default()
        };
        let session = "sort-by-reset-fable-leak";
        let now = unix_now();
        let rotation = pool.select_order("anthropic", &accounts, Some(session), None, Some(&cfg));
        let sticky = rotation[0];
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );
        let others: Vec<usize> = (0..accounts.len()).filter(|&i| i != sticky).collect();
        let (nearer_weekly, leaky_fable) = (others[0], others[1]);
        pool.note_quota(
            "anthropic",
            &accounts[nearer_weekly],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.3".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    (now + 3_600).to_string(),
                ),
            ]),
        );
        // A far shared-weekly reset, but a stale, very-soon Fable-only reset
        // left over from earlier Fable traffic on this account.
        pool.note_quota(
            "anthropic",
            &accounts[leaky_fable],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.3".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    (now + 16_200).to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d_oi-reset",
                    (now + 100).to_string(),
                ),
            ]),
        );
        // `None` model: not Fable, so only the shared `7d` reset governs.
        let order = pool.select_order("anthropic", &accounts, Some(session), None, Some(&cfg));
        assert_eq!(
            order[0], nearer_weekly,
            "the account with the nearer shared-weekly reset sorts first, \
             regardless of the other account's stale, irrelevant Fable reset"
        );
        assert_eq!(order[1], leaky_fable);
        assert_eq!(order.last(), Some(&sticky));
    }

    #[test]
    fn sort_by_reset_pushes_unknown_reset_last() {
        let pool = AccountPool::new();
        let accounts = vec![account("a"), account("b"), account("c")];
        let cfg = PoolConfig {
            sort_by_reset: true,
            ..Default::default()
        };
        let now = unix_now();
        // Sessionless: the failover sort is observed on a request whose
        // round-robin start slot (0 on a fresh pool) is the near account. A
        // session's head is its rendezvous placement instead (ADR-0008), so
        // a session request no longer shows this sort at the front.
        let sticky = 0;
        pool.note_quota(
            "anthropic",
            &accounts[sticky],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.99".to_string(),
            )]),
        );
        let others: Vec<usize> = (0..accounts.len()).filter(|&i| i != sticky).collect();
        let (known, unknown) = (others[0], others[1]);
        // `known` gets a reset timestamp; `unknown` stays under quota with no
        // reset signal at all.
        pool.note_quota(
            "anthropic",
            &accounts[known],
            &quota_headers(&[
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.3".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (now + 3_600).to_string(),
                ),
            ]),
        );
        pool.note_quota(
            "anthropic",
            &accounts[unknown],
            &quota_headers(&[(
                "anthropic-ratelimit-unified-5h-utilization",
                "0.3".to_string(),
            )]),
        );
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(
            order[0], known,
            "the account with a known reset sorts first"
        );
        assert_eq!(
            order[1], unknown,
            "the account with no reset signal sorts after a known one"
        );
        assert_eq!(order.last(), Some(&sticky), "near sticky sorts last");
    }

    #[test]
    fn sort_by_reset_runtime_override_wins_over_config_and_is_reversible() {
        let pool = AccountPool::new();
        let accounts = accounts();
        let cfg = PoolConfig::default(); // sort_by_reset: false in the file.
                                         // Accounts 0 and 1, the round-robin slots of the first two
                                         // session-less requests, are near quota, so both requests rank the
                                         // other two.
        for index in [0, 1] {
            pool.note_quota(
                "anthropic",
                &accounts[index],
                &quota_headers(&[(
                    "anthropic-ratelimit-unified-5h-utilization",
                    "0.99".to_string(),
                )]),
            );
        }
        let (latest, soonest) = (2, 3);
        // Utilizations are deliberately unequal, and chosen so headroom order
        // disagrees with reset order: `soonest`'s near reset and high
        // utilization make its projected margin negative, while `latest`'s far
        // reset and low utilization give it a large positive margin. A
        // same-utilization fixture (as in the sibling reset-order tests) would
        // have the two orders agree here and prove nothing about the override.
        note_5h(&pool, &accounts[soonest], "0.9", 3_600);
        note_5h(&pool, &accounts[latest], "0.05", 16_200);
        // A session displaced from account 0 that ranks `latest` before
        // `soonest`: its placement (ADR-0008 `spread`) is `latest`, and only
        // the reset order can put `soonest` ahead of the rest of its order.
        let session = (0..1000)
            .map(|candidate| format!("session-{candidate}"))
            .find(|session| {
                let ranking = session_ranking(session, &accounts);
                let rank = |index| ranking.iter().position(|&ranked| ranked == index);
                ranking[0] == 0 && rank(latest) < rank(soonest)
            })
            .expect("some session ranks account 0 first and latest before soonest");

        // Config says headroom order; that is what an un-overridden pool uses.
        assert!(!pool.effective_sort_by_reset(Some(&cfg)));
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(
            order[0], latest,
            "headroom order: larger margin sorts first"
        );

        // The runtime override flips it without touching the config file.
        // Bindings own a session's placement, so the override leaves the
        // session's head alone and orders only its in-request failover behind
        // it, as it orders sessionless traffic.
        pool.set_sort_by_reset_override(Some(true));
        assert!(pool.effective_sort_by_reset(Some(&cfg)));
        let order = pool.select_order("anthropic", &accounts, None, None, Some(&cfg));
        assert_eq!(order[0], soonest, "override: soonest reset sorts first");
        let order = pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg));
        assert_eq!(
            order[0], latest,
            "override: a session's placement is the binding strategy's, not \
             sort_by_reset's (ADR-0008 §3, FR-16)"
        );
        assert_eq!(
            order[1], soonest,
            "override: soonest reset leads the session's failover tail"
        );

        // Clearing the override reverts to the config's own value, under which
        // the session keeps its own ranking.
        pool.set_sort_by_reset_override(None);
        assert!(!pool.effective_sort_by_reset(Some(&cfg)));
        let order = pool.select_order("anthropic", &accounts, Some(&session), None, Some(&cfg));
        assert_eq!(order[0], latest, "the session's own ranking is back");
    }

    #[test]
    fn pause_is_scoped_to_the_provider_for_a_shared_identity() {
        let pool = AccountPool::new();
        let mut shared = account("shared");
        shared.uuid = Some("same-physical-account".to_string());
        let accounts = vec![shared];

        pool.set_paused("anthropic-primary", &accounts[0], true);

        assert!(pool
            .select_order("anthropic-primary", &accounts, None, None, None)
            .is_empty());
        assert_eq!(
            pool.select_order("anthropic-backup", &accounts, None, None, None),
            vec![0],
            "pausing one provider lane must not pause another lane using the same identity"
        );
        assert!(pool.snapshot("anthropic-primary", &accounts, None, None)[0].paused);
        assert!(!pool.snapshot("anthropic-backup", &accounts, None, None)[0].paused);
    }

    #[test]
    fn account_ref_disambiguates_same_name_and_provider() {
        let mut left = account("same");
        left.uuid = Some("left-id".to_string());
        let mut right = account("same");
        right.uuid = Some("right-id".to_string());

        assert_ne!(
            account_ref("anthropic", &left),
            account_ref("anthropic", &right)
        );
        assert_ne!(
            account_ref("anthropic", &left),
            account_ref("anthropic-alt", &left)
        );
    }
}
