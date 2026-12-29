# Ordered upstreams and cross-provider failover

Engineering spec for issue #218, implementing [ADR-0002](../.please/docs/decisions/0002-ordered-upstreams-failover.md).
Status: **implemented.** This document is the implementation contract; deviations
found during implementation are recorded in §6.

The reference Claude apps gateway's behavior cited throughout was extracted
from the shipped `claude` binary (2.1.215): the config schema (zod), the
per-upstream model mapping, and the failover loop. Where this spec says
"reference contract", shunt must match it observably.

## 1. Configuration schema

### 1.1 `[[upstreams]]` — ordered failover units

A new top-level array. Declaration order is the global failover precedence.
One entry is one failover unit: a named route with its own credential scope.

| Field | Required | Meaning |
|---|---|---|
| `name` | yes | Unique, non-empty, non-whitespace. The identity used by `upstream_model` maps, `[[routes]] provider`, `server.default_provider`, metrics, and the admin surface. |
| `provider` | no | Built-in preset id (§1.2). Supplies defaults for `kind`, `base_url`, and `auth`; no preset overrides `count_tokens` (§1.2). |
| `kind` | if no preset | Adapter protocol (`anthropic`, `responses`, `cursor`, `gemini`, `antigravity`, `antigravity_cli`). No preset supplies `gemini`, `antigravity`, or `antigravity_cli` (§1.2), so an upstream on any of them must set `kind` explicitly. |
| `base_url` | if no preset | Upstream base URL. For `kind = "cursor"`, this is the login/token-refresh surface only; inference uses the fixed agent host `https://agentn.global.api5.cursor.sh`, overridable only with `SHUNT_CURSOR_AGENT_BASE_URL`. |
| `auth` | no | String or map (§1.3). Default: preset's default auth, else `passthrough`. |
| other provider fields | no | `effort`, `service_tier`, `count_tokens`, `websocket`, `tool_search`, `retry` — unchanged semantics, now per upstream, except that normalized `retry` settings do not apply to the Cursor streaming turn. |
| `workspace_roots`, `sandbox`, `profile_dir` | no | `kind = "antigravity_cli"` only; unchanged semantics and defaults (`[]`, `true` and unset), now per upstream. `profile_dir` gives the entry its own `HOME`, so each ordered upstream can sign in to its own Google account. `sandbox = false` is refused at startup when `server.bind` is non-loopback, and the adapter re-checks it per request against the listener bound at boot, so a reload cannot disable the sandbox under a public listener. |

Explicit fields always override preset-supplied values.

### 1.2 Provider presets

A static data table in code (table-driven per AGENTS.md; no per-provider
branching). Unknown preset name → config error listing available presets.

| preset | kind | base_url | default auth |
|---|---|---|---|
| `anthropic` | anthropic | `https://api.anthropic.com` | `passthrough` |
| `codex` | responses | ChatGPT/Codex backend (current documented URL) | `chatgpt_oauth` |
| `openai` | responses | `https://api.openai.com/v1` | `api_key`, env `OPENAI_API_KEY` |
| `xai` | responses | `https://api.x.ai/v1` | `api_key`, env `XAI_API_KEY` |
| `grok` | responses | `https://cli-chat-proxy.grok.com/v1` | `xai_oauth` |
| `kimi` | anthropic | `https://api.moonshot.ai/anthropic` | `api_key`, env `MOONSHOT_API_KEY` |
| `cursor` | cursor | Cursor backend (current documented URL) | `cursor_oauth` |
| `kimi-code` | anthropic | `https://api.kimi.com/coding` | `kimi_oauth` |
| `zhipu` | anthropic | `https://open.bigmodel.cn/api/anthropic` | `api_key`, env `ZHIPUAI_API_KEY` |
| `minimax-cn` | anthropic | `https://api.minimax.cn/anthropic` | `api_key`, env `MINIMAX_API_KEY` |
| `opencode` | anthropic | `https://opencode.ai/zen` | `api_key`, env `OPENCODE_API_KEY`, header `x-api-key` |
| `cheaperinference` | anthropic | `https://api.cheaperinference.com` | `api_key`, env `CHEAPER_INFERENCE_API_KEY` |
| `trustedrouter` | responses | `https://api.trustedrouter.com/v1` | `api_key`, env `TRUSTEDROUTER_API_KEY` |

`kimi` and `kimi-code` are distinct presets for distinct services: `kimi` is the metered Moonshot
API (`auth = "api_key"`, env `MOONSHOT_API_KEY`), while `kimi-code` is the subscription-billed Kimi
Code service on a different host, authenticated via the device-code flow
(`shunt login kimi --name <account-name>`) and pool-capable like `claude_oauth`/`chatgpt_oauth`.

Exact URLs must be taken from the existing adapters/docs at implementation
time, not from this table if they drift.

No preset overrides `count_tokens`: every upstream keeps the field's normal
serde default (`tiktoken`), which is only meaningful for `responses` and
`cursor` kinds — `anthropic`-kind upstreams (including `kimi`, `kimi-code`, `zhipu`, and
`minimax-cn`) always forward `count_tokens` requests upstream regardless of the setting.
Operators override per upstream with the explicit `count_tokens` field as today.

### 1.3 `auth` — string or map

Serde untagged: a bare string `"claude_oauth"` is shorthand for
`{ mode = "claude_oauth" }`. The map is internally tagged by `mode` (the
existing `AuthMode` strings) and absorbs the legacy sibling fields:

| mode | map fields |
|---|---|
| `passthrough` | — |
| `api_key` | `env` (required unless preset supplies it), `header` (default: the preset's header when the preset supplies one, else `bearer`) |
| `claude_oauth` / `chatgpt_oauth` / `kimi_oauth` / `xai_oauth` | optional scope: `account = "name"` (single) **or** `accounts = [...]` (subset; entries are full `AccountConfig` tables or bare name strings referencing the store). No scope → whole store scan (`~/.shunt/accounts/kimi/` for `kimi_oauth`, `~/.shunt/accounts/xai/` for `xai_oauth`); for `chatgpt_oauth` an empty store additionally falls through to the single-account `~/.codex/auth.json` path, and for `xai_oauth` to `~/.shunt/xai-auth.json` (both preserve the earlier single-account behavior). `kimi_oauth` has no such single-account fallback — the shunt-managed store is its only source. Setting both `account` and `accounts` is an error. |
| `cursor_oauth` / `antigravity_oauth` | as today (no scoping fields yet) |

Unknown map keys for a mode are errors (strict), mirroring the reference's
strict per-provider auth objects.

### 1.4 Legacy `[providers.<name>]` compatibility

- Parses exactly as today (string `auth` + `api_key_env`/`api_key_header`/
  `accounts` siblings). Sibling fields remain valid **only** in the legacy
  table; inside `[[upstreams]]` the auth map is the only spelling.
- After load, each legacy provider becomes one implicit upstream named after
  its table key, in name-sorted order (today's `BTreeMap` iteration), flagged
  *unordered*.
- Declaring both `[[upstreams]]` and any `[providers.*]` in the config file →
  hard error: use exactly one file-layer declaration form. Environment variables
  may override fields by normalized upstream/provider name under either form via
  `SHUNT_PROVIDERS__<name>__<field>`; declare the ordered `[[upstreams]]` array in
  the config file rather than trying to synthesize the whole array in one env var.
- A multi-entry `upstream_model` map with legacy (unordered) providers → hard
  error whose message shows the exact rewrite (`[providers.codex]` →
  `[[upstreams]]` + `name = "codex"`). No silent alphabetical failover.

### 1.5 Validation summary (new rules)

1. `upstreams[].name`: required, non-empty, non-whitespace, unique.
2. Unknown `provider` preset → error listing presets.
3. Without a preset, `kind` and `base_url` are required (as today).
4. `auth` map: mode-specific strict fields; `account` xor `accounts`.
5. Both `[[upstreams]]` and `[providers.*]` present in the config file → error.
6. `upstream_model` maps: existing per-entry rules (non-empty key/value, known
   upstream name, no `[1m]` suffix, no `[[routes]]` conflict) unchanged;
   multi-entry maps additionally require ordered `[[upstreams]]`.
7. Same-kind upstreams under distinct names are legal; nothing may assume at
   most one upstream per kind or per auth mode.

## 2. Chain resolution (routing)

- For a model whose `upstream_model` map has N entries: the chain is the
  `[[upstreams]]` declaration order filtered to names that are keys of the
  map. Map order is irrelevant. An upstream not named in the map does not
  participate (no builtin-catalog fallback — stricter than the reference,
  deliberate).
- Single-entry maps and map-less models resolve exactly as today (one-element
  chain; `[[routes]]`, prefixes, default provider unchanged).
- `Route` gains nothing; `resolve_request` returns an ordered non-empty list
  of `Route`s (`resolve_request_chain`); existing single-route callers use the
  first element.
- The `[1m]` context-window-hint stripping and effort defaulting apply per
  chain element as today.

## 3. Failover loop (proxy) — reference contract

Wraps adapter dispatch in `forward()`. Per attempt, in chain order:

1. Dispatch to the element's adapter. The response status is known before the
   body streams (lazy body), so inspecting it buffers nothing.
2. **Advance to the next element** when: the adapter returns a relayed
   response with status `429`, `401`, `403`, `404`, or any `5xx`; or the
   adapter fails before returning response headers (connect/TLS/header-phase
   network failure, translated 502). This is the failover boundary: streaming
   adapters return at header time with a lazy body, so a transport failure
   after 2xx headers but before or during the body surfaces to the client as
   today and does not re-enter the chain. Adapters must preserve the raw
   upstream status or failure class through `AdapterError`, so this
   classification happens before client-facing status mapping. Today's
   Responses and Cursor error mappings both flatten `404` to `502` via
   `client_facing_status`; both must be extended to carry the raw class. Remember the best failure so far with preference
   `429 → 401/403 → 404 → other 5xx`; drop superseded remembered responses
   unread.

   An Anthropic-protocol upstream (every upstream the Anthropic adapter
   serves, except a `kimi_oauth` pool, which relays these refusals unchanged)
   also advances on an **account-level refusal**: the upstream refused
   the account, not the request, so the next element may serve the same
   request. The adapter reads the body of a `400`, `402` or `403` and judges
   `error.message` (its start, never a substring, for `400`/`402`):
   - `400` whose message starts with `You have reached your specified API usage
     limits` or `You have reached your specified workspace API usage limits`;
   - `400` or `402` whose message starts with `Your credit balance is too low
     to access the Anthropic API`;
   - any `402` whose `error.type` is `billing_error`;
   - a `403` whose message contains `OAuth authentication is currently not
     allowed for this organization` (an organisation admin turned off Claude
     subscription access; Claude Code shows it as `oauth_org_not_allowed`).
     Every other `403` is about the request (a policy refusal) and is not
     re-sent to the rest of a pool.

   The body read is bounded (5 s and 256 KiB; the committed streaming chain in
   §6 peeks for 250 ms instead). A body that stalls, exceeds the cap, or is not
   the Anthropic error envelope is not a refusal. The refusal keeps the
   upstream's status and body, ranks below every status in the preference
   above, and so is the remembered failure only when nothing better was
   remembered. Every other `400` and `402` is not a refusal and stays terminal
   (step 3).
3. **Return immediately** on any other status (2xx, 400, …), including a `400`
   or `402` that is not an account-level refusal.
4. Once a 2xx response's headers have been returned to the client there is no
   failover; any subsequent body/transport failure surfaces to the client as
   today.
5. Chain exhausted: return the remembered best failure; if none was
   remembered, synthesize `502 api_error` with message
   `all upstreams failed (N attempted)` in the Anthropic error shape.

Response headers on every proxied response (success or final failure):
`x-gateway-upstream` (upstream name), `x-gateway-model` (client-requested id),
`x-gateway-upstream-model` (mapped upstream id). A response whose model id
configures a stage router (`docs/stage-router.md`) additionally carries
`x-gateway-routed-model` (the target the chosen tier routes to) and
`x-gateway-route-source` (why that tier was chosen). A turn a
`[models.subagents]` overlay diverted carries the same pair; an id whose turn
neither a router nor an overlay decided carries neither, and `count_tokens`
carries neither either.

Cross-cutting:

- **Inbound auth gating**: inbound auth remains optional exactly as today. When
  inbound auth is configured, the gating check considers the whole chain: the
  request is gated if *any* chain element injects credentials
  (`auth != passthrough`), not just the first. Credential stripping moves with
  it: today `check_inbound_auth` removes the client's `authorization` /
  `x-api-key` headers up front, which in a mixed chain would destroy the
  credentials a `passthrough` element must forward. In a chain the gate only
  authenticates; stripping (and the `x-shunt-inbound-client` stamp) is
  deferred to per-upstream dispatch and applied only when dispatching to an
  element that injects credentials, so a `passthrough` element still receives
  the client's original headers. (The anti-spoof removal of inbound-only
  headers from unauthenticated requests stays at the gate.) On failover a
  `passthrough` attempt keeps the client's `authorization` / `x-api-key` only
  when the *primary* route is itself `passthrough` **and** the attempt's
  destination origin matches that primary's: the caller's credential is then its
  own upstream credential, origin-specific to the primary, so a `passthrough`
  attempt on a *different* origin strips it and fails closed rather than replaying
  a host-specific token to another origin. A same-origin fallback (e.g. two
  passthrough entries on one host) still carries the credential and keeps working.
  When the primary instead injects its own credential, the client headers are a
  gateway/client secret rather than an upstream credential, so every `passthrough`
  fallback strips them regardless of origin.
  Layered on top of that origin rule, each slot a same-origin attempt retains is
  also checked *by the value it holds*: `authorization` and `x-api-key` are each
  cleared when that slot's own value is one of shunt's own inbound credentials —
  a `[server.gateway]` JWT or a configured `[server.auth]` static token — never
  both slots because one of them does. The gateway-JWT half of that check is
  deliberately by *shape*, not by whether the token currently authenticates
  (`jwt::has_shunt_shape`): a do-not-forward decision asks "did shunt issue
  this?", not "is this valid right now?", so an expired token, one minted by a
  sibling instance under a different `public_url`, or one that no longer
  verifies after a `jwt_secret` rotation is still recognized and stripped —
  forwarding it would leak the caller's identity and hand the upstream a
  signature oracle over `jwt_secret`. An `apiKeyHelper` fills both slots with the
  same value, so either credential can land in either or both beside a genuine
  upstream credential that must keep flowing. The origin filter runs first: an
  off-origin attempt strips both slots outright, and the by-value check applies
  only to whatever the origin filter retained (`auth::inbound::consumed_by`,
  shared with model discovery; see `docs/m4-inbound-auth.md` §2).
- **count_tokens**: answered from the first chain element, as a chain has one
  advertised id; no failover for count_tokens.
- **Metrics**: per-attempt `record_proxied_request` (the `shunt.requests` counter and `shunt.latency` distribution, labeled by upstream name, model, and status) plus a `shunt.failover` counter (attempted/advanced/exhausted) so dashboards can see chain pressure.
- **`[server.codex_endpoint]`**: out of scope; stays pinned to its configured
  upstream.

## 4. Pool and account state

The pool survives as the **intra-upstream** mechanism; the chain is the
**inter-upstream** mechanism.

- An upstream's auth scope defines its pool membership: whole store, subset,
  or single account. Selection (`select_order`, quota-aware rotation,
  burn-rate avoidance, storm control) runs unchanged within that membership.
- Pool exhaustion already surfaces as a relayed advance-class status
  (`401`/`429`/`5xx`) or a translated `502` — all are advance classes in §3,
  so exhaustion flows into the chain without a special case.
- **Codex pool model refusal**: a `chatgpt_oauth` pool account answered with
  HTTP `400` whose `detail`, `error.message`, or top-level `message` contains
  `model is not supported` (case-insensitive — e.g. `The 'gpt-6-luna' model is
  not supported when using Codex with a ChatGPT account.`) rotates to the next
  account instead of relaying. The backend gates a model per ChatGPT account
  during a rollout, and the gate flaps over hours, so another account may be
  entitled. Only the *(account, model)* pair is cooled, for a fixed 1 hour
  (memory-only, not persisted in `state_path`); the account keeps serving other
  models, its account-wide cooldown and storm-control ramp are untouched, and
  the admin dashboard's cooldown fields do not show it. Selection skips the
  pair like any cooled account, including the all-cooled soonest-expiry
  fallback. When every account refuses, the pool exhausts on the upstream's own
  `400` with its refusal message intact; `400` is not an advance class in §3,
  so it is returned to the client. Every other `400` still relays from the
  first account without rotating. The rule applies to the HTTP responses of the
  translating pool (`/v1/messages`) and the `[server.codex_endpoint]`
  passthrough, first attempt and post-refresh retry alike.
- **Anthropic account-level refusal** (the four refusals in §3 step 2): the
  chain advances past the refusing upstream, and later requests skip it for a
  window, in memory only (a restart clears it; nothing is written to
  `state_path`).
  - *Skip window.* A non-pooled upstream that refused is dropped from new
    chains until the time stated in `You will regain access on YYYY-MM-DD at
    HH:MM UTC` when the message carries one that is still ahead, otherwise for
    1 hour. Only the spend-limit message states a time; the credit-balance,
    `billing_error`, and organisation-OAuth refusals always use 1 hour. A later, shorter refusal does
    not shorten a window already running.
  - *Passthrough is never skipped.* A passthrough upstream lends the caller's
    own credential, so a refusal advances that request but starts no window.
  - *Everything skipped.* When every element of a chain is inside a window, the
    chain is tried as configured. The gateway does not refuse a request without
    contacting anyone.
  - *Claude OAuth pool.* A pool account that refuses is cooled for the same
    window and the request rotates to the next account, on the first attempt and
    on the retry after a token refresh. A refusal also clears a stale needs-re-login
    mark for that account. When the pool's last answer is a refusal, the pool
    relays it and the chain advances past the pool upstream. The upstream is then
    skipped only if no account can be picked right now, until the soonest
    account can serve again: its account-wide cooldown ends or, for a capped
    account, its cap clears (never earlier than its cooldown). Paused and
    disabled accounts, capped accounts whose cap has no known end, and model-
    and Fable-scoped cooldowns, are ignored; with no account to time, the skip
    is 1 hour. A later, shorter refusal does not shorten an account's cooldown.
  - *Exhaustion.* A chain that ends with a refusal as its remembered failure
    returns the upstream's own status and body unless a failure of higher
    priority (`429`, then `401`/`403`, `404`, `5xx`) was remembered. A refusal
    ranks below a `5xx`, and between two refusals the first one stays.
  - *Observability.* Off the pool, each refusal logs one `warn` with
    `provider`, `model`, `status`, `refusal` (`spend_limit`, `credit_balance`,
    `billing`, or `org_oauth_disabled`), and `skip_until_epoch_secs` (absent for passthrough). On the
    Claude OAuth pool, each account refusal logs one `warn` with `provider`,
    `account`, `status`, `refusal`, and `cooldown_until_epoch_secs`. When the pool
    is skipped, a separate `warn` logs `provider`, `model`, and
    `skip_until_epoch_secs`. The pool rotation metric records the reason
    `account_refusal`. Any other client error (`4xx`) a Claude OAuth pool
    account answers and the pool relays logs one `warn` with `provider`,
    `model`, `account` (the configured `name`, as the other pool logs carry it;
    an operator who named the account by its email address sees that address),
    and `status`.
- **Physical-account state sharing**: per-account state (quota windows,
  health, cooldowns, in-flight admission counts, refresh locks) is re-keyed
  from provider name to *(store family, stable account identity)*. Identity
  follows the existing `account_identity()` rule — account UUID when present,
  name as fallback — with the UUID read from the account's *resolved*
  credentials (the store entry or inline credential material, e.g. the Claude
  account UUID or `chatgpt_account_id`), not from the static TOML view alone,
  so an explicit `account = "acct-1"` reference and a whole-store scan that
  resolve to the same store entry produce the same key and coalesce.
  Cross-upstream sharing requires this verified identity: two upstreams share
  an account's state only when their accounts carry the same verified
  UUID/account id or resolve to the same store entry (bare-name store
  references). A UUID-less inline `AccountConfig` table is upstream-scoped: its
  fallback key is namespaced by the upstream name, so same-named inline
  accounts with different credentials under different upstreams never merge.
  (Today's name fallback is safe only because the key includes the provider
  name; an un-namespaced global name key would merge distinct accounts.)
  Selection scope remains per upstream.
- `[server.pool]` stays global. The `state_path` persistence file's key schema
  changes; bump its schema/version marker and ignore incompatible files (one
  cold start; it is a warm-start cache). Same for the gateway-sessions file if
  its keys embed provider names (verify at implementation).
- `usage_refresh_seconds` polling iterates physical accounts deduplicated
  across upstreams.
- Admin dashboard: snapshot per upstream (its selection scope); an account
  referenced by several upstreams appears under each, backed by the same
  shared state.

## 5. Migration

Documented user-facing in the site guide; summarized here.

- **No action** for existing configs: the legacy table keeps parsing unchanged,
  implicit upstreams inherit provider names, and existing `upstream_model` maps
  (keyed by those names) retain their routing and selection semantics. Three
  behavior changes apply under both config forms. Legacy providers that
  reference the same physical account now share per-account runtime state,
  which was previously provider-scoped; this is a deliberate behavior change
  shipped with this feature and called out in migration. In addition, every
  proxied response now carries the additive `x-gateway-upstream`,
  `x-gateway-model`, and `x-gateway-upstream-model` metadata headers. Finally,
  on the Anthropic Messages route (`/v1/messages`), a Claude or Codex OAuth pool
  of any size whose attempts all fail before response headers now returns the
  synthesized `all upstreams failed (N attempted)` message described in §6.
  The separate `[server.codex_endpoint]` inbound path is unaffected and keeps
  `all Codex OAuth accounts failed before receiving an upstream response`.
- **To adopt failover**: rewrite each `[providers.<name>]` table as an
  `[[upstreams]]` entry (`name = "<name>"`, same fields; fold
  `api_key_env`/`api_key_header`/`accounts` into the `auth` map), order
  entries by preference, then add entries to the model's `upstream_model`
  map. Presets typically shrink entries to `name` + `provider` (+ auth scope).
  Caution: preset auth defaults apply only when the entry omits `auth` — e.g.
  the `kimi` preset reads `MOONSHOT_API_KEY` (Moonshot's official convention),
  while older shunt examples used `KIMI_API_KEY`; either export the new name
  or keep the old one explicitly via
  `auth = { mode = "api_key", env = "KIMI_API_KEY" }`.
- Pool persistence file: discarded once on upgrade (cold start), by version
  bump.

## 6. Implementation deviations

- **Pre-header failures are not remembered.** An adapter failure translated to a
  `502` before upstream response headers arrive
  (`AdapterFailure::BeforeHeaders`) advances the chain but is not eligible for
  the remembered best failure; only relayed upstream statuses (`429`, `401`,
  `403`, `404`, and `5xx`) are remembered. If every attempt fails before
  headers, shunt therefore returns the synthesized `502 api_error`
  `all upstreams failed (N attempted)`. On the Anthropic Messages route this
  outer-chain synthesis now replaces the pool-specific pre-header exhaustion
  messages for Claude and Codex OAuth pools of any size:
  `all Claude OAuth accounts failed before receiving an upstream response` and
  `all Codex OAuth accounts failed before receiving an upstream response`.
  `[server.codex_endpoint]` is unaffected and retains the latter Codex-specific
  message. This is a third migration behavior change beyond the two deliberate
  changes originally listed in §5.
- **Local adapter errors do not fail over.** Gateway-originated errors that do
  not represent an upstream failure — for example auth misconfiguration,
  Cursor adapter-owned errors, or WebSocket header construction failures —
  return immediately without advancing the chain. This keeps configuration
  errors visible instead of masking them behind another upstream.
- **Early-committed streaming chains fail over inside the committed stream.** A multi-upstream streaming chain whose elements are all `Anthropic`/`Responses` kinds, with at least one `Responses` route (the only kind that early-commits), without the websocket transport, and without a pooled `claude_oauth`/`kimi_oauth` Anthropic route, runs its chain inside the committed SSE response (`proxy/chain_stream`): the response commits `200` immediately (keepalive pings cover the wait), the synthetic `message_start` is deferred until an upstream wins, and pre-header failures — transport errors and advance-status non-2xx — advance to the next upstream, while the configured TTFB timeout stays terminal (`504 timeout_error` event, exactly like the pre-commit loop). An Anthropic-kind winner relays its own SSE (`message_start` included), so the client sees exactly one start either way. A pooled (`chatgpt_oauth` or `xai_oauth`) route's pre-frame account-pool exhaustion is classified like the pre-commit loop (§4): a relayed advance status advances the chain and is eligible as the remembered best failure, transport exhaustion advances without remembering, and the TTFB timeout stays terminal; the synthetic start is deferred until an account actually responds. The remaining streaming deviations, each terminal on the committed stream instead of advancing:
  - a chain containing the websocket transport, a kind other than `Anthropic`/`Responses`, or an Anthropic-kind route on a pooled `claude_oauth`/`kimi_oauth` auth, keeps the pre-commit loop (a Responses element before the chain's end still commits early and pre-empts failover);
  - an Anthropic-kind element's `400`, `402` or `403` body is peeked for 250 ms so an account-level refusal (§3 step 2) advances the committed chain like a pre-commit one; a `400` or `402` body that does not arrive inside the peek falls back to the terminal answer below, while a `403` advances on its status either way (the peek only decides whether it is the organisation-OAuth refusal that also starts a skip window), and a pooled Claude route (excluded above) uses the pre-commit judge instead;
  - a terminal non-2xx (e.g. `400`) from an Anthropic-kind fallback surfaces as the terminal `error` event carrying the upstream's error body, rather than a relayed `400` response (headers are already committed as `200`);
  - a `2xx` whose body is not `text/event-stream` from an Anthropic-kind winner becomes one terminal `error` event (the committed stream cannot relay a non-SSE body), where the pre-commit loop relays it verbatim;
  - the winner's relay ends at the terminal frame — a relayed `message_stop`, or a relayed `error` frame (an Anthropic-kind upstream's own mid-stream error, or a translated backend `error`/`response.failed` event): a mid-relay body failure before it becomes one terminal `error` event (the observer classifies the stream as failed), one after it surfaces nowhere, and the still-open upstream drains detached under a bounded budget so the client's stream completes at the turn and a keepalive ping can never follow the terminal frame — an appended `error` event to a completed response would corrupt it and record the completed request as failed;
  - the committed response carries `content-type`, `x-gateway-model`, and — for a request a `[models.router]` entry routed, or one a `[models.subagents]` overlay diverted — the router pair `x-gateway-routed-model`/`x-gateway-route-source`, decided before the first attempt and so does not depend on which upstream wins: the winner-dependent gateway headers (`x-gateway-upstream`/`x-gateway-upstream-model`) are omitted because the winner is unknown at commit time, and upstream response headers (request ids, `anthropic-ratelimit-*` quota metadata included) never reach the client on this path, even from an Anthropic-kind winner; the stream metrics and span outcome attribute the winner once the stream knows it, and the remembered best-failure preference (`429` > `401`/`403` > `404` > other `5xx`) plus the all-pre-header `502` synthesis follow the pre-commit loop exactly;
  - the access log records the committed `200` (the stream-metrics observer still classifies the error event), exactly like the single-route early-commit path; request metrics stay per-attempt (§3): each failed attempt records its classified status (`429`, `5xx`, …) and the winner records `200`.
  Non-streaming turns are unchanged.

## 7. Implementation surface

| Area | Files |
|---|---|
| Schema, presets, auth map, validation, implicit upstreams | `src/config.rs` (split new modules if it would exceed the 500-line file guidance: e.g. `src/config/upstreams.rs`, `src/config/presets.rs`) |
| Chain resolution | `src/routing.rs` |
| Failover loop, headers, gating, metrics | `src/proxy.rs`, `src/metrics.rs`, `src/adapters/mod.rs`, `src/adapters/responses/error.rs`, `src/adapters/cursor/mod.rs`, `src/model/responses.rs` |
| Account-state re-keying, auth-map credential resolution, persistence version bump | `src/accounts.rs`, `src/state_persist.rs`, `src/usage_poll.rs`, `src/adapters/anthropic/mod.rs`, `src/adapters/responses/pool.rs`, `src/auth/mod.rs`, `src/admin/` |
| Tests | config/routing unit tests; `tests/passthrough.rs`-style wiremock integration tests for chain order, advance classes, best-failure preference, header parity, gating, raw status/failure-class propagation through every adapter path |

Internal identifiers (`ProviderConfig`, `Route.provider`, `route.provider`
pool keys) keep their names in this change; renaming to `Upstream*` is a
follow-up.

## 8. Out of scope / follow-ups

- Builtin model-catalog fallback for upstreams missing from a model's map
  (reference behavior; shunt stays strict).
- User-defined preset tables.
- Auth-scope fields for `xai_oauth` / `cursor_oauth`.
- Internal `Provider*` → `Upstream*` rename.
- Legacy `[providers.*]` deprecation timeline (none planned pre-1.0).
- First-body-frame peek before committing a 2xx to the client, so
  header-successful-but-immediately-dead upstreams could still fail over
  (precedent: the Codex WS first-event peek fallback).
