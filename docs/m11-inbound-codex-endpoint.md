# M11 — Inbound Codex endpoint (Codex CLI → shunt account pool)

M11 adds an opt-in **inbound** OpenAI Responses (Codex) endpoint so the OpenAI **Codex CLI**
itself can point its `base_url` at shunt and be load-balanced across a pool of ChatGPT/Codex OAuth
accounts. Every prior milestone routes traffic the other direction: [M1](m1-responses-translation.md)
translates *Claude Code's* Anthropic Messages requests into the Responses shape shunt sends
upstream, and [M10](m10-codex-multi-account.md) pools the accounts that outbound path uses. M11
is the reverse-facing counterpart — a Codex CLI client talks the Responses protocol directly to
shunt, and shunt relays it untranslated to the same M10 account-pool machinery.

## Contrast with `/v1/messages`

The existing `/v1/messages` path (Claude Code → shunt → Codex) and this endpoint (Codex CLI →
shunt → Codex) share an upstream but differ in kind:

| | `/v1/messages` (outbound, existing) | inbound Codex endpoint (this milestone) |
| :-- | :-- | :-- |
| Inbound client | Claude Code (Anthropic Messages) | OpenAI Codex CLI (OpenAI Responses) |
| Inbound → upstream body | **Translated**: `translate_request` builds a Responses body from the Anthropic Messages request | **Raw passthrough**: the inbound Responses body is forwarded upstream byte-for-byte, no translation |
| Upstream → outbound response | **Re-shaped**: `AnthropicSseMachine` turns Responses SSE into Anthropic SSE (or a single Anthropic JSON body) | **Raw passthrough**: the upstream response (SSE or JSON) is relayed verbatim, preserving status and content-type |
| On pool exhaustion | Re-shapes the last upstream response into an Anthropic-style error envelope (`build_upstream_error`) | Relays the last upstream response verbatim — **not** re-shaped (see below) |
| Model selects provider? | Yes, via `[models.upstream_model]` / `[[routes]]` / `[[route_prefixes]]` | **Opt-in.** By default no — every request goes to the one configured provider and `model` forwards verbatim as a label only. With `[[server.codex_endpoint.routes]]`, an exactly-matching `model` selects that entry's provider instead |

Everything else — the M10 account pool, session-to-account bindings, cooldowns, and refresh — is
shared unchanged between the two paths.

## Configuration

A new opt-in `[server.codex_endpoint]` table, mirroring the [M9](m9-admin-surface.md)
`[server.admin]` opt-in pattern:

```toml
[server.codex_endpoint]
provider = "codex"   # default; the target chatgpt_oauth provider

# Optional: per-model routing to other Responses-compatible upstreams.
[[server.codex_endpoint.routes]]
model = "glm-5.3"          # what the Codex CLI asks for
provider = "glm"           # kind = "responses", with a real credential
upstream_model = "glm-5.3" # optional; defaults to `model`
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `provider` | `"codex"` | Which `chatgpt_oauth` provider's account pool serves inbound Responses requests whose `model` matches no route. |
| `routes` | `[]` | Opt-in per-model routing. Each `[[server.codex_endpoint.routes]]` entry maps one public `model` to a configured `provider`, optionally rewriting the body `model` to `upstream_model`. |

**Absent ⇒ none of the routes are registered** — the default HTTP surface is unchanged. Present ⇒
config validation requires the named provider to exist and use `auth = "chatgpt_oauth"`; otherwise
shunt fails to start with a `ConfigError` naming the problem (unknown provider, or wrong auth
mode). This is the same bearer-leak discipline M8/M10 apply elsewhere: only a `chatgpt_oauth`
provider has the Codex OAuth injection this endpoint depends on.

Each `[[server.codex_endpoint.routes]]` entry is validated at boot too: the named provider must
exist, be `kind = "responses"` (the endpoint relays raw Responses bytes, so an Anthropic-kind
provider cannot serve them — pointing a route at the built-in `kimi` preset, which is
`kind = "anthropic"`, is rejected for exactly this reason), and must not use a credential-free auth
mode (`passthrough` or `none`) — the inbound client's own `Authorization` is always stripped, so
`passthrough` would have nothing to forward and `none` sends nothing by design, leaving the routed
request unauthenticated either way. Every other auth mode a `kind = "responses"` provider can
legally carry — `api_key`, `chatgpt_oauth`, `xai_oauth` — is accepted. Duplicate `model` entries and blank fields are rejected.
Routes are read from the live config snapshot on every request, so adding, editing, or removing one
takes effect on **reload**; only toggling the `[server.codex_endpoint]` table itself on or off needs
a restart (it registers the HTTP routes).

## Routes

When opted in, shunt registers three Responses routes mapping to one passthrough handler:

| Method | Path |
| :-- | :-- |
| `GET`, `POST` | `/backend-api/codex/responses` |
| `GET`, `POST` | `/responses` |
| `GET`, `POST` | `/v1/responses` |

Three Responses paths exist because the Codex CLI always appends `/responses` to whatever `base_url` it is
pointed at: a base ending in `/backend-api/codex` produces `/backend-api/codex/responses` (the
literal path the real ChatGPT backend uses), a base ending in `/v1` produces `/v1/responses`, and
a bare base produces `/responses`. Registering all three lets an operator use either CLI setup
style (§ "Codex CLI setup" below) without shunt needing to know which one a given client chose.

### Web search relay

The Codex CLI runs its built-in web search tool (`web.run`: `search_query`, `open`, and the other
commands) by posting to `<base_url>/alpha/search`, so the same opt-in registers one search route
per base-URL form:

| Method | Path |
| :-- | :-- |
| `POST` | `/backend-api/codex/alpha/search` |
| `POST` | `/alpha/search` |
| `POST` | `/v1/alpha/search` |

They share the Responses routes' handler pipeline — `[server.auth]`, the request body limit, the
session pool key, account selection, failover, refresh, and the OpenAI-shaped gateway errors
(`concurrency::is_codex_path` classifies them too) — and relay the body and the upstream reply
verbatim to `<base_url>/codex/alpha/search` (`<base_url>/alpha/search` for a non-ChatGPT base),
selected by `adapters::responses::CodexOperation`. Two things differ from a turn. A search is not a
model turn, so `[[server.codex_endpoint.routes]]` never applies: it always goes to
`[server.codex_endpoint].provider`, and it is labeled `web_search` in metrics but selects its
account without a model, so no per-model cooldown can block it. And the operation has no WebSocket
form, so only `POST` is registered. Before these routes existed, every web search from a Codex CLI
pointed at shunt failed with an empty `404`.

In addition, shunt registers dedicated Codex model discovery routes:

| Method | Path |
| :-- | :-- |
| `GET` | `/models` |
| `GET` | `/backend-api/codex/models` |

Codex 0.152 and later also requests `<base>/models?client_version=...` and requires a Codex
`{"models":[...]}` envelope. shunt does not synthesize partial `ModelInfo` records: the two
Codex-only paths above return the valid fallback `{"models":[]}`. A request to the shared
`/v1/models` path returns that same Codex fallback when the `client_version` query field is
present, with the query marker taking precedence over Anthropic-looking headers. Without that
query field, `/v1/models` preserves the existing Anthropic discovery response unchanged. All
three variants pass the existing model-discovery authentication gate first, and the Codex-only
paths remain absent when `[server.codex_endpoint]` was not enabled at boot.

The three Codex-shaped variants also read the `[server.auth]` `jwt_header` and `jwt_cookie`
slots, with the same slot order, cookie `Origin` rule, and repeated-slot handling as the
Responses routes (see `inbound-jwt-auth.md`). They keep accepting every credential they accepted
before: static tokens in the configured header, `x-api-key`, or `Authorization: Bearer`, a Bearer
JWT, and a `[server.gateway]` login token. The Anthropic-shaped `/v1/models` response (no
`client_version`) accepts a JWT only in `Authorization: Bearer`. Each Codex-shaped response
stays the empty Codex catalog.

### Client analytics sink

The same opt-in also registers `POST /backend-api/codex/analytics-events/events` and
`POST /codex/analytics-events/events`, covering the default ChatGPT-style and root-style
`chatgpt_base_url` forms. The Codex CLI posts JSON batches shaped as
`{"events":[{"event_type":"...","event_params":{...}}]}`. shunt authenticates these routes the
same way as the Responses routes, accepts the body, and always returns `200` with `{}` after the
auth check. It never forwards the batch: selecting one pooled account would misattribute the
client's product telemetry to that account.

The body and event properties are discarded without logging or export. Only a per-event-name
`shunt.codex_client_events` counter is emitted to the already opt-in Sentry/OpenTelemetry metric
sinks. Event names are limited to 64 bytes and to lowercase ASCII letters, digits, `.`, `_`, and
`-`; invalid names become `other`, while malformed or unrecognized batches are counted once as
`unparsed`. Oversized or unreadable bodies also succeed and are counted as `unparsed`. With no
metric sink configured, these routes are pure discard sinks.

## Provider selection: fixed by default, per-model when configured

By default this endpoint does not route by model. Every inbound request goes to the **one**
provider named in `[server.codex_endpoint]`, and the inbound body's `model` field is forwarded
upstream verbatim — read only for metrics/logging labels, never used to pick a provider — so a
request naming a model the account pool's ChatGPT subscription isn't entitled to fails exactly the
way it would talking to the real ChatGPT backend directly (see
[`codex-configuration.md` §5](codex-configuration.md#5-model-slugs)).

`[[server.codex_endpoint.routes]]` opts a specific model out of that. When the body's `model`
**exactly** equals a route's `model`, the request goes to that route's provider instead. The match
is byte-exact and case-sensitive: no prefix matching, and no `[1m]` context-window stripping (the
Codex CLI never appends that hint, so a looser match would only over-capture). Model ids are opaque
— `.`, `/`, `~`, and mixed case all route as written, which matters because vendor slugs look like
`openai/gpt-5.6-sol` (Vercel AI Gateway), `~openai/gpt-latest` (OpenRouter), and `MiniMax-M3`
(MiniMax). A `model` that cannot be read at all never matches a route: `unknown` is a
shunt-authored label, not a model id, so a route declared for the literal model `unknown` cannot
capture a malformed body — it falls through to the fixed provider as before.

Metrics, spans, and Sentry label a routed request with the **routed provider** and the **public**
model the client asked for; only the wire body and `upstream_model` carry the upstream id.

### Routed requests to non-ChatGPT upstreams

A route naming another `chatgpt_oauth` provider keeps the whole passthrough described below — its
own account pool, session bindings, failover, refresh, `x-shunt-account`, and verbatim
header forwarding. One header is the exception: when the route rewrites `upstream_model`, the
client's `x-codex-routing-hint` (which names the *public* model it asked for) no longer describes
the body, so it is dropped rather than forwarded contradicting it. shunt does not re-synthesize the
hint — it does not own that grammar for a routed id — and lets the backend route on the body alone.
A route naming any other provider (a native Responses API such as Z.ai GLM,
DeepSeek, Kimi Code, MiniMax, OpenRouter, Vercel AI Gateway, or stock OpenAI) takes a deliberately
narrower path:

- **Header allowlist, not a strip list.** Verbatim header forwarding exists to be byte-faithful to
  the *ChatGPT* backend, which gates on the CLI's real identity. A third party has no use for
  `originator`, `version`, `user-agent`, `session-id`, or `x-codex-*`, and forwarding an inbound
  `authorization` / `x-api-key` would leak a caller's own secret to a host it was never issued for.
  So the routed request is built from scratch: only `content-type` (defaulted to
  `application/json`) and `accept` come from the client. Added to that are the resolved credential
  and whatever identity the *routed upstream itself* gates on: `OpenAI-Beta: responses=experimental`
  under the same flavor gate the outbound path uses (skipped for xAI/Grok), for an `xai_oauth` route
  the four Grok-CLI headers the subscription chat proxy requires, and for an `api_key` route to the
  stock OpenAI host (`api.openai.com` exactly) the four session-affinity headers (`session-id`,
  `thread-id`, `x-client-request-id`, `x-codex-window-id`) generated from the resolved conversation
  id. The client's own `session-id` and `x-codex-*` stay stripped in every case — a stock-OpenAI
  route's headers are generated, never forwarded. Everything else is dropped by construction, so a
  header added later cannot start reaching a third party because nobody remembered to deny it.
- **Body `model` rewrite.** When the route's `upstream_model` differs from what the client asked
  for, shunt parses the body, replaces the top-level `model`, and re-serializes it. Every other
  field is preserved. A body that is not a JSON object cannot be rewritten and is rejected with a
  gateway-owned `400 invalid_request_error` (in the OpenAI error envelope) rather than sent on
  naming a model the upstream does not serve; an over-cap zstd expansion is the same `413` the
  label path reports.
- **Identity encoding.** The routed body is always sent uncompressed — a zstd request body is a
  ChatGPT/Codex-backend convention that a stock Responses API does not accept — so a compressed
  inbound body is decoded even when nothing needs rewriting, and `content-encoding` is not
  forwarded. The decode is not repeated: when any route is configured, the bounded blocking task
  that already decoded the body to read its `model` hands that same buffer to the routed path. The
  rewrite itself is bounded too — inline for a small body, on the blocking pool under its own
  admission slots above the calibrated inline gate — so a multi-megabyte `serde_json` round trip
  never runs on the async executor.
- **One credential, no pool, no failover.** shunt resolves the routed provider's single credential
  (`api_key` from its `api_key_env`, or an OAuth bearer) and sends exactly one request. There is no
  account rotation to fall back to. For an `xai_oauth` route whose account pool is non-empty, that
  credential is the first account in pool selection order (the provider's `account`/`accounts`
  scope honored); an empty pool uses `~/.shunt/xai-auth.json` ([M18](m18-xai-multi-account.md)).
- **Verbatim relay.** The upstream response is relayed unchanged — status, body, and headers,
  including `retry-after` on a 429 — so the Codex CLI backs off against the third party's real
  signal instead of a rotation shunt invented. A 429 or 5xx is *not* a failover trigger here.

The URL is the provider's `base_url` with `/responses` appended (a `chatgpt_oauth` provider gets
`/codex/responses` instead), so an operator configures the same `base_url` the vendor documents for
the Codex CLI.

Reading that label has to account for compression. Current Codex releases zstd-compress the
Responses request body whenever they talk to the ChatGPT backend, which is true of the
`chatgpt_base_url` client shape pointed at this endpoint (issue #285). The compressed bytes relay
upstream unchanged — `content-encoding` is not stripped — but they are not JSON, so the label parse
decodes an in-memory copy first (bounded by the same 64 MiB cap the endpoint already applies to an
uncompressed body). If the body still cannot be read — an undecodable frame, an over-cap expansion,
or a content coding shunt does not decode — the request relays normally and only the label degrades
to `unknown`, with a `warn` naming the reason. It is never silently swallowed: an unexplained
`model="unknown"` on every metric, log line, and span was the original symptom. With no routes
configured that decoded copy is dropped as soon as the label is read; with routes configured it is
kept and handed to the routed path, which would otherwise decode the same body a second time.

## Raw passthrough

The inbound Responses body is forwarded upstream **byte-for-byte** — no `translate_request`, no
model/effort resolution, no field rewriting of any kind. The upstream response is relayed back
**verbatim**: the status code and (almost) every upstream response header are preserved unchanged,
so an SSE reply stays `text/event-stream`, a non-streaming reply stays a single `application/json`
body, and headers like `retry-after` and `x-codex-turn-state` reach the CLI untouched. There is no
`AnthropicSseMachine`, no keepalive-ping injection, and no error re-shaping on a normal request —
the Codex CLI speaks the same wire protocol to shunt that it would speak directly to
`chatgpt.com`.

### Header passthrough

Because the inbound client **is** a real Codex CLI (unlike the `/v1/messages` path, where shunt
*impersonates* one), the passthrough forwards the client's **own request headers verbatim** rather
than synthesizing them. shunt's translating path builds a fresh request with a Codex
identity (by default `originator=codex_cli_rs`, `user-agent=codex_cli_rs/0.177.1`, `version=0.177.1`,
`OpenAI-Beta: responses=experimental`) and session/window headers derived from the resolved
conversation id — a routed request that arrives with the CLI's own `thread-id`,
`x-client-request-id`, or `x-codex-window-id` keeps those values verbatim, and only the absent
ones are generated (`session-id` always stays shunt's resolved id, so it equals the body's
`prompt_cache_key`). `SHUNT_CODEX_CLIENT_VERSION` affects the synthesized identity only.
Inbound passthrough forwards whatever `version`, `originator`, `user-agent`,
`OpenAI-Beta`, `session-id`, `thread-id`, `x-codex-window-id`, `x-codex-*`, `content-type`, and
`accept` the Codex CLI sent, so the client's **real** version drives the backend's
`minimal_client_version` model gating (see
[`codex-configuration.md` §5](codex-configuration.md#5-model-slugs)) exactly as if it were talking
to `chatgpt.com`. The only request headers shunt changes are:

- **Swapped in** per selected pool account: `Authorization: Bearer <account>` and
  `chatgpt-account-id` (replacing whatever the client sent).
- **Stripped**: the shunt client-token header (the default `x-shunt-token` is stripped unconditionally
  — even on an ungated endpoint, or one using a custom auth header — so it never leaks upstream),
  the client's own `Authorization`/`chatgpt-account-id` (replaced above), `x-api-key` (stripped
  unconditionally too — the target provider is validated `chatgpt_oauth`-only at boot, so no inbound
  `x-api-key` value can ever be a valid upstream credential; a client that sets both `Authorization`
  and `x-api-key` to the same key, as Claude Code's `apiKeyHelper` does, must not have the second slot
  leak the first slot's secret), `accept-encoding` (so the
  upstream body stays uncompressed for a clean byte relay), and framing/hop-by-hop headers the HTTP
  client recomputes (`host`, `content-length`, `connection`, …).

On the response side, framing/hop-by-hop headers (`content-length`, `content-encoding`,
`transfer-encoding`, `connection`, …) are dropped so axum can frame the streamed body, and
`set-cookie`/`set-cookie2` are dropped so an upstream/edge session cookie (e.g. Cloudflare
`__cf_bm`/`cf_clearance`) bound to shunt's server-side egress is never leaked to the untrusted
inbound client (CWE-200/CWE-201); every other upstream header is relayed verbatim.

## Inbound authentication

Gated by `[server.auth]`, because the provider injects a server-side Codex bearer that must not be
handed to an unauthenticated caller. The client presents the shunt client token **either** through
the configured header (default `x-shunt-token`) **or** as an OpenAI-style `Authorization: Bearer
<token>` — the `OPENAI_API_KEY` / `env_key` idiom the Codex CLI (and LiteLLM/llmgateway proxy setups)
use, so no custom header is required. Both are checked by `InboundAuth::authenticate_bearer` (the
`/v1/messages` path uses the header-only `authenticate`; only this endpoint additionally accepts the
Bearer form, since its client is a Codex CLI). Without a configured `[server.auth]`, the endpoint is
open — acceptable for loopback or personal use, not for a shared gateway.

Critically, the client's `Authorization: Bearer` header is **never forwarded upstream**, whatever it
carries: if it holds the shunt client token it authenticates the request (via `authenticate_bearer`
above) and is then stripped; if it holds anything else (e.g. the Codex CLI's own ChatGPT credential)
it fails the inbound check and is likewise stripped. The shunt client-token header is **stripped**
too, and so is `x-api-key` — unconditionally, whether or not `[server.auth]` is configured, since the
gate never reads that header and the upstream is `chatgpt_oauth`-only — so neither the shunt token
nor the client's own credential, in either slot, ever leaks to the backend. The passthrough forwards the
Codex CLI's own request headers verbatim (see [Header passthrough](#header-passthrough) below) but
**swaps in only** the selected pool account's `Authorization` bearer + `chatgpt-account-id` — see
[`codex-configuration.md` §4.4](codex-configuration.md#4-authentication-codexauthjson). Nothing
about the client's own credential reaches the Codex backend.

## Account pool reuse (M10)

Session-to-account bindings (ADR-0008), quota-aware selection (issue #195), reactive failover, cooldowns, storm control, per-account refresh, and identity coalescing are all reused unchanged from [M10](m10-codex-multi-account.md) — this endpoint adds no new pool logic, only a new entry point into it. Account resolution goes through the shared `resolve_pool_accounts` path: configured entries are used directly, while an empty list uses the store directory-mtime cache and fills each scanned account's stable identity from its Codex `account_id`. The existing empty-store single-account fallback remains unchanged.

- **Session key.** The Codex CLI's own `session-id` request header is the session key, falling
  back to `x-claude-code-session-id` for parity with the outbound path. The session is bound to
  one account in the binding table the outbound pool shares (see
  [M8 session bindings](m8-anthropic-multi-account.md#session-bindings)). The table is keyed by
  the key's SHA-256 hash, never the raw id. The binding stays on its account until that account
  cannot serve and another account serves successfully, or until it has stayed soft-near for 60
  seconds while a healthy alternative exists (see
  [M8 session bindings](m8-anthropic-multi-account.md#session-bindings)). It does not move back on recovery.
  HTTP and WebSocket turns of one session share the binding. Only a `2xx` serve commits it, so a
  verbatim-relayed error leaves the binding unchanged. When `[server.auth]` is configured, the
  session key is namespaced with the authenticated client name (`{client}:{session-id}`,
  mirroring the outbound path) so that on a multi-tenant gateway one client cannot pin another
  client's session onto a chosen account by replaying its `session-id`.
- **Failover** follows M10's rules exactly: every `429` rotates (cooldown = `retry-after` clamped
  1–3600s, default 60s); a `5xx` or transport failure cools the account for 30s and rotates; a
  `401` on a refreshable (store/`credentials`) account triggers a force-refresh and one retry (5
  minutes + rotate if still failing); a `401` on a `token_env` account (not refreshable) cools for
  5 minutes and rotates; an unresolvable credential cools for 5 minutes and rotates.
- **Success.** A successful pooled response clears that account's cooldown and carries an
  `x-shunt-account: <name>` response header, same as the outbound path — use a neutral account
  label on a shared gateway (see M10's header note).

## Exhaustion behavior (differs from `/v1/messages`)

When every account in the pool has been tried and **at least one** upstream response was
received, shunt relays the **last** upstream response **verbatim** — status and body unchanged.
This is the opposite of the `/v1/messages` Codex path, which re-shapes the last response into an
Anthropic-style error envelope (`build_upstream_error`); a passthrough client expects the raw
Responses-shaped body it would have gotten from `chatgpt.com` directly, error or not.

If every account fails **before** any upstream response is received at all (for example, every
account's credentials are unresolvable), there is no real upstream body to relay, so shunt returns
a gateway-owned `502 bad gateway` with the fixed message `all Codex OAuth accounts failed before
receiving an upstream response`.

Every **gateway-owned** error on this endpoint — this 502, the inbound-auth `401`, an oversized or
unreadable request body, a Codex endpoint disabled by hot reload, or an account-store scan failure — is returned
in the **OpenAI Responses error shape** (`{"error":{"message":..,"type":..,"code":null}}`),
preserving its status code, so a Codex CLI (or any OpenAI Responses client) parses it through its
own error path rather than the Anthropic `{"type":"error",...}` envelope shunt uses elsewhere. This
is the one deliberate exception to the byte-for-byte passthrough: relayed **upstream** errors
(429/4xx/5xx from the backend) still pass through verbatim and unchanged. The re-shaping happens
once, at the endpoint boundary (`codex_endpoint::post` → `error::into_openai_error_shape`), so the
Anthropic Messages path keeps its own error shape untouched (issue #127).

## Single-account fallback

If the configured provider has no `[[accounts]]` and the account store is also empty, shunt falls
back to the single default `~/.codex/auth.json` / `$CODEX_AUTH_FILE` credential — no pool, no
failover, no `x-shunt-account` header — mirroring M10's existing single-account behavior on the
outbound path. A user with one Codex login therefore works out of the box the moment
`[server.codex_endpoint]` is set, with no account configuration at all.

## Transports: HTTP/SSE and WebSocket

Each of the three Responses paths serves two inbound transports, independent of whether the
configured provider sets the outbound `websocket = true`
([Codex WebSocket v2 transport](m7-codex-websocket.md)):

- **HTTP `POST`** — the byte-faithful passthrough described above.
- **WebSocket `GET` upgrade** — authentication completes before `101 Switching Protocols`. On an
  open socket, a `response.create` frame with `generate: false` is a warmup answered locally; a
  live `response.create` reuses the HTTP account pool, forces `stream: true` upstream, and
  forwards each upstream SSE `data:` payload as one WebSocket text frame through the first
  terminal event (`response.completed`, `response.done`, `response.failed`,
  `response.incomplete`, or `error`). Replacing a turn or closing the socket cancels the active
  upstream body. Client frames and SSE events are capped at 4 MiB, and protocol or upstream
  failures arrive as standalone `type: "error"` frames carrying only safe response metadata.
  Failures before the upgrade (missing client token, a handshake without valid upgrade headers,
  an endpoint disabled by reload) return the OpenAI Responses error shape over HTTP.
  An incremental `response.create` frame (`previous_response_id` plus only the new input) is
  expanded against the connection's own transcript — the previous turn's full input plus the
  output items of its completed response — because the ChatGPT HTTP backend rejects
  `previous_response_id`; the id is stripped only for turns served by a ChatGPT backend, and a
  frame whose input already carries the whole history is forwarded without expansion. An id that
  does not name this connection's last completed response is dropped and the input forwarded as
  sent: without a transcript shunt cannot tell a delta from a full history, so a client that sends
  only a delta then loses the earlier context (e.g. after a reconnect) — resend the full history
  on a new connection. A turn routed by `[[server.codex_endpoint.routes]]` to a non-ChatGPT
  provider receives the frame unchanged, `previous_response_id` included, when that provider
  issued the id (or shunt does not know it); an id issued by a different backend on the same
  connection cannot resolve there, so it is stripped and the delta expanded instead.

Without `[server.auth]`, a browser-originated upgrade is admitted only when its `Origin` matches
the `Host` header. That check cannot tell `http` from `https` on the same host — shunt does not
see the client-facing scheme when TLS terminates at a proxy — so gate the endpoint with
`[server.auth]` for anything beyond loopback.

## Spend limits

With `[server.spend]` configured, the endpoint enforces and meters the same per-principal caps as
`/v1/messages` ([Gateway spend limits](gateway-spend-limits.md), issue #733). Without it, nothing
here applies.

- **Checked before any upstream call.** Every turn is assessed first, on the HTTP `POST` of all
  three Responses paths and on the Responses WebSocket. The principal is the one `/v1/messages`
  uses: the static `[server.auth]` token name, the verified JWT identity (`identity_claim`, the email by default), or `shunt:anonymous` without
  `[server.auth]`. This endpoint does not accept gateway-login sessions.
- **HTTP refusal.** An over-cap turn gets `429` with
  `{"error":{"message":…,"type":"usage_limit_reached","code":"usage_limit_reached","resets_at":<epoch s>}}`
  and the headers `retry-after`, `x-should-retry: false` and `x-codex-promo-message: <blocked_message>`.
  The promo header is sent only when `blocked_message` is plain ASCII; the text always rides in the
  message. The refusal is built by the endpoint itself, not by the generic OpenAI error shaping,
  which would drop `code`, `resets_at` and the promo header. The named cap is the reached cap that
  resets last.
- **Fail-closed.** With `fail_closed_on_error`, a capped principal whose spend state is unavailable
  is refused with the same `usage_limit_reached` type and the message `spend limit unavailable`, with
  no `resets_at` and no `retry-after`.
- **What the Codex CLI shows.** At `rust-v0.159.3`, a `429` with
  `usage_limit_reached` becomes the CLI's usage-limit error, which it does not retry. The CLI
  renders its own "You've hit your usage limit … Try again at <resets_at>" text, with the promo
  message when the header is present, and ignores the server message.
- **WebSocket.** A refused `response.create` gets one frame,
  `{"type":"error","status":429,"error":{…as above…},"headers":{"retry-after":…,"x-codex-promo-message":…}}`.
  The socket stays open and each later turn is assessed afresh. A `generate: false` warmup makes no
  upstream call and is not checked.
- **Web search.** `/alpha/search` and its aliases are refused with the same error when over cap, and
  are never metered.
- **Metering.** A completed turn is billed from the Responses `usage` into the counters
  `/v1/messages` writes, so one cap bounds both surfaces. Cached tokens are billed at the cache-read
  rate and the rest of the input at the input rate; reasoning is inside output; there is no cache
  write. Pricing is keyed by the serving provider, the client model and the upstream model.
- **GPT pricing.** The built-in catalog has no GPT or Codex prices, so those models bill at the
  unknown-model rate unless the operator adds `[[server.spend.pricing.overrides]]` rows (an example
  is in [Gateway spend limits](gateway-spend-limits.md#inbound-codex-endpoint-metering)). Rows for
  the endpoint's provider or its routes are not flagged as unreachable.
- **Floor.** A turn that ends without reported usage (client close, replaced turn, broken stream)
  is billed the input estimated from the request body plus the output text already delivered.
- **Non-streamed bodies.** A non-streamed 2xx JSON Responses body is billed from its `usage` with the
  same cached split. One that reports no input (no readable `usage`, a cut body, or a body over 4 MiB)
  bills the input estimated from the request body instead, alongside the output floor. A body the
  client drops before its first byte is polled is not billed, as on `/v1/messages`.

## Reload behavior

Like `[server.admin]`, the route set is decided **once at boot** from the initial config — a
config reload cannot add or drop these routes. A reload *can* change which provider
`[server.codex_endpoint].provider` names; toggling the table on/off at runtime instead logs a
warning that a restart is required to register or drop the routes.

## Codex CLI setup

Point the Codex CLI at shunt with one of two `~/.codex/config.toml` shapes:

**1. Mirror the ChatGPT base URL** (keeps ChatGPT-subscription auth mode in the CLI — the CLI keeps
sending its own ChatGPT credential, so this shape still needs the CLI's local `~/.codex/auth.json`
login and only works against an **ungated** endpoint; with `[server.auth]` set, that ChatGPT bearer
is not the configured shunt token and is rejected, so use shape 2 there):

```toml
chatgpt_base_url = "http://<shunt-host>:3001/backend-api/codex"
```

The CLI appends `/responses`, landing on shunt's `/backend-api/codex/responses` route.

**2. A custom model provider** (selected via the CLI's `model_provider` setting):

```toml
[model_providers.shunt]
base_url = "http://<shunt-host>:3001/v1"
wire_api = "responses"
```

The CLI appends `/responses`, landing on `/v1/responses`.

When `[server.auth]` is configured on shunt, add the shunt client token as a header the CLI sends
— e.g. on the custom `model_providers.shunt` table:

```toml
[model_providers.shunt]
base_url = "http://<shunt-host>:3001/v1"
wire_api = "responses"
http_headers = { "x-shunt-token" = "<token>" }
```

A loopback `base_url` may stay plain `http://` (shunt allows loopback over plaintext); use
`https://` for anything remote. The Codex CLI's own ChatGPT login is irrelevant once pointed at
shunt this way — shunt supplies the account from its own pool, not the CLI's local
`~/.codex/auth.json`. Provision pool accounts the same way as the outbound path:
`shunt login codex --name <name>` (see
[`codex-configuration.md` §13](codex-configuration.md#13-multi-account-pooling)).

## Out of scope / follow-up

- **Chat-Completions-only upstreams.** A route may only name an upstream that natively implements
  the **Responses** API. The endpoint relays raw Responses bytes, so a provider that speaks only
  `/chat/completions` cannot serve them yet (the adapter exists, see the translation bullet below). Vendors
  that document a native Responses endpoint for the Codex CLI (Z.ai GLM, DeepSeek, Kimi Code,
  MiniMax, Mimo, OpenRouter, Vercel AI Gateway) are the supported shape; anything else is not.
- **Custom model discovery records for the Codex CLI.** shunt serves the valid empty fallback
  `{"models":[]}` for Codex CLI discovery but does not synthesize custom `ModelInfo` records or
  advertise third-party Codex routes. The Codex CLI learns non-OpenAI slugs the way these vendors
  document it — a `~/.codex/models.json` catalog referenced by `model_catalog_json` in
  `~/.codex/config.toml` — while the CLI's own `model` setting is what selects a shunt route.
  See [`codex-configuration.md` §17.5](codex-configuration.md#175-route-models-to-third-party-upstreams).
- **Translation for non-Responses upstreams.** The translation core for routing an inbound
  Responses request to an Anthropic-Messages or Chat-Completions upstream exists under
  `src/model/inbound_responses/` ([M16](m16-codex-inbound-translation.md)) but is not yet
  dispatched to; wiring it behind the per-model routes above is the follow-up for #477.
- **Admin surface integration.** [M9's](m9-admin-surface.md) dashboard reports `claude_oauth` pool
  health only; extending it to show inbound-Codex-endpoint traffic is a separate follow-up.
