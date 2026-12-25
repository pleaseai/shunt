---
title: Configuration Reference
description: Every shunt.toml key — server, providers, routes, models.
---

The keys below are shown in TOML, but a config file may also be written in YAML (`shunt.yaml`/`shunt.yml`) — the schema is identical, only the syntax differs. See [Configuration](/guides/configuration/) for file locations, precedence, and an annotated example. Full template: [`shunt.toml.example`](https://github.com/pleaseai/shunt/blob/main/shunt.toml.example).

## Secret references

Any string value in the config file may be written as `${VAR}` or `${file:/abs/path}` instead of a literal, so a secret doesn't have to sit in the file itself. Full details, including redaction and hot-reload interaction, are in [`docs/config-secrets.md`](https://github.com/pleaseai/shunt/blob/main/docs/config-secrets.md).

| Form | Resolves to | Constraints |
| :-- | :-- | :-- |
| `${VAR}` | Environment variable `VAR` | May be embedded in a longer string, e.g. `"Bearer ${TOKEN}"`. Config load fails if `VAR` is undefined |
| `${file:/abs/path}` | The file's contents, trimmed | Must be the field's entire value, and the path must be absolute. Config load fails if the file is unreadable, the path is relative, or the reference is embedded in a longer string |

`$${` escapes to a literal `${`. Resolution is not recursive — a resolved value is not re-scanned for further references. This applies only to the config file; `SHUNT_*` environment overrides are used as-is. It reruns on every config load, including [hot reload](https://github.com/pleaseai/shunt/blob/main/docs/config-reload.md), so a `${file:}`-backed secret can be rotated by rewriting the referenced file and triggering a reload, without restarting shunt. Whether the new value then takes effect follows the field's own reload behavior: `[sentry]` and `[otel]` are initialized once at startup, so rotating a secret in those two sections updates the config but needs a restart to apply.

Seven field paths are additionally typed as a redacting secret and render as `[redacted]` in diagnostic output: [`[sentry] dsn`](#sentry-optional), [`[otel.headers]`](#otelheaders-optional) values, [`[server.gateway.telemetry] forward_to[].headers`](#servergatewaytelemetry-optional) values, [`[server.gateway.session] jwt_secret`](#servergatewaysession-optional), [`[server.auth.exchange] signing_secret`](#serverauthexchange-optional), and the `key` of each [`[[server.admin.write_keys]]` and `[[server.admin.read_keys]]`](#serveradmin-optional) entry. For the first five, a literal value still works exactly as before; shunt additionally logs one advisory warning on each config load (at boot and on every hot reload) naming the affected field paths — never the values — suggesting `${VAR}` / `${file:...}`. The two admin key arrays are the exception: a literal there **fails config load** rather than warning, so an admin key never lives in the config file.

The existing `tokens_env`, `jwt_secret_env`, `client_secret_env`, `api_key_env`, `users_env`, `token_env`, and `tokens_file` fields are unaffected by this and keep naming an environment variable or file path, as before (`jwt_secret_env` is separately deprecated in favor of [`session.jwt_secret`](#servergatewaysession-optional)) — see each field's own entry below.

## `[server]`

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `bind` | `127.0.0.1:3001` | Address shunt listens on |
| `default_provider` | `anthropic` | Provider for any model with no matching route |
| `shutdown_timeout_seconds` | `30` | Seconds after the first SIGTERM/SIGINT for active HTTP/SSE/WebSocket work to drain before the remainder is cancelled. Must be `1`–`3600`; changing it requires a restart |
| `max_concurrent_requests` | `1024` | Maximum inbound requests in flight through response-body completion. Excess requests are shed immediately with `503` and `Retry-After: 1`; `0` disables the limit. `/` and `/health` are exempt. A restart is required after changing this key |
| `sse_keepalive_seconds` | `30` | Idle seconds before an SSE `ping` is injected; `0` disables ([details](/guides/shared-gateway/#sse-keepalive-pings)) |

## `[server.access_control]`

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `allow_cidrs` | `[]` | Allowed client CIDRs. A non-empty list makes other addresses default-deny. `/` and `/health` bypass this allow check only |
| `deny_cidrs` | `[]` | Denied client CIDRs. Deny is evaluated first and also applies to `/` and `/health` |
| `trust_forwarded_for` | `false` | Use the first `X-Forwarded-For` value, then `X-Real-IP`, instead of the connection peer. Enable only behind a trusted proxy that overwrites client-supplied forwarding headers |

CIDRs are validated by `shunt check`. A missing peer address is rejected when `allow_cidrs` is non-empty. Access-control changes require a restart because the router layer is installed at boot.

This `trust_forwarded_for` switch is independent of `[server.gateway] trust_forwarded_for`. The access-control switch decides the client address for CIDR allow/deny rules and for the token-exchange failure limit (`[server.rate_limits.exchange_failure]`); the gateway switch affects only the device-flow rate limiters and has no effect on the exchange. If both surfaces run behind a trusted reverse proxy, set both switches. Setting only one leaves the other surface using the socket peer address.

## `[server.limits]`

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `max_request_bytes` | `33554432` (32 MiB) | Maximum body bytes for Anthropic Messages and inbound Codex Responses requests. An oversized declared `Content-Length` is rejected before body buffering; chunked bodies use the same cap while being read. Returns `413 request_too_large`. Other gateway, admin, telemetry, and analytics routes retain their endpoint-specific limits. Hot-reloads |
| `max_request_header_bytes` | _(unset)_ | Maximum sum of parsed header-name and header-value lengths across all headers. This is not raw HTTP wire size. Returns `431`; changing it requires a restart |
| `max_url_length` | _(unset)_ | Maximum request URI string length, including the query. Returns `414`; changing it requires a restart |

`max_request_bytes` must be greater than zero. The optional limits must be greater than zero when set. The 32 MiB body default replaces the previous hardcoded 64 MiB limit; raise it for larger file or image requests.

## `[server.timeouts]`

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `upstream_ttfb_ms` | `120000` | Maximum wait for inference-upstream HTTP response headers; `0` disables. The response body then has no wall-clock cap, preserving long SSE streams. Turns that have not committed an SSE response return `504 timeout_error`; a committed streaming turn surfaces the timeout as one terminal SSE `error` event carrying the same envelope — the timeout never advances a chain. Hot-reloads |

This timeout covers the Anthropic Messages transports, OpenAI Responses HTTP transport (including WebSocket fallback), Gemini HTTP transport, and inbound Codex Responses passthrough. It does not cover Codex WebSocket turns, Cursor transports, Antigravity processes, discovery, login/OAuth, usage polling, OIDC, or telemetry relay.

## `[server.rate_limits]`

| Table | `max` default | `window_seconds` default | Meaning |
| :-- | :-- | :-- | :-- |
| `device_authorization` | `30` | `600` | Per-IP fixed-window limit for `POST /oauth/device_authorization` |
| `device_verify` | `10` | `600` | Independent per-IP fixed-window limit for `user_code` submissions at `POST /device` |
| `exchange` | `60` | `600` | Successful `POST /v1/oauth/token` exchanges per verified identity. The identity is the value the matching [`[[server.auth.jwt]]`](#serverauthjwt-optional) entry extracts (its identity claim), counted per entry: two entries on one issuer have separate counts, and so do two identities from one address |
| `exchange_failure` | `10` | `600` | Failed `POST /v1/oauth/token` attempts per client address: a wrong `Content-Type`, an unreadable, oversized or malformed body, wrong field types or a missing `assertion`, an unsupported `grant_type`, or an assertion no opted-in entry verifies (the `400`s and the `401`). A successful exchange, a `503` because a key set could not be fetched, and an identity-limit `429` are not counted |

Each table is optional and merges per field with its defaults, so setting only `max` keeps the default window. Both `max` and `window_seconds` must be greater than zero, so no limit can be switched off. The device tables are inert without `[server.gateway]`; the exchange tables apply whenever [`[server.auth.exchange]`](#serverauthexchange-optional) is configured, with or without `[server.gateway]`. The limiter stores are created at boot, so changes require a restart (a reload logs the existing restart warning). Counters are memory-only and lost on restart, and each limiter tracks at most 4,096 keys and sweeps idle ones.

Over either exchange limit the endpoint answers `429` with `{"error":"slow_down","error_description":"Too many requests. Wait before retrying."}`, `Retry-After` set to the whole seconds until that key's window resets, and `Cache-Control: no-store`; both limits give the same body, so only `Retry-After` can differ. Once an address is over `exchange_failure`, its requests are refused before the body is read or any assertion is verified, even a valid one. A failure is counted when it is answered, so requests from one address that are already in flight when it reaches the limit still complete; later requests are refused. The address is the TCP peer, or the first `X-Forwarded-For` value and then `X-Real-IP` when `[server.access_control] trust_forwarded_for` is `true` (`[server.gateway] trust_forwarded_for` does not affect it); a forwarded `ip:port` is keyed by its IP. At capacity, a new identity is refused with `429`; a new address can still exchange a valid assertion, but its failures are answered `429` without being tracked. A refused key has no window of its own, so these capacity refusals set `Retry-After` to the full window. See [Workload token exchange](/reference/endpoints/#workload-token-exchange) for the error table.

## `[server.auth]` (optional)

Presence of this table enables inbound client-token auth ([details](/guides/shared-gateway/)):

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `header` | `x-shunt-token` | Header carrying the client token |
| `tokens_env` | `SHUNT_CLIENT_TOKENS` | Env var holding comma-separated `name:token` pairs |
| `jwt_header` | unset | Header the inbound Codex endpoint (and its Codex-shaped model discovery) also reads an IdP JWT from, for Codex `gateway_oauth` `delivery.kind = "header"` ([details](#codex-gateway-oauth-jwt_header-and-jwt_cookie)) |
| `jwt_cookie` | unset | Cookie the inbound Codex endpoint (and its Codex-shaped model discovery) also reads an IdP JWT from, for `delivery.kind = "cookie"` |

The named environment variable must contain one or more credentials, for example `SHUNT_CLIENT_TOKENS="alice:<token>,bob:<token>"`. Startup fails closed if the table is present but the variable is unset, empty, or malformed. Gated routes (mapped `/v1/messages` inference and `GET /v1/models` discovery) accept the token via the configured header, `Authorization: Bearer`, or `x-api-key` — the dedicated header wins when several carry valid tokens.

`tokens_env`'s own value, like any config-file string, can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)); it still names the environment variable shunt reads the tokens from.

A request whose whole route chain is `passthrough` skips this gate: such a route forwards the caller's own upstream credential, so the gateway lends them nothing. **`kind = "antigravity_cli"` is exempt from that exemption** and is always treated as credential-injecting, whatever its `auth` says. The adapter ignores the caller's credential entirely and runs the operator's local `agy` with `--dangerously-skip-permissions`, so a passthrough Antigravity route would otherwise be unauthenticated local code execution as the user running shunt — sandboxed or not. Note this closes the exemption, it does not create a requirement: with neither `[server.auth]` nor [`[server.gateway]`](#servergateway-optional) configured, every route stays open, which is why an unsandboxed Antigravity provider is [refused outright off loopback](#providersname-legacy).

With no inbound authentication configured (neither this table nor [`[server.gateway]`](#servergateway-optional) login), a route that injects a credential refuses cross-origin requests with `403 permission_error`. When present, `Sec-Fetch-Site` is authoritative: `same-origin` and `none` pass, while other values are refused. This permits same-origin browser requests behind a reverse proxy that rewrites `Host` without weakening cross-origin protection. If `Sec-Fetch-Site` is missing, shunt falls back to comparing `Origin` with `Host`, so such a proxy must preserve `Sec-Fetch-Site`. Browsers send that header only to HTTPS or loopback addresses, so requests sent to shunt over plain `http://` at any other address always use the fallback. If a proxy rewrites `Host` in that setup, even same-origin requests are refused with `403`; configure the proxy to forward the original `Host`. The inbound Codex routes do the same whenever this table is absent, answering an OpenAI-shaped `403 forbidden`. Non-browser clients that omit `Origin` are unaffected. This check does not apply when inbound authentication is configured; a browser app that calls shunt from another origin needs `[server.auth]`. Whatever the configuration, shunt drops `Origin`, `Referer`, and `Sec-Fetch-*` before forwarding a request upstream.

### `[[server.auth.jwt]]` (optional)

An array of tables adding a second kind of inbound credential: a JWT minted by an external identity provider, which shunt **verifies** against the issuer's key set. shunt issues no token of its own for this path — no login flow, no session store, no signing secret — unless you opt an entry into the [workload token exchange](#serverauthexchange-optional). The client is configured exactly as it is for a static token (a base URL plus a bearer), so unlike [`[server.gateway]`](#servergateway-optional) login it does not put Claude Code into gateway provider mode or cost it the client features that mode disables. See the [behavior specification](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md).

```toml
[server.auth]
tokens_env = "SHUNT_CLIENT_TOKENS"   # optional once a JWT issuer is configured

[[server.auth.jwt]]
issuer = "https://accounts.google.com"
audience = ["<client id dedicated to shunt>"]
email_domains = ["example.com"]

# Workload identity: a GitHub Actions OIDC token carries no email
[[server.auth.jwt]]
issuer = "https://token.actions.githubusercontent.com"
audience = ["https://shunt.example.com"]
require = { repository_owner_id = "1234567", repository_id = ["7654321"] }
identity_claim = "repository"
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `issuer` | required | Exact `iss` match. Must use HTTPS, except HTTP on `localhost` or `127.0.0.1`; a path is allowed |
| `audience` | required | Accepted `aud` values, as a string or an array |
| `email_domains` | `[]` | Case-insensitive domains, matched **exactly** against the part after the final `@` — never as a suffix |
| `allowed_emails` | `[]` | Case-insensitive full email addresses |
| `require` | `{}` | Table of claim name → string or array of strings. Each listed claim must be a top-level JSON **string** equal (exact, case-sensitive) to one of its values; AND across claims. For workload issuers whose tokens carry no `email` |
| `subject_prefix` | `[]` | String or array. When set, `sub` must start with one of these (case-sensitive). End each at a delimiter, such as `repo:pleaseai/` — `repo:pleaseai` also matches `pleaseai-evil`. GitHub's `sub` format varies by repository age and admin customization, so prefer `require` on id claims |
| `identity_claim` | `email` | Claim whose string value (non-empty, at most 256 bytes) becomes the caller identity. Required when the entry has no `email_domains`/`allowed_emails`. Pick a bounded claim such as `repository`, not `sub`. Identities are not prefixed with their issuer: a value equal to a static client name or another entry's identity is treated as the same caller for usage and spend, so avoid bare usernames such as `actor` |
| `algorithms` | `["RS256"]` | Accepted signing algorithms. Asymmetric only |
| `authorized_parties` | `audience` | Accepted `azp` values, checked when the claim is present |
| `clock_skew_seconds` | `0` | Tolerance applied to `exp` and `nbf` |
| `max_token_age_seconds` | `3600` | Reject when `exp - iat` exceeds this |
| `jwks_url` | discovery | Explicit JWKS endpoint, for issuers serving no discovery document |
| `exchange` | `false` | Opt this entry into the [workload token exchange](#serverauthexchange-optional). Requires `[server.auth.exchange]` |

Each entry needs `issuer`, `audience`, and at least one authorization rule: an `email_domains`/`allowed_emails` value, a `require` table naming a claim other than `aud` or `iss` (those repeat checks shunt already makes), or a `subject_prefix`. `audience` alone is not an authorization rule, because for some issuers the caller chooses their own audience — any GitHub repository can mint a token with any `aud`. An entry without an email rule must also set `identity_claim`. Every configured group must pass (email rule, `require`, `subject_prefix`). `email_verified = true` is enforced whenever the entry has an email rule, its identity claim is `email`, or `require` names `email`; other entries never read `email`. Startup also fails closed for a symmetric or unknown `algorithms` entry, and for an entry whose `issuer` equals `[server.gateway]`'s `public_url` — both verifiers read the same bearer slot, so a shared issuer would make ownership of a token depend on evaluation order.

Once at least one entry exists, `tokens_env` may resolve empty: a deployment authenticating entirely through an IdP has no static tokens to set. With neither a resolvable token list nor an entry, `[server.auth]` still fails startup.

A JWT is accepted in `Authorization: Bearer` — the slot Claude Code already sends `ANTHROPIC_AUTH_TOKEN` in — and, on the inbound Codex endpoint and its Codex-shaped model discovery only, in the optional `jwt_header` and `jwt_cookie` slots below. It is never read from the configured `header` or from `x-api-key`. On a gated route the static token is checked first, then the gateway JWT where that route accepts it, then JWT entries by `iss`. Verification pins the algorithm from config (the token header's `alg` never selects it), requires `kid`, and checks `exp`/`nbf`, `aud`, `azp`, `exp - iat`, the configured `require`/`subject_prefix` operators, the email allowlist, and `email_verified = true` whenever the entry reads `email`. The verified identity claim (the email by default) becomes the caller identity in logs and usage attribution; a value longer than 256 bytes is rejected rather than truncated. Gated routes are the ones `[server.auth]` already guards: credential-injecting `/v1/messages` and `/v1/messages/count_tokens`, `GET /v1/models`, `GET /usage`, `GET /api/oauth/usage` (off loopback only), and the inbound Codex endpoint (HTTP, WebSocket, and analytics).

Key sets are fetched lazily on first use per issuer, so an unreachable IdP does not block startup. A cached key set is trusted for at most 5 minutes; after that the next request attempts a refresh (subject to the 60-second refetch floor), and a successful refresh replaces the set, so a key the issuer withdraws stops verifying within about 5 minutes. If the refresh fails, the expired set keeps serving rather than turning an IdP outage into a total one; when discovery itself fails, the last discovered `jwks_uri` is tried instead. A config reload keeps cached keys only while an entry's `issuer` and `jwks_url` are both unchanged. An unknown `kid` triggers at most one refetch per 60-second window per key set. A token that verifies against no entry is `401`; a matching entry that has no cached key set and cannot fetch one is **`503`**, so an IdP outage is not reported as a bad credential.

shunt keeps no revocation state, so a valid token works until it expires: `max_token_age_seconds` is what bounds that, and issuers should mint minutes-scale tokens. Removing a domain or address from the allowlist does take effect on the next request.

### `[server.auth.exchange]` (optional)

Lets a workload trade a verified JWT for a short-lived token that shunt itself signs, so a client that cannot hold a fresh IdP token for the whole run (GitHub Agentic Workflows behind the AWF sidecar, for example) can keep calling the gateway. It adds `POST /v1/oauth/token` and extends the lifetime of an identity shunt already trusts; it never authorizes a caller that direct use of the same JWT would not. Absent by default, and then the route answers `404`. See the [behavior specification](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md) and the [GitHub Actions guide](/guides/github-actions-oidc/#github-agentic-workflows-gh-aw).

```toml
[server.auth.exchange]
signing_secret = "${SHUNT_EXCHANGE_SECRET}"
max_ttl_seconds = 3600

[[server.auth.jwt]]
issuer = "https://token.actions.githubusercontent.com"
audience = ["https://shunt.example.com"]
require = { repository_owner_id = "1234567" }
identity_claim = "repository"
exchange = true
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `signing_secret` | required | HS256 signing secret, at least 32 bytes. A single string, or an array for rotation — the first entry signs and every entry verifies. A `Secret`-typed field with the same syntax as [`[server.gateway.session] jwt_secret`](#servergatewaysession-optional) |
| `max_ttl_seconds` | `3600` | Lifetime of an issued token and the `expires_in` the endpoint reports. Must be greater than zero. It does not depend on the assertion's own lifetime. Keep it short: it bounds how long a token outlives the identity behind it. For gh-aw, keep it well above 300 seconds: at or below that the AWF sidecar re-exchanges as soon as it receives a token |

Only `[[server.auth.jwt]]` entries with `exchange = true` are tried on the endpoint, and the assertion is verified exactly as the same JWT would be in `Authorization: Bearer` for that entry. Startup and `shunt check` fail on: `exchange = true` without this table (the message names the entry), this table with no opted-in entry, an empty `signing_secret` list, a secret under 32 bytes (the message names its index), `max_ttl_seconds = 0`, a secret that is also a `[server.gateway]` session signing secret (the two token families must not share one), and an entry whose `issuer` is `urn:shunt:workload-exchange` (reserved).

The route is registered only when this table is present at boot, so adding it needs a restart; a reload that removes it makes the route `404`. Everything else hot-reloads.

An issued token is accepted in `Authorization: Bearer` only, on every route that accepts a `[[server.auth.jwt]]` JWT there (`/v1/messages`, `count_tokens`, model discovery, `GET /usage`, `GET /api/oauth/usage`, and the inbound Codex endpoint), as the same identity, usage, and spend principal as direct JWT use. It is never read from `x-api-key`, the `[server.auth]` `header`, `jwt_header`, or `jwt_cookie`, and it does not authenticate the admin surface, the spend Admin API, or telemetry ingest. A static token wins when both are present. shunt never forwards an issued token upstream, whatever its state.

An issued token is bound to the entry that verified the assertion: it carries a fingerprint of that entry's `issuer`, `audience`, `algorithms`, `authorized_parties`, `email_domains`, `allowed_emails`, `require`, `subject_prefix`, and `identity_claim` (not `jwks_url`, `clock_skew_seconds`, or `max_token_age_seconds`). Removing the entry, clearing `exchange = true`, editing any of those rules, or dropping every signing secret that verifies it rejects tokens already issued on the next hot reload. When the entry is the only opted-in one, also remove `[server.auth.exchange]` in the same edit: a table with no opted-in entry fails validation, and the reload keeps the previous config. A rule edit therefore cuts a running GitHub Agentic Workflows run until the AWF sidecar's next scheduled refresh. There is no per-token revocation. The endpoint is rate limited per verified identity and per failing client address; see [`[server.rate_limits]`](#serverrate_limits).

### Codex gateway OAuth: `jwt_header` and `jwt_cookie`

The Codex CLI's native `gateway_oauth` reserves `Authorization` and delivers the identity provider's access token in a cookie or a custom header. Two optional `[server.auth]` keys tell shunt where to read it; the token is verified by the same `[[server.auth.jwt]]` entries as a bearer JWT. The [Codex connection guide](/guides/connect-codex-cli/) has the end-to-end setup, including a Microsoft Entra ID example.

```toml
[server.auth]
jwt_cookie = "auth-openid"        # Codex: delivery = { kind = "cookie", name = "auth-openid" }
# jwt_header = "X-Gateway-Token"  # Codex: delivery = { kind = "header", name = "X-Gateway-Token", scheme = "Bearer" }
```

- **Validation.** Startup rejects either key without a `[[server.auth.jwt]]` entry, an empty value, and a header name that is invalid or is `authorization`, `x-api-key`, `cookie`, `x-shunt-token`, `x-shunt-admin-token`, `x-shunt-inbound-client`, a header shunt reads or rewrites on the Codex endpoint (`session-id`, `x-claude-code-session-id`, `content-type`, `content-length`, `content-encoding`, `transfer-encoding`, `host`, `origin`, `upgrade`, `connection`, `openai-beta`, `sec-websocket-*`), a header the Codex CLI sends or shunt synthesizes there (`originator`, `x-codex-routing-hint`, `thread-id`, `x-client-request-id`, `x-codex-window-id`), `[server.auth]`'s `header`, or `[server.admin]`'s `header`. A cookie name must be an RFC 6265 token and must not be the admin dashboard's `shunt_admin_session`. Both keys hot-reload.
- **Scope.** Only the inbound Codex endpoint reads them: the Responses routes (HTTP and WebSocket on `/v1/responses`, `/backend-api/codex/responses`, `/responses`), `/alpha/search`, the analytics sink, and the Codex-shaped model discovery responses (`GET /models`, `GET /backend-api/codex/models`, and `GET /v1/models` when `[server.codex_endpoint]` is enabled and the request carries the `client_version` query field). Discovery still accepts every credential it accepted before and still answers the empty Codex catalog `{"models":[]}`. `/v1/messages`, `/usage`, and the Anthropic-shaped `/v1/models` (no `client_version`, or the Codex endpoint disabled) accept a JWT only in `Authorization: Bearer`.
- **Slot order.** Static token, then `Authorization: Bearer` JWT, then `jwt_header` (the raw JWT or `Bearer <jwt>`, scheme in any case), then `jwt_cookie`. The first slot that verifies wins, so a ChatGPT token in `Authorization` falls through to the cookie. A slot is examined only when the scan reaches it; a configured header or cookie name that appears more than once rejects the request unless an earlier slot already authenticated it. A missing or invalid credential is `401` and an issuer whose keys cannot be fetched is `503`, both in the OpenAI error shape on this endpoint.
- **Origin rule.** The cookie is consulted only when the request has no `Origin` header, or exactly one that matches the request's scheme, `Host`, and effective port. The scheme is the first `X-Forwarded-Proto` value (`http` or `https`), else `http`, because shunt itself listens on plain HTTP; behind a TLS-terminating proxy, have it send `X-Forwarded-Proto`. A cross-origin (including cross-scheme), `null`, unparseable, or repeated `Origin`, or an `Origin` on a request with no `Host` or an unrecognised `X-Forwarded-Proto`, disables the cookie slot; the header slot is unaffected. Because a browser attaches cookies it holds for the gateway's domain, do not point `jwt_cookie` at one, such as the cookie of an SSO proxy in front of shunt (for example Cloudflare Access `CF_Authorization`).
- **Forwarding.** The configured header and every `cookie` header are stripped before any upstream request, for the pool and for routed providers alike.
- **WebSocket.** The handshake credential is verified again on every turn, so an expired IdP token fails the next turn with a `401` error frame, and Codex reconnects with a refreshed token.
- **Size.** An Entra access token is large. It counts toward [`[server.limits]`](#serverlimits) `max_request_header_bytes` when that is set, and reverse proxies commonly cap a single cookie near 4 KB; prefer header delivery if either bites.

## `[server.admin]` (optional)

Presence of this table enables the admin web surface for browser account provisioning and account-pool health ([details](/guides/admin-remote-provisioning/)). When the table is absent, none of the `/admin*` routes are registered. The same credential also authenticates the [`[server.spend]`](#serverspend-optional) spend-limit API.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `header` | `x-shunt-admin-token` | Header carrying the admin credential for API/curl calls. `x-api-key` is accepted alongside it on the admin and spend-limit routers |
| `tokens_env` | `SHUNT_ADMIN_TOKENS` | Env var holding comma-separated `name:token` pairs. These are the **write** tier |
| `tokens_file` | _(unset)_ | Path to a file holding `name:token` pairs (one per line, or comma-separated), used when `tokens_env` is unset/empty. Also the **write** tier |
| `session_ttl_secs` | `3600` | Browser session lifetime after login, in seconds |
| `pending_ttl_secs` | `600` | Time allowed to finish a started provisioning flow, in seconds |
| `hide_observed` | `false` | When `true`, shunt does not read host CLI/app logins at all. `GET /admin/api/observed` still requires admin auth but returns an empty list, and the dashboard's **Accounts and usage** table lists managed pool accounts only. Hot-applies on config reload; an already-open dashboard follows it after a page refresh |

Admin tokens can come from the environment or a file. The named environment variable must contain one or more credentials, for example `SHUNT_ADMIN_TOKENS="ops:<token>"`. Alternatively, set `tokens_file` to a path (`~` is expanded) and put the pairs there — this is what [`shunt dashboard setup`](/reference/cli/#shunt-dashboard-setup) writes to `~/.shunt/admin-token`, so no secret has to live in the launch environment. When both are set, a non-empty `tokens_env` wins.

As with `[server.auth]` above, `tokens_env`'s and `tokens_file`'s own values can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)).

Admin credentials are separate credentials from the client tokens configured under `[server.auth]`; do not reuse one credential for both surfaces. An admin credential authenticates only the `/admin*` and spend-limit routes — never an inference route, where `x-api-key` is the caller's own Anthropic credential slot. Whatever these routers accept in a slot is also stripped from that slot before any upstream request, so an admin credential is never relayed to a provider.

### `[[server.admin.write_keys]]` / `[[server.admin.read_keys]]` (optional)

Two arrays of per-credential keys, each entry a `{ id, key }` table. The `id` is safe to log and is what the spend-limit audit trail records as `admin-key:<id>`; a `tokens_env`/`tokens_file` pair is recorded as `admin-token:<name>` instead.

```toml
[[server.admin.write_keys]]
id = "terraform"
key = "${SHUNT_ADMIN_KEY_TERRAFORM}"

[[server.admin.read_keys]]
id = "reporting"
key = "${file:/run/secrets/shunt-reporting-key}"
```

| Array | Access | Meaning |
| :-- | :-- | :-- |
| `write_keys` | `write` | Full access: `write` implies `read`. The same tier as `tokens_env`/`tokens_file` |
| `read_keys` | `read` | Passes every `GET` on the admin surface and the spend-limit API; refused with `403 permission_error` on every mutation. It signs in to the dashboard as a read-only session: `POST /admin/login` accepts it, the session records the `read` tier, and every mutation behind that cookie is still refused with `403` |

A credential's privilege is the maximum over every set it matches, so the order the sets are scanned in cannot change it. Each `id` must be non-blank and each key at least 32 characters; ids **and** key values must each be unique across all three credential sets (`tokens_env`/`tokens_file`, `write_keys`, `read_keys`), and a collision names the colliding ids without logging a key value. A legacy `tokens_env` token shorter than 32 characters warns rather than failing, because those tokens predate the rule.

Each `key` is a redacting secret (see [Secret references](#secret-references)) and is the one field where a literal **fails config load** instead of warning: supply it with `${VAR}`, `${file:/abs/path}`, or a `SHUNT_*` environment override.

Startup fails closed if `[server.admin]` is present but all three credential sources are empty (unset/empty/malformed `tokens_env`, an unreadable `tokens_file`, and no array entries). An array-only deployment, with `tokens_env` unset, boots.

### `[server.admin.oidc]` (optional)

Presence of this subtable adds an OIDC/SSO button to the admin browser login page. Admin tokens remain mandatory for API/curl access and as the token-form fallback. The allowlist is matched case-insensitively.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `public_url` | required | Externally reachable bare HTTPS origin for the admin surface; loopback HTTP is allowed. The redirect URI is `{public_url}/admin/oidc/callback` |
| `issuer` | required | OIDC discovery issuer. Must use HTTPS, except HTTP on `localhost` or `127.0.0.1`; a path is allowed |
| `client_id` | required | OIDC client id |
| `client_secret_env` | `SHUNT_ADMIN_OIDC_SECRET` | Env var holding the non-empty client secret |
| `allowed_domains` | `[]` | Case-insensitive email domains allowed to administer shunt |
| `allowed_emails` | `[]` | Case-insensitive full email addresses allowed to administer shunt |
| `scopes` | `openid email profile` | Scopes sent to the authorization endpoint |
| `authorization_endpoint` | discovery | Advanced authorization URL override; HTTPS, or HTTP on `localhost`/`127.0.0.1` only |
| `token_endpoint` | discovery | Advanced token URL override; HTTPS, or HTTP on `localhost`/`127.0.0.1` only |
| `userinfo_endpoint` | discovery | Advanced OIDC UserInfo URL override; HTTPS, or HTTP on `localhost`/`127.0.0.1` only |

At least one non-empty `allowed_domains` or `allowed_emails` entry is mandatory. Startup also fails closed for an invalid `public_url`, empty issuer/client id, or missing client secret. shunt accepts only a non-empty UserInfo email with `email_verified = true`. The browser flow uses PKCE and a `pending_ttl_secs`-bound, single-use state; callback/token/UserInfo failures produce generic browser messages without echoing provider input. The callback re-checks the current hot-reloaded allowlist before minting the same HttpOnly admin session cookie as token login, then redirects to the fixed `/admin` target.

`client_secret_env`'s own value can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)).

For GitHub, SAML, or another non-OIDC provider, use an OIDC broker such as Dex; direct provider-specific OAuth2 integrations are out of scope.

## `[server.spend]` (optional)

Presence of this table registers the spend-limit Admin API under `/v1/organizations/spend_limits` and turns on spend metering and enforcement for `/v1/messages` and the [inbound Codex endpoint](#servercodex_endpoint-optional). It is a top-level section holding **policy only** — no key material: the routes authenticate with the [`[server.admin]`](#serveradmin-optional) credential, so enabling spend limits does not require the gateway login surface. `[server.spend]` without `[server.admin]` fails configuration validation.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `blocked_message` | unset | Appended after an em dash to the `429` refusal messages (`spend limit reached`, `spend limit unavailable`) |
| `audit_retention_days` | `365` | Accepted for the later audit retention sweep |
| `spend_retention_months` | `13` | Calendar months of meter counters kept in the counters file; a window still open is never pruned |
| `identity_retention_days` | `90` | Accepted for the later identity retention sweep |
| `group_limit_mode` | `min` | `min` or `max`; accepted for later group-limit resolution |
| `state_path` | `~/.shunt/gateway-spend.json` | Versioned JSON file containing caps and audit records; `""` selects memory-only storage. With [`[store]`](#store-optional) set, it is only an import source for caps and audit records. The meter's counters live in a sibling file, `<stem>.counters.json` (default `~/.shunt/gateway-spend.counters.json`), flushed every 10 seconds and at shutdown, with or without `[store]` |

Send the admin credential in the configured `[server.admin] header` or in `x-api-key`; a `read_keys` credential can use `GET` only. The state file is replaced atomically with private permissions after each mutation. When no home directory resolves, the default is memory-only. Enforcement and metering read the live configuration, so a reload that removes the table stops them at once and one that adds it starts them. The spend-limit Admin API routes and persistence are fixed at boot: adding or removing the table does not register or drop the routes, and changing the state path does not move the store; a reload logs a warning for both until restart.

### `[server.spend.pricing]` (optional)

States what a request costs. Omitting the table means the built-in list prices at multiplier 1. The meter prices each metered `/v1/messages` response, and each completed inbound Codex turn, through this table, on the upstream model that served it; a model it cannot price is charged `$5 / $25 / $0.50 / $6.25` per million input / output / cache-read / cache-write tokens (times `multiplier`) with one warning per model id for the first 256 distinct ids, then a single warning that further ids are no longer reported.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `multiplier` | `1` | Scales every resolved rate, list price and override alike. Models a discount: at least `0.000001` and at most `1` |

Each `[[server.spend.pricing.overrides]]` row replaces the list price for one model on one upstream:

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `upstream` | yes | Must name a configured upstream or a [`[decision_models]`](#decision_modelsname-optional) entry |
| `model` | yes | Client or upstream model id, matched case-insensitively |
| `input`, `output`, `cache_read`, `cache_write` | yes | USD per million tokens, each at least `0.001` and at most `18,446,744,073` |

Rates are stored as whole femto-USD (1e-15 USD) per token. The two floors are set so their product is exactly 1 femto-USD per token, the smallest nonzero rate the meter can carry, so every accepted rate and multiplier together price at least 1 femto-USD per token. A value below its floor is rejected because, combined with a small enough value on the other side, it would round down to `0` and price requests at nothing while looking like a valid discount.

```toml
[server.spend.pricing]
multiplier = 0.85

[[server.spend.pricing.overrides]]
upstream = "bedrock-eu"
model = "claude-sonnet-4-6"
input = 3.30
output = 16.50
cache_read = 0.33
cache_write = 4.125
```

An out-of-range multiplier, a missing or out-of-range rate, a blank `upstream`, an `upstream` naming neither a configured upstream nor a `[decision_models]` entry, and two rows pricing the same model on one upstream all fail validation at boot. Two rows collide when they name the same model, not merely the same string: `claude-sonnet-4-6` and `claude-sonnet-4-6-20260217` are one model. A `model` that is neither a built-in nor a model any `[[models]]`, `[[routes]]`, or `[[route_prefixes]]` entry can request **on that row's own `upstream`** logs a warning instead: the check is per upstream and covers prefix routes, matched case-insensitively even though routing itself is case-sensitive, except that a prefix shadowed by an earlier prefix routed elsewhere, one that is a case-exact prefix of it, does not count because routing takes the first match (a row matches the request model case-insensitively, so any spelling of its model that routes there makes it reachable, and the client picks the spelling), so a model mapped only as another upstream's `upstream_model` still warns, while one served by a `[[route_prefixes]]` entry on the row's upstream does not. A `[models.router]` id is requestable on the upstreams its targets and judges resolve to — a judge call is priced under the router's id too — while a `noop` router calls no upstream of its own; a `[models.subagents]` overlay on the same entry adds the upstreams its targets and judges resolve to, since its calls are priced under the parent id. A row for the id on any other upstream warns. A row on `server.default_provider` never warns, because routing sends everything no route or prefix claimed to that provider. The same holds for a row on the inbound Codex endpoint's provider, and for a row on a `[[server.codex_endpoint.routes]]` entry's provider that names the route's model or upstream model. The built-in catalog has no GPT or Codex prices, so a Codex-endpoint model bills at the unknown-model rate until you add an override row for it.

Model ids are normalized before matching: Claude Code's `[1m]` context-window hint, a Bedrock region prefix and `anthropic.` namespace, a Bedrock `-v<major>:<minor>` version suffix, a dated snapshot suffix (`-20260217`, `@20251101`), and the OpenRouter / Vercel AI Gateway form — the `anthropic/` namespace is stripped and the dotted version hyphenated, so `anthropic/claude-opus-4.8` prices as `claude-opus-4-8`, while a floating alias such as `~anthropic/claude-sonnet-latest` names no version and stays unpriceable.

Rates are matched most-specific-first for one upstream: an override matching the upstream model id, then one matching the client model id, then one naming the same built-in by a different id (a dated snapshot, a Bedrock id), then the built-in list price of the upstream model (never of the client model, so a built-in client id remapped to a non-Anthropic upstream model is not billed at Anthropic rates), then nothing — an unpriceable request. Server-side web search is priced per request (`$0.01`), so only the multiplier applies. All amounts are USD **estimates** computed from reported token counts against published list prices; they will not reconcile to the cent with a provider invoice.

#### Price a decision call

A [decision model](#decision_modelsname-optional) is priced under its own name: set
`upstream` to that name and `model` to the entry's `model` (the router's id also
matches).

```toml
[[server.spend.pricing.overrides]]
upstream = "decide"
model = "inception/mercury-decide:free"
input = 0.10
output = 0.40
cache_read = 0.10
cache_write = 0.10
```

Without a row, a `model` in the built-in price table is billed at its list price, and any
other at the unknown-model rate above. A reply that reports no `usage` is billed by an
estimate from its size, which usually bills too little. The charge goes to the caller whose
turn was judged, also when a passthrough route serves the turn. Only a `2xx` reply is
billed. A row for a decision model warns when no router asks that model, or when `model`
matches neither id.

### `[server.spend.enforcement]` (optional)

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `fail_closed_on_error` | `false` | When the meter cannot be trusted for a principal (a counter record that failed to restore, until its windows elapse): `false` forwards the request and logs a warning; `true` refuses it with `429` `spend limit unavailable` when the principal has a cap (an uncapped principal is forwarded) |

Enforcement applies to `POST /v1/messages` (never `count_tokens`). The principal is the static `[server.auth]` token name, the verified JWT identity (`identity_claim`, the email by default), or the gateway-login email, matched verbatim against a `user` cap's `user_id`; a credential-injecting request with no identity shares `shunt:anonymous`, and a chain made only of passthrough or `type = "noop"` routes is neither enforced nor metered. The cap for each UTC period (daily, Monday-week, month) is the principal's `user` row, else the `organization` row (a per-seat default, not a shared pool), else unlimited; a `user` row with `amount: null` is an explicit unlimited. The check is a pre-check with no reservation, so in-flight requests can overshoot. A principal at a cap gets `429 billing_error` (`spend limit reached (<period>; resets YYYY-MM-DD 00:00 UTC)`) with `retry-after` and `x-should-retry: false`, and on a capped principal's metered response (a passthrough- or `noop`-only chain keeps the upstream headers) every upstream `anthropic-ratelimit-*` header is stripped on every status, while shunt writes the principal's own `anthropic-ratelimit-unified-*` headers only on a `2xx` and on the two spend refusals — the over-cap `429` and the fail-closed `429 spend limit unavailable`, which carries `anthropic-ratelimit-unified-overage-disabled-reason: fetch_error` (none on other errors or on a fail-open forward). `/audit`, audit and identity retention sweeps, and group scopes are not implemented. See [Gateway spend limits](https://github.com/pleaseai/shunt/blob/main/docs/gateway-spend-limits.md) for the full behavior.

The inbound Codex endpoint (`[server.codex_endpoint]`) is checked and metered against the same caps and counters, so one cap bounds a principal's spend across both surfaces. Every turn is checked before any upstream call, over HTTP and over the Responses WebSocket; the principal is the static token name, the verified JWT identity (`identity_claim`, the email by default), or `shunt:anonymous` without `[server.auth]`. An over-cap turn gets `429` with `error.type` and `error.code` `usage_limit_reached`, `resets_at` (epoch seconds, the reached cap that resets last), `retry-after`, `x-should-retry: false`, and `x-codex-promo-message` carrying `blocked_message` when it is plain ASCII. `fail_closed_on_error` refuses a capped principal with the same type and no `resets_at` or `retry-after`. Completed turns are billed from the Responses `usage`: cached input tokens at the `cache_read` rate, the rest of the input at the `input` rate, reasoning inside the output. A turn that ends without reported usage is billed an estimated-input floor plus the output delivered. See [Inbound Codex endpoint](/guides/inbound-codex-endpoint/#spend-limits) for the client-facing behavior.

## `[server.gateway]` (optional)

Presence of this table enables the [OAuth device-flow gateway login](/guides/gateway-login/) used by Claude Code's managed `forceLoginMethod: "gateway"`. When absent, shunt does not register `/.well-known/oauth-authorization-server`, `/oauth/device_authorization`, `/oauth/token`, `/device`, `/device/authorize`, `/device/callback`, `/managed/settings`, or the `POST /v1/metrics`, `POST /v1/logs`, and `POST /v1/traces` telemetry-ingest routes.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `public_url` | required | Externally reachable HTTPS origin used as the JWT issuer and base for advertised OAuth endpoints; `http` is accepted only for loopback |
| `jwt_secret_env` | `SHUNT_GATEWAY_JWT_SECRET` | Env var holding the HS256 signing secret (at least 32 bytes). **Deprecated**, still fully supported — superseded by [`session.jwt_secret`](#servergatewaysession-optional) |
| `users_env` | `SHUNT_GATEWAY_USERS` | Env var holding comma-separated `email:secret` approval users; optional when `[server.gateway.oidc]` is configured |
| `token_ttl_seconds` | `3600` | Access-token lifetime; returned as `expires_in`. **Deprecated**, still fully supported — superseded by [`session.ttl_hours`](#servergatewaysession-optional), except that this key remains the only way to express a sub-hour lifetime |
| `trust_forwarded_for` | `false` | Trust `X-Forwarded-For`/`X-Real-IP` as the `/device` rate-limit identity; enable only behind a trusted proxy that replaces client-supplied values |
| `state_path` | `~/.shunt/gateway-sessions.json` | File persisting refresh sessions across restarts; tokens are stored as SHA-256 hashes and written atomically with owner-only permissions (0600 on Unix). Set `""` for memory-only sessions (also the fallback when no home directory resolves). With [`[store]`](#store-optional) set, it is only an import source |

Startup fails closed when the URL is not a bare HTTPS origin (`http` is allowed only on loopback), the TTL is zero, the secret is missing or shorter than 32 bytes, or neither a valid static-user list nor a valid external IdP is configured. Static-user secrets may contain `:` because only the first colon separates the email and secret. Changes to the environment-backed secrets, users, and IdP configuration hot-apply on config reload; adding or removing the gateway table requires a restart because the route tree is fixed at boot.

`jwt_secret_env`'s and `users_env`'s own values can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)).

Setting both a deprecated key and its `[server.gateway.session]` replacement fails startup, per key: `jwt_secret_env` together with `session.jwt_secret` is an error, and `token_ttl_seconds` together with `session.ttl_hours` is an error; mixing across the two pairs (e.g. `token_ttl_seconds` alongside `session.jwt_secret`) is fine. shunt logs one deprecation warning whenever a deprecated key is explicitly set — whether in the config file or through a `SHUNT_*` environment override — and stays silent only when the key itself is never configured and its default applies; a config that never sets `jwt_secret_env` and simply relies on the `SHUNT_GATEWAY_JWT_SECRET` env var holding the secret still doesn't warn, since that variable holds the secret's value, not the deprecated key being set. Where only one side of a pair is set, `session.*` wins if present, else the deprecated key, else the default.

### `[server.gateway.session]` (optional)

Mirrors the upstream Claude apps gateway `session:` block:

```toml
[server.gateway.session]
jwt_secret = "${SHUNT_GATEWAY_JWT_SECRET}"
ttl_hours = 1
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `jwt_secret` | required when this table is present | HS256 signing secret, at least 32 bytes of entropy (e.g. `openssl rand -base64 32`). A single string, or an array for rotation — index 0 signs new tokens and every entry verifies |
| `ttl_hours` | `1` | Access-token lifetime, in whole hours |

`jwt_secret` is a `Secret`-typed field: its value supports `${VAR}` / `${file:/abs/path}` like any other config string (see [Secret references](#secret-references)) and is redacted in diagnostic output. To rotate without invalidating live sessions, prepend the new secret to the array, wait `ttl_hours` for outstanding access tokens to expire, then drop the old entry:

```toml
[server.gateway.session]
jwt_secret = ["new-secret-value", "old-secret-value"]
```

### `[server.gateway.oidc]` (optional)

Presence of this subtable replaces or supplements the password approval form with an OIDC provider such as Google. An allowlist is always required and is matched case-insensitively.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `issuer` | required | OIDC discovery issuer. Must use HTTPS, except HTTP on `localhost` or `127.0.0.1`; a path is allowed |
| `client_id` | required | OIDC client id |
| `client_secret_env` | `SHUNT_GATEWAY_OIDC_SECRET` | Env var holding the non-empty client secret |
| `allowed_domains` | `[]` | Case-insensitive email domains allowed to approve a device |
| `allowed_emails` | `[]` | Case-insensitive full email addresses allowed to approve a device |
| `scopes` | `openid email profile` | Scopes sent to the authorization endpoint; custom values must include `openid` and `email` |
| `authorization_endpoint` | discovery | Advanced authorization URL override; HTTPS, or HTTP on `localhost`/`127.0.0.1` only |
| `token_endpoint` | discovery | Advanced token URL override; HTTPS, or HTTP on `localhost`/`127.0.0.1` only |
| `userinfo_endpoint` | discovery | Advanced OIDC UserInfo URL override; HTTPS, or HTTP on `localhost`/`127.0.0.1` only |

At least one non-empty `allowed_domains` or `allowed_emails` entry is mandatory. shunt accepts only a non-empty UserInfo email with `email_verified = true`. The browser flow uses a single-use ten-minute state and PKCE, and callback/token/UserInfo failures produce generic browser messages without echoing provider input. The redirect URI registered at the provider is `{public_url}/device/callback`. For GitHub, SAML, or another non-OIDC provider, use an OIDC broker such as Dex; direct provider-specific OAuth2 integrations are out of scope.

`client_secret_env`'s own value can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)).

The issued bearer gates `/v1/models` and `/v1/messages`/`/v1/messages/count_tokens` requests whenever the selected provider injects a server-side credential; passthrough providers remain open. If `[server.auth]` is also present, either credential grants access. Refresh sessions persist across restarts by default: `state_path` (tokens hashed at rest) is restored at boot, so users keep silently refreshing. The file must not be shared between concurrent shunt processes. With `state_path = ""`, sessions are memory-only — a config reload preserves them, but restarting shunt invalidates them and users sign in again once their access JWT expires. Device grants and rate-limit counters are always memory-only; a restart mid-login only costs that attempt. Expired grants and idle rate-limit identities are swept opportunistically. Device grants and rate-limit identities are each capped at 4,096 entries. Used refresh-token tombstones are retained for 30 days and capped at 64 per family; active refresh tokens idle for 30 days expire.

### `[[server.gateway.policies]]` (optional)

Presence of `[server.gateway]` registers authenticated `GET /managed/settings`; an ordered, non-empty policy list supplies its managed document. Each policy has an optional `[server.gateway.policies.match]` table and a required open-schema `[server.gateway.policies.cli]` object. `match` omitted, `match = {}`, or no `emails` means catch-all; an explicit empty `emails` list or blank entry fails startup.

All catch-all policies merge in order, then the first exact, case-insensitive email match merges on top (`match.emails` entries and the signed-in email are both lowercased before comparison). Objects merge recursively; arrays replace except keys containing `deny`, whose arrays union without duplicates. Known keys are validated at startup and hot reload: `availableModels`, when present, must be an array containing only strings, and `env`, when present, must be a table containing only scalar string, number, or boolean values. Unknown keys remain open-schema, but every value must be JSON-representable; non-finite floats are rejected.

No `policies` key makes the endpoint return `404`. With policies configured but no matching user-specific or catch-all settings, it returns `200` with a telemetry-only `settings.env` when telemetry is enabled, and `settings: {}` otherwise. Responses carry `uuid`, `checksum`, and a quoted `ETag` containing the checksum; matching `If-None-Match` returns `304`.

If the resolved `cli.availableModels` is an array of strings, gateway-JWT requests to `/v1/messages` and `/v1/messages/count_tokens` are rejected with `400 invalid_request_error` when their top-level `model`, after stripping one trailing Claude Code context-window hint (`[1m]` or `[1M]`), is absent from the list. Static `[server.auth]` credentials remain unrestricted because they do not identify a gateway policy user.

### `[server.gateway.desktop_bootstrap]` (optional)

Serves `GET /user/bootstrap`, the configuration endpoint Claude Desktop's [bootstrap sign-in](/guides/connect-claude-desktop/) fetches after the device-code login. Without this table the route returns `404`.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `template` | required | Path to a JSON file whose top level is an object. Must exist and parse at config load and `shunt check`; read on every request, so edits apply without a restart. A relative path resolves against shunt's working directory, not the config file |

The file is a path only, not a URL. The response is the template unchanged, except that `${user.email}`, `${user.sub}`, and `${user.name}` inside string values become the signed-in user's values (unknown `${...}` tokens and object keys are left as-is). A user is entitled when `[[server.gateway.policies]]` is absent, when a policy's `match.emails` lists them, or when a catch-all policy exists; other users get `403`.

```toml
[server.gateway.desktop_bootstrap]
template = "/etc/shunt/claude-desktop-bootstrap.json"
```

### `[server.gateway.telemetry]` (optional)

`forward_to` is an array of destinations, each with a required base OTLP/HTTP `url`, an optional string `headers` map, and per-signal opt-in booleans.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `url` | required | Base OTLP/HTTP endpoint: scheme, host, and optional path, `http(s)` only. A query string, fragment, or embedded userinfo is rejected at startup. shunt trims a trailing `/` and appends `/v1/metrics`, `/v1/logs`, or `/v1/traces` |
| `headers` | none | Extra request headers applied to every relay to this destination; a configured key replaces the forwarded value rather than duplicating the header. Names and values are validated at startup. Each header value is a redacting secret and renders as `[redacted]` in diagnostic output; see [Secret references](#secret-references) |
| `metrics` | `true` | Relay `POST /v1/metrics` to this destination |
| `logs` | `false` | Relay `POST /v1/logs` to this destination |
| `traces` | `false` | Relay `POST /v1/traces` to this destination |

A list with at least one opted-in signal injects six values into managed `settings.env`: `CLAUDE_CODE_ENABLE_TELEMETRY=1`, each of `OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER`, and `OTEL_TRACES_EXPORTER` set to `otlp` when some destination opts in to that signal and `none` otherwise, `OTEL_EXPORTER_OTLP_ENDPOINT` set to `public_url`, and `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`. A signal the gateway would only discard is disabled on the client instead of uploaded; when no destination opts in to any signal, nothing is injected. Policy env values win on conflicts.

The same list also drives inbound ingest: the `POST /v1/metrics`, `POST /v1/logs`, and `POST /v1/traces` routes — registered whenever `[server.gateway]` is present — accept the OTLP payloads those clients export and relay them verbatim to every destination that opted in to the signal; a signal with no opted-in destination is accepted and discarded. At most 64 relays run in flight at once; beyond that a payload is shed rather than queued, so a saturated gateway never adds client-visible latency. Logs and traces default off because Claude Code log records and spans can carry command lines, prompts, and file paths. See the [gateway login guide](/guides/gateway-login/#telemetry-ingest).

```toml
[[server.gateway.policies]]
[server.gateway.policies.match]
emails = ["alice@example.com"]
[server.gateway.policies.cli]
availableModels = ["claude-opus-4-8"]
[server.gateway.policies.cli.env]
DISABLE_UPDATES = "1"

[server.gateway.telemetry]
[[server.gateway.telemetry.forward_to]]
url = "https://collector.example.com"
logs = true
headers = { "x-api-key" = "..." }
```

By default, `/device` ignores forwarding headers and rate-limits the socket peer. Set `trust_forwarded_for = true` only when shunt is reachable exclusively through a trusted reverse proxy that removes client-provided forwarding headers before setting its own value. Do not enable it on a directly exposed gateway.

## `[server.codex_endpoint]` (optional)

Presence of this table enables an inbound OpenAI Responses passthrough so the **Codex CLI** can point its `base_url` at shunt and be load-balanced across a ChatGPT/Codex OAuth account pool ([details](/guides/inbound-codex-endpoint/)). When the table is absent, none of those routes are registered.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `provider` | `codex` | Configured upstream name to serve inbound requests whose `model` matches no route; must use `auth = "chatgpt_oauth"` |
| `routes` | `[]` | Opt-in per-model routing (see below) |

Registers `POST` and `GET` (WebSocket upgrade) on each of `/backend-api/codex/responses`, `/responses`, and `/v1/responses` — all served by the named provider's account pool. When `[server.auth]` is configured they require a valid client token (like the other injected-credential routes); with no `[server.auth]` they are **open** to anyone who can reach them while still injecting the operator's Codex credential, so gate them on anything beyond loopback. Unlike `/v1/messages`, the request is not translated to or from Anthropic Messages; it is relayed to and from the upstream verbatim.

### `[[server.codex_endpoint.routes]]` (optional)

Each entry sends one model to a different Responses-compatible upstream, instead of the fixed `provider` above.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `model` | *(required)* | Public model id the Codex client sends in the Responses body. Matched **exactly** and **case-sensitively** — no prefix match, no `[1m]` stripping, and no charset restriction, so vendor slugs like `MiniMax-M3`, `openai/gpt-5.6-sol`, and `~openai/gpt-latest` route as written |
| `provider` | *(required)* | Configured provider that serves this model; must be `kind = "responses"` and must not use a credential-free auth mode (`passthrough` or `none`) |
| `upstream_model` | `model` | Model id sent upstream. When it differs from `model`, shunt rewrites the body's top-level `model` and leaves every other field intact |

Validation rejects a route to an unknown provider, to a non-`responses` provider, to a provider whose auth mode carries no credential (`passthrough` or `none`), and rejects duplicate `model` entries or blank fields. Routes are read from the live config snapshot, so adding, editing, or removing one takes effect on **reload**; only toggling the `[server.codex_endpoint]` table itself needs a restart. A routed request to a non-ChatGPT provider starts from a fresh header allowlist: only `content-type` (defaulted to `application/json`) and `accept` come from the client; shunt adds the resolved credential, the flavor-gated `OpenAI-Beta`, the Grok-CLI identity header set for an `xai_oauth` route, and, for an `api_key` route whose host is exactly `api.openai.com` and whose resolved conversation id is nonempty, regenerated `session-id`, `thread-id`, `x-client-request-id`, and `x-codex-window-id` headers. Caller-supplied credential, Codex identity, session, and `x-codex-*` headers remain stripped; xAI and other third-party OpenAI-compatible hosts receive no affinity headers, and the API-key path does not synthesize `accept: text/event-stream`. The request uses an identity-encoded body and one credential with no failover. For an `xai_oauth` route, that credential is the first account in pool selection order whose login loads when the xAI pool is non-empty (the provider's `account`/`accounts` scope, `priority`, `disabled`, and the admin pause all apply); when the xAI pool is empty, it is the legacy `~/.shunt/xai-auth.json`. An account whose login fails to load is cooled down and skipped, but a request that fails upstream is not retried on another account.
The same opt-in registers `GET /models` and `GET /backend-api/codex/models`, which return the valid Codex fallback `{"models":[]}` after the normal model-discovery auth gate. It also enables Codex negotiation on the shared `GET /v1/models`: when `client_version` is present in the query, that field takes precedence over Anthropic-like headers and selects the Codex empty shape. Without `client_version`, the existing Anthropic discovery response is unchanged. shunt intentionally does not synthesize incomplete Codex `ModelInfo` rows.

## `[server.usage]` (optional)

Presence of this table registers a client-facing `GET /usage` endpoint that returns a **sanitized, aggregated** view of the shared account pool's quota state, so a non-admin client can anticipate throttling without the admin surface ([endpoint details](/reference/endpoints/)). When the table is absent, the route is not registered.

The table has no keys today — presence alone opts in. It **requires [`[server.auth]`](#serverauth-optional) or [`[server.gateway]`](#servergateway-optional)**: the endpoint identifies its caller by client token or gateway login, so shunt fails startup (`UsageEndpointRequiresAuth`) if `[server.usage]` is set with neither rather than serve pool telemetry unauthenticated.

`GET /usage` authenticates either the same client token as `/v1/messages` (configured header, `x-api-key`, or `Authorization: Bearer`) or a [gateway login](/guides/gateway-login/) access token sent as `Authorization: Bearer` (what a `shunt gateway claude` session presents), and reports per-window remaining headroom (`mean(clamp(cap - utilization, 0, 1))` across non-disabled accounts that report the window, where `cap` is the account's resolved `max_utilization*` hard cap for that window and `1.0` when none applies, i.e. the fraction of the pool's combined capacity still usable before caps exclude accounts — nine exhausted accounts plus one fresh uncapped one read `0.1`, and an account at 44% under a 50% cap counts `0.06`; an account a cap already excludes from the window's requests counts zero, and a 5h or 7d cap excludes it from Fable requests too — a pool-wide aggregate, not a prediction of whether the next request will be admitted), each window's reset, and a coarse `ok`/`degraded`/`exhausted`/`capped` status. It never exposes account names, counts, priorities, `disabled` flags, thresholds, or per-account numbers — the full per-account detail stays behind the admin-only [`GET /admin/api/pool`](#serveradmin-optional). A window is `null` only when no non-disabled account reports it. Codex response `x-codex-*` headers and optional `wham/usage` polling populate the observed 5-hour and shared weekly windows; an unobserved window alone is `null`. Codex has no Fable-scoped (`7d_oi`) signal, although another provider in a mixed pool may supply the aggregate Fable window.

The response carries the pool-wide aggregate under `pool` and, under `providers`, the same sanitized aggregate computed per pooled provider, keyed by the configured provider name (the `<name>` in `[providers.<name>]` or the `name` of a `[[upstreams]]` entry — not an account identity). Mapping a model to that key is the client's job: [`GET /routes`](/reference/endpoints/) covers only models explicitly listed in `[[routes]]`, no endpoint exposes the `[[models]].upstream_model`, `[[route_prefixes]]`, or `server.default_provider` mappings, and `GET /v1/models` entries carry no provider field. On a mixed pool, `pool` blends every provider's accounts into one mean, so a client that routes to one provider should read `providers.<name>` for that provider's headroom and status. Providers whose auth mode is not pooled are omitted, and a provider's `fable` window is `null` when that provider has no Fable-scoped signal even if `pool` reports one. See the [endpoint reference](/reference/endpoints/) for the full shape.

## `[server.oauth_usage]` (optional)

Presence of this table registers `GET /api/oauth/usage` — the exact path Claude Code CLI's own native usage bars fetch — so the CLI's unmodified UI can show real pool numbers when pointed at shunt via `ANTHROPIC_BASE_URL` ([endpoint details](/reference/endpoints/), [M14 behavior specification](https://github.com/pleaseai/shunt/blob/main/docs/m14-oauth-usage-endpoint.md)). When the table is absent, the route is not registered.

The table has no keys today — presence alone opts in. Its auth model differs from `[server.usage]`: on a loopback `[server.bind]` the route is unauthenticated (the caller cannot have reached it off the operator's own machine); on a non-loopback bind it requires a **valid** credential — a configured client token or a valid gateway JWT, gated exactly as `/v1/messages` is (bare header presence is not accepted) — and shunt fails startup (`OauthUsageEndpointRequiresAuthOnNonLoopback`) unless [`[server.auth]`](#serverauth-optional) or [`[server.gateway]`](#servergateway-optional) is also configured. shunt also refuses to boot if a `claude_oauth` provider's `base_url` resolves to this gateway's own bind (`OauthUsageSelfPollLoop`) — otherwise the outbound usage poller could read back its own synthesized aggregate instead of Anthropic's real usage.

`GET /api/oauth/usage` reports only `claude_oauth`-provider accounts (never Codex/Cursor/Grok), and uses a routing-aware, priority-tiered worst case per window rather than `/usage`'s pool-wide mean headroom: within the lowest-`priority` tier of available accounts (when none are available, falling back to the non-disabled accounts reporting that window that no hard cap governing the bar excludes, meaning a 5-hour or weekly cap for the shared bars and any cap for the Fable bar, and to all of those reporting accounts only when every one is capped), it reports the *maximum* utilization — the worst case among the accounts the next request can actually route to, not a pool-wide average. **This route only helps when the CLI itself is configured to call it**, which was verified to happen only for a full interactive `claude login` session, not `claude setup-token` or a shared-gateway client token — see the design note for the full precondition evidence.

## `[server.pool]` (optional)

Quota-aware load-balancing tuning for the account pools — Claude (Anthropic) ([details](/guides/anthropic-multi-account/#tuning-selection-serverpool)) and, since issue #195, Codex/ChatGPT ([details](/guides/codex-multi-account/)). When the table is absent, selection uses the single built-in `0.98` threshold exactly as before this table existed.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `hard_threshold` | `0.98` | Safety backstop for every quota window; an account at or above it always sorts last among available accounts |
| `default_threshold` | unset | Soft default threshold for any window without a more specific value |
| `default_threshold_5h` | unset | Soft default for the 5-hour window |
| `default_threshold_7d` | unset | Soft default for the shared weekly (`7d`) window |
| `default_threshold_fable` | unset | Soft default for the fable-only weekly (`7d_oi`) window |
| `default_max_utilization` | unset | Hard cap default for any window without a more specific value; an account at or above it is excluded from selection |
| `default_max_utilization_5h` | unset | Hard cap default for the 5-hour window |
| `default_max_utilization_7d` | unset | Hard cap default for the shared weekly (`7d`) window |
| `default_max_utilization_fable` | unset | Hard cap default for the fable-only weekly (`7d_oi`) window; governs Fable-model requests only |
| `burn_rate_avoidance` | `false` | Also avoid accounts projected to exhaust a window's soft threshold before that window resets |
| `sort_by_reset` | `false` | Rank available accounts by soonest quota reset (ascending; unknown resets sort last) instead of burn-rate headroom. Toggleable at runtime from the admin dashboard or `PATCH /admin/api/pool` without editing this file — see [Pausing a pool account](/guides/pool-account-controls/). It orders failover and sessionless traffic only, and never places or moves a session binding |
| `assignment` | `spread` | How a new session is bound to an account ([session bindings](/guides/anthropic-multi-account/#session-bindings)). `spread` places it by a rendezvous hash over the healthy accounts and ignores `priority`. `soonest_weekly_reset` places it by `priority`, then by the soonest governing weekly reset, with an unknown reset last. Values are case-sensitive, and any other value is a config error |
| `usage_refresh_seconds` | disabled (`0`/absent) | Poll interval, in seconds, for Claude `GET /api/oauth/usage`, Codex `GET /wham/usage`, Antigravity `POST :retrieveUserQuotaSummary`, and pooled xAI (Grok) accounts' `GET /billing`; a positive value below 60 is clamped up to a 60-second floor |
| `state_path` | unset | File the pool's per-account quota state and session bindings are persisted to, so a restart warm-starts from the last observed utilization instead of an empty pool and keeps each session on its account. Absent disables persistence (the default). With [`[store]`](#store-optional) set, the store holds the quota and bindings, and this file is only an import source |
| `ramp_initial_concurrency` | disabled (`0`/absent) | Storm control: initial concurrent-admission allowance for an account identity that just started taking traffic. `0` or absent disables admission gating |
| `reprobe_seconds` | `900` once this table is present; `0` disables | Opportunistic-reprobe interval, in seconds, for a stale near-quota Codex/ChatGPT account; a positive value below 60 is clamped up to a 60-second floor. `0` disables re-probing; when `[server.pool]` itself is absent, re-probing is disabled regardless of this value (pre-issue-#135 behavior). Non-WebSocket outbound Responses selection and the optional inbound Codex HTTP endpoint retain re-probing; WebSocket-enabled outbound selection disables it |

For each window `X`, the effective soft threshold resolves as: account `threshold_X` → account `threshold` → `default_threshold_X` → `default_threshold` → `hard_threshold`, and is clamped at `hard_threshold`. Every threshold is a utilization fraction in `[0.0, 1.0]`; out-of-range values fail startup. Threshold and burn-rate knobs govern the two quota-aware selection families: Anthropic pools from `anthropic-ratelimit-unified-*` headers, and Codex/ChatGPT pools from `x-codex-*` 5-hour/weekly windows (Codex has no Fable-scoped `7d_oi` window, so `default_threshold_fable` is inert there). `usage_refresh_seconds` also polls imported `antigravity_oauth` accounts through Code Assist's `retrieveUserQuotaSummary` RPC. Antigravity's summary reports two shared model-family quota pools — Gemini Models and Claude + GPT Models — with provider-native 5-hour and weekly windows when the account tier exposes them. Those windows are surfaced display-only on the dashboard and do not change pool selection.

Hard caps are separate from soft thresholds. For each window `X`, the effective hard cap resolves as: account `max_utilization_X` → account `max_utilization` → `default_max_utilization_X` → `default_max_utilization` → no cap. It is not clamped to `hard_threshold`, and account caps work even when `[server.pool]` is absent; store-scanned accounts (no `[[providers.X.accounts]]` entry) get the pool defaults only. Every cap is a utilization fraction in `[0.0, 1.0]`; any other value fails startup and `shunt check`. Unlike `threshold_*` and `hard_threshold`, which only reorder accounts, an account whose observed utilization in a governing window is at or above its cap is **excluded** from selection. The 5-hour and shared weekly caps govern every request; the Fable cap governs Fable-model requests only, and only once that account's `7d_oi` utilization has been observed. A window with no observed utilization never excludes. An excluded account becomes eligible again automatically once its utilization falls below the cap: through window reset or expiry, a lower observation, or a raised cap on config reload. A cap stops new routing; it is not a precise budget, and nothing reserves usage for dispatched requests, so in-flight or concurrent requests can overshoot the cap by whatever they consume. When caps leave a pool with no selectable account, shunt returns a gateway-owned HTTP `429` `rate_limit_error` ("all selectable accounts for provider '…' are at their max_utilization cap for this request"), with `retry-after` when the earliest eligibility is known. Like an upstream `429`, it advances the [`[[upstreams]]`](#upstreams-ordered-failover) failover chain, so a later upstream (possibly pay-per-use) serves the request; only when none does does the client see the `429`. The exception is a streaming request already committed to a Codex/ChatGPT pool (HTTP `200` sent): when no later upstream serves it, the client receives a terminal SSE `error` event inside the stream, not an HTTP `429`, and no `retry-after` header. On the inbound Codex endpoint the same error comes back in the OpenAI error shape. Caps are effective on Claude OAuth pools (5h, 7d, `7d_oi`) and Codex/ChatGPT pools (5-hour and weekly windows; the Fable keys are inert there), and also apply to Kimi OAuth pools when the Kimi upstream reports utilization headers (it has not been observed to, so in practice they stay inactive there; an unobserved window never excludes). Antigravity quota does not feed caps. The admin dashboard shows a capped account as "Capped" (or "Capped (Fable)" for a Fable-only cap) and marks each configured cap on the account's usage bars and in the pool table; `GET /admin/api/pool` reports the resolved `max_utilization_5h`, `max_utilization_7d`, and `max_utilization_fable` per account (a fraction, `null` when no cap governs the window). `GET /usage` reports pool status `capped` when no account is available and at least one enabled (non-`disabled`), unpaused account is capped. Example: `max_utilization_fable = 0.5` on an account keeps Fable from using more than about 50% of that account's Fable weekly bucket while Opus still uses it.

A positive `usage_refresh_seconds` starts a background poller for the four supported OAuth usage sources: Claude's official usage API, Codex/ChatGPT's private `wham/usage` endpoint, Antigravity's private `retrieveUserQuotaSummary` RPC, and the Grok CLI proxy's private `billing` endpoint for pooled, refreshable xAI accounts (store logins and inline entries with a `credentials` file); absent or `0` disables it (the default). Only imported (refreshable) accounts are polled. A long-lived `claude setup-token` and `token_env` credentials are skipped because they do not provide the refreshable-login ownership these endpoints require. For Claude, the poller reconciles each reported window's utilization, its own reset time, and its utilization observation time; only per-window and aggregate status freshness and the reset boundary captured when a status was observed remain header-derived, including when authoritative usage contains out-of-band consumption of the same account outside shunt. For Codex, it reconciles utilization and utilization observation time while keeping reset metadata response-derived (the `x-codex-*` headers and the WebSocket `codex.rate_limits` event) and status metadata header-derived. For a reported window, a future stored reset survives, while an elapsed stored reset is cleared before fresh utilization is written; the parsed wham `reset_at` is not adopted as live reset metadata. For Antigravity, production host spellings are normalized through the existing daily-host resolver and the grouped Gemini / Claude+GPT windows are written only to the dashboard quota-bucket field; they are never folded into the generic selection quota state. For xAI, each pooled account's credit total and per-product usage (for example "Grok Build") are written the same display-only way; the Grok CLI proxy is always the target, whatever host the provider routes inference to. The private schemas are treated as observed rather than documented, so parsing is fail-soft. The interval is fixed at boot; a config reload does not start, stop, or re-tune the poller.

`state_path` persists the pool's quota state (per-window utilization and each window's own reset, independent utilization/status observation times and status reset boundaries, across every provider's accounts) to disk. It also persists the session bindings, as an optional `bindings` array in the same version-3 file. Each entry holds the provider, the SHA-256 hex hash of the session (never the raw id), the bound account, and `last_used` rounded down to the hour. The previous release reads the file and ignores the array, and restore drops expired bindings and bindings whose account is no longer configured. Without it, and without [`[store]`](#store-optional), which persists the same state itself, a restart begins with an empty pool: every account looks unseen until its first post-restart response, which disables burn-rate avoidance and leaves `GET /usage` blank until traffic re-populates the pool. The file is a best-effort cache, not a source of truth, and without `[store]` a missing, stale, or corrupt file never fails boot. With `[store]` set, the first boot imports the file once: a missing file is skipped, and a file that appears later is never imported, while a file that cannot be read, is not valid JSON, or has an unsupported version stops startup. For quota, which is re-derived from upstream responses regardless, it only costs a cold start. Session bindings are not re-derived: losing them places existing sessions again, possibly on different accounts. Writes use a private (`0600` on Unix) temp file, atomically rename it over the target, and happen on a background timer only when quota or session bindings changed; failed writes retry on the next tick. Cooldowns are not persisted (they lapse on restart), and any restored window whose reset has already passed is dropped during import, before the first selection or snapshot after restore. A reset-less utilization or status signal expires one window length after its own observation time. Version-2 files migrate through an explicit legacy path and are rewritten as version 3. An aggregate `status` without `observed_at_status` captures the earliest persisted `reset_5h`, `reset_7d`, or `reset_7d_oi` as an immutable deadline. If that reset has already passed, the expired reset, the unstamped aggregate status, and its synthesized stamp are removed during the same import. A reset beyond the plausible seven-day horizon is conservatively bounded at boot plus seven days; an aggregate with no reset starts its seven-day cap at boot. Existing v2 stamps are not reinterpreted from reset metadata, while normal import still normalizes orphan metadata, expires elapsed signals, clamps future timestamps to boot, and supplies boot time to a surviving unstamped aggregate when appropriate. Later reset-only or usage updates cannot extend the captured deadline, and the result remains equivalent after the v3 rewrite and a second restore. A version-3 reset-less status stays reset-less after reset-only updates. The path is fixed at boot; a config reload does not start, stop, or re-point persistence.

A positive `ramp_initial_concurrency` enables **storm control** on every account pool: after a failover switch, concurrent in-flight requests would otherwise all land on the freshly selected account at once. With the gate on, an identity that just started taking traffic (fresh, back from a cooldown, or idle for 60 seconds) admits at most the configured number of concurrent requests; each successful response doubles the allowance (slow start), a failover-worthy failure restarts the ramp, and a denied request spills to the next account in selection order. The last remaining candidate is always attempted regardless of the gate, so gating can defer but never fail a request that an ungated pool would have served. Note this also means a pool whose accounts all resolve to a single upstream identity is effectively ungated: its only candidate is always the last candidate, so the setting only takes effect with two or more distinct account identities.

`reprobe_seconds` is a safety net for a Codex/ChatGPT pool while out-of-band usage polling is unavailable or between polls: a rotation-representative account that is Codex/ChatGPT-family, near quota, off cooldown, and whose freshest observation is older than the interval gets promoted to the front of selection and reserved once per interval. Freshness is the newest of four logical values: the newer of utilization and 5h status observation, the newer of utilization and shared 7d status observation, the newer of utilization and Fable 7d_oi status observation, and the independent aggregate status observation. A usage-only poll updates utilization freshness but never per-window status freshness. The next live request can then refresh the quota instead of leaving the account excluded until its far-future weekly reset. Admission or credential-resolution failure cancels the reservation; the first actual HTTP dispatch commits the probe timestamp and `shunt.pool.reprobes`. Only Codex/ChatGPT accounts are eligible — Claude and Kimi use a slower cooldown recovery (`PauseSame`, up to five minutes) on a generic rejection, so an opportunistic probe there risks stalling a real request; Claude accounts have `usage_refresh_seconds` above instead. A configured poller provides early recovery only for imported, refreshable `chatgpt_oauth` accounts; without it, or for an ineligible account, an excluded outbound mark clears only at its observation-time window bound. Re-probing costs one live request's worth of upstream traffic per promotion, unlike `usage_refresh_seconds`'s out-of-band metadata poll. When WebSocket transport is enabled for a provider, the outbound Responses pool creates no reservation and suppresses re-probing; the optional inbound Codex HTTP endpoint still probes, and `shunt.pool.reprobes` for that provider counts inbound probes only.

## `[server.status]` (optional)

Observation-only background polling of provider Statuspage `summary.json` endpoints, for visibility rather than decisioning: it never feeds routing, failover, or pool/cooldown behavior. It only updates a shared store surfaced by the `shunt.upstream.status` metric and the admin dashboard's "Upstream status" strip ([`GET /admin/api/status`](/reference/endpoints/)). When the table is absent, or `sources` is empty, the poller does not start.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `refresh_seconds` | `300` | Poll interval, in seconds; a positive value below 60 is clamped up to a 60-second floor. `0` disables polling |
| `sources` | `[]` | Array of `{ provider, url }` tables, one per Statuspage `summary.json` endpoint to poll |

```toml
[server.status]
refresh_seconds = 300

[[server.status.sources]]
provider = "claude"
url = "https://status.claude.com/api/v2/summary.json"

[[server.status.sources]]
provider = "openai"
url = "https://status.openai.com/api/v2/summary.json"
```

Each `sources` entry needs a non-empty, unique `provider` label and an `http`/`https` `url` without a query, fragment, or embedded credentials. Shunt fails startup on an empty or duplicate `provider`, or an invalid URL shape. This validation is fail-closed (a bad config refuses to boot), unlike the poller's own runtime behavior below, which is deliberately fail-open into an explicit "no signal" state.

A fetch failure, non-2xx response, oversized body (capped at 1 MiB), invalid JSON, or an unrecognized `indicator` string in the response all resolve to `unknown` ("no signal") rather than `none` ("operational"): a failed poll can only ever replace a source's stored entry with `unknown`, never leave a stale "operational" value in place or report a false all-clear for a source shunt could not actually reach. Sources in the `unknown` state are also omitted from the `shunt.upstream.status` metric entirely, rather than reported as a `0` sample.

`GET /admin/api/status` (admin-authenticated) returns each configured source's most recently observed indicator, description, incidents, and observed timestamp. A configured source whose first poll has not completed is returned as `unknown`; an unconfigured or empty `[server.status]` reports an empty `sources` list, which the dashboard reads as "hide this section" rather than rendering an empty table.

Whether the poller runs at all, and its polling interval, are decided once from the boot config — exactly like `[server.pool] usage_refresh_seconds` above: if `[server.status]` is absent, empty, or `refresh_seconds` is `0` at boot, no background task is created, and a later reload that enables it does not retroactively start one. Once running, each tick re-reads the current `sources` list from the live (possibly reloaded) config, so edits to which sources are polled take effect from the next tick onward; the polling interval itself does not change on reload.

## `[[upstreams]]` (ordered failover)

`[[upstreams]]` is an ordered array of named upstreams. Declaration order is the global failover order; a model's `[models.upstream_model]` map selects which entries participate. The map's textual order does not affect routing.

```toml
[server]
default_provider = "anthropic-primary"

[[upstreams]]
name = "anthropic-primary"
provider = "anthropic"
auth = { mode = "claude_oauth", account = "primary" }

[[upstreams]]
name = "kimi-overflow"
provider = "kimi"

[[upstreams]]
name = "codex-fallback"
provider = "codex"

[[models]]
id = "claude-opus-4-8"
[models.upstream_model]
anthropic-primary = "claude-opus-4-8"
kimi-overflow = "kimi-k2"
codex-fallback = "gpt-5.2"
```

The example attempts `anthropic-primary`, `kimi-overflow`, and `codex-fallback`, in that order. An upstream omitted from the model map does not participate.

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `name` | yes | Unique non-empty upstream name. Routes, model maps, `server.default_provider`, metrics, and admin views use this name. |
| `provider` | unless `kind` + `base_url` are set | Built-in preset. Supplies `kind`, `base_url`, and default auth. Explicit fields override preset values. |
| `kind` | without a preset | `anthropic`, `responses`, `cursor`, `openai_chat`, `gemini`, `antigravity`, or `antigravity_cli`. The last four have no entry in the preset table below — the built-in `[providers.gemini]`, `[providers.antigravity]`, and `[providers.antigravity-cli]` tables are the separate legacy mechanism, not presets — so an ordered upstream on any of the four must set `kind` explicitly. `openai_chat` is the bounded, text-only Anthropic Messages → OpenAI Chat Completions adapter; it requires `auth = "api_key"` with `api_key_env` and accepts no other auth mode. Tool translation is intentionally rejected until supported. Note that the CLI provider's table is named `antigravity-cli` with a hyphen, while its `kind` value is `antigravity_cli` with an underscore. |
| `base_url` | without a preset | Upstream base URL. For `kind = "cursor"`, this is the login/token-refresh surface only; inference uses the fixed agent host `https://agentn.global.api5.cursor.sh`, overridable only with `SHUNT_CURSOR_AGENT_BASE_URL`. For `kind = "antigravity"`, this also governs credential-path project discovery (`loadCodeAssist`) when a stored credential has no cached project ID, not just inference; first-time onboarding (`onboardUser`) follows it too, except on the production default host, which has its own `daily-` control-plane host. When several Antigravity upstreams are configured, [`shunt login antigravity`](/reference/cli/#shunt-login-antigravity) runs that discovery against the one your routes select. For `kind = "antigravity_cli"` there is no upstream to address — the adapter runs a local `agy` binary and never reads this field — but a presetless upstream must still set it; any placeholder (the built-in provider uses `http://localhost`) will do. |
| `auth` | no | Auth mode string, or a mode-specific map. Defaults to the preset's auth, otherwise `passthrough`. |
| `effort`, `service_tier`, `classifier_model`, `count_tokens`, `websocket`, `tool_search`, `request_compression`, `retry` | no | Same per-upstream settings documented for legacy providers. Presets do not override `count_tokens`. `retry` is normalized for Cursor upstreams but does not apply to the Cursor streaming turn. |
| `workspace_roots`, `sandbox`, `profile_dir` | no | Same Antigravity controls documented for legacy providers, with the same defaults (`[]` and `true`). An ordered upstream needs them for the same reasons a `[providers.*]` entry does. |

Available presets:

| Preset | Kind | Base URL | Default auth |
| :-- | :-- | :-- | :-- |
| `anthropic` | `anthropic` | `https://api.anthropic.com` | `passthrough` |
| `codex` | `responses` | `https://chatgpt.com/backend-api` | `chatgpt_oauth` |
| `openai` | `responses` | `https://api.openai.com/v1` | `api_key`, env `OPENAI_API_KEY` |
| `xai` | `responses` | `https://api.x.ai/v1` | `api_key`, env `XAI_API_KEY` |
| `grok` | `responses` | `https://cli-chat-proxy.grok.com/v1` | `xai_oauth` |
| `kimi` | `anthropic` | `https://api.moonshot.ai/anthropic` | `api_key`, env `MOONSHOT_API_KEY` |
| `cursor` | `cursor` | `https://api2.cursor.sh` | `cursor_oauth` |
| `kimi-code` | `anthropic` | `https://api.kimi.com/coding` | `kimi_oauth` |
| `zhipu` | `anthropic` | `https://open.bigmodel.cn/api/anthropic` | `api_key`, env `ZHIPUAI_API_KEY` |
| `minimax-cn` | `anthropic` | `https://api.minimax.cn/anthropic` | `api_key`, env `MINIMAX_API_KEY` |
| `opencode` | `anthropic` | `https://opencode.ai/zen` | `api_key`, env `OPENCODE_API_KEY`, header `x_api_key` |
| `cheaperinference` | `anthropic` | `https://api.cheaperinference.com` | `api_key`, env `CHEAPER_INFERENCE_API_KEY` |
| `chatgpt-plan` | `responses` | `https://api.openai.com/v1` | `chatgpt_plan_oauth` |

A bare string such as `auth = "claude_oauth"` is shorthand for `auth = { mode = "claude_oauth" }`. `api_key` maps accept `env` (required unless the preset supplies it) and `header`; an omitted `header` keeps the default (`bearer`, or the `opencode` preset's `x_api_key`). `claude_oauth`, `chatgpt_oauth`, `kimi_oauth`, `xai_oauth`, and `antigravity_oauth` maps may select `account = "name"` or `accounts = [...]`, but not both. `accounts` accepts bare store-entry names and full account tables; an explicitly empty `accounts = []` is rejected, while omitting both scope fields scans the whole store. If the ChatGPT store is empty, `chatgpt_oauth` retains its `~/.codex/auth.json` fallback; if the Antigravity store is empty and nothing is configured, `antigravity_oauth` falls back to `~/.shunt/antigravity-auth.json`; if the xAI store is empty and nothing is configured, `xai_oauth` falls back to `~/.shunt/xai-auth.json`. `passthrough` and `cursor_oauth` maps take only `mode`; unknown mode-specific keys are errors.

Do not combine `[[upstreams]]` with `[providers.*]` in the config file: startup fails when both file-layer declaration forms are present. Environment variables may override individual fields by normalized upstream/provider name under either form, using `SHUNT_PROVIDERS__<name>__<field>`. Declare the ordered `[[upstreams]]` array in the config file rather than trying to synthesize the whole array with one environment variable. Legacy `[providers.<name>]` remains supported and is normalized to implicit name-sorted upstreams. Because that form has no declared failover order, it supports only zero- or one-entry model maps; use `[[upstreams]]` before adding multiple entries to a model map.

### Failover behavior

For a multi-entry model map, shunt filters the declared upstream sequence to the names in the map. It advances after an upstream status `429`, `401`, `403`, `404`, or any `5xx`, and after a failure before upstream response headers arrive. Gateway-local errors that do not represent an upstream attempt, such as auth misconfiguration or adapter-owned validation/header construction errors, return immediately so failover does not mask the configuration problem. There is no failover after `2xx` headers have been returned, including a later streaming-body failure. The Responses adapter's streaming paths commit the response before any upstream byte; a chain of `Anthropic`/`Responses` elements without the websocket transport then runs its failover inside the committed stream — pre-header transport failures and advance-status errors retry the next upstream before the synthetic start goes out — while a route that cannot advance (a terminal non-2xx, or a non-SSE success body from an Anthropic-kind winner) surfaces the failure as one terminal SSE `error` event on the committed stream. The winner's relay ends at the terminal frame (`message_stop`, or a relayed `error` frame): a streaming-body failure before it becomes one terminal `error` event, one after it surfaces nowhere, and the still-open upstream drains detached under a bounded budget, so the client's stream completes at the turn — an appended `error` event to a completed response would corrupt it. A TTFB timeout is never advanced: the configured timeout is an answer, surfacing as a terminal `504 timeout_error` event. On that committed path the response carries `content-type`, `x-gateway-model`, and — when a `[models.router]` entry routed the request or a `[models.subagents]` overlay diverted it — the router pair `x-gateway-routed-model`/`x-gateway-route-source`, decided before the first attempt and so independent of which upstream wins: the winner-dependent headers `x-gateway-upstream` and `x-gateway-upstream-model` are omitted — the winner is unknown when the headers go out with the commit — and upstream response headers (request ids, `anthropic-ratelimit-*` quota metadata included) never reach the client, even from an Anthropic-kind winner, while `x-gateway-model` stays (it names the client-requested id); request metrics record every attempt with its classified status, and stream attribution follows the winner once the stream knows it.

When the chain is exhausted, shunt returns the best relayed failure with preference `429` → `401`/`403` → `404` → other `5xx`. Pre-header failures are not remembered as best failures. If no relayed response was remembered, shunt returns a `502 api_error` with `all upstreams failed (N attempted)`.

An Anthropic-protocol upstream also advances when it refuses the account rather than the request (a `kimi_oauth` pool relays these refusals unchanged). shunt reads the body of a `400` or `402` and advances when a `400` message starts with `You have reached your specified API usage limits` or `You have reached your specified workspace API usage limits`, when a `400` or `402` message starts with `Your credit balance is too low to access the Anthropic API`, and on any `402` with `error.type` `billing_error`. Every other `400` or `402` stays terminal and reaches the client unchanged. A non-`passthrough` upstream that refused is skipped for new requests until the time in `You will regain access on … UTC`, or for 1 hour when the message states no time. A `passthrough` upstream is never skipped. When every upstream in a chain is skipped, the chain is tried as configured. The skip state lives in memory, so a restart clears it. In a Claude OAuth pool, a refusal cools that account for the same window and the request rotates to the next account. When the chain exhausts on a refusal, the client receives that upstream's own status and body, unless a higher-priority failure was remembered; on a committed streaming chain, where the response headers are already `200`, it receives the upstream's error envelope as the terminal SSE `error` event instead.

For a `passthrough` upstream, the client's own `authorization` / `x-api-key` is forwarded on a failover attempt only when the **primary** route is itself `passthrough` and the attempt's destination origin matches that primary's. The credential is then the caller's own upstream credential, origin-specific to the primary, so a `passthrough` failover attempt on a **different** origin strips both slots and fails closed rather than replaying a host-specific token to another origin; a same-origin fallback (e.g. two passthrough entries on one host) still carries them. When the primary instead injects a credential (`api_key`/OAuth), the client headers are a gateway/client secret rather than an upstream credential, so every `passthrough` fallback strips them regardless of origin. `api_key`/OAuth upstreams inject their own server-side credential regardless of position.

Independent of origin, each retained slot is also checked by the value it actually holds: `authorization` and `x-api-key` are each cleared only when that slot's own value is shaped like a JWT shunt itself issued — three segments whose payload's `aud` claims `"shunt"`, whose `iss` claims this gateway's identity, or whose `shunt_token_use` claim is `"gateway-session"`, a dedicated marker that only shunt mints — or matches a configured `[server.auth]` client token. The JWT check is deliberately by shape, not by whether the token currently authenticates: an expired token, one minted by a sibling instance under a different `public_url`, or one that no longer verifies after a `jwt_secret` rotation is still shunt's own credential and is still cleared. The marker is an additional arm on that shape check, not a requirement: a token minted before the marker existed still matches by `aud`/`iss`, and `verify` does not require the marker either, so a token minted by an older shunt version still authenticates for as long as it remains within its TTL. An `apiKeyHelper` fills both slots with the same value, so either credential can land in either or both. A slot holding a genuine upstream credential is forwarded even when the other slot holds the gateway JWT or a static client token; only the gate-credential-bearing slot is cleared. `[server.auth] header` accepts any header name, including `authorization` itself; when it is set that way a client authenticates with a bare, unprefixed `Authorization: <token>`, so that slot is checked as a whole value as well as by its `Bearer` payload and such a token is never forwarded upstream. One caveat for that configuration: on inference requests shunt removes the configured header before routing, unconditionally, so that slot then carries nothing upstream — a caller's own credential in it is dropped too, not just a gate token. Keeping `header` at its dedicated `x-shunt-token` default avoids that collision.

Every proxied success or final failure carries `x-gateway-upstream` (selected upstream name), `x-gateway-model` (client-requested id), and `x-gateway-upstream-model` (mapped backend id) — except on the committed streaming chain path, where the response carries `content-type`, `x-gateway-model`, and the router pair below when a router routed the request or an overlay diverted it (the winner-dependent `x-gateway-upstream` and `x-gateway-upstream-model` are omitted and upstream response headers never reach the client). A response routed by a [`[models.router]`](#modelsrouter-optional) entry additionally carries `x-gateway-routed-model` (the target the router chose) and `x-gateway-route-source` (why it was chosen) — for every router type, not only the [stage router](/guides/stage-router/). A delegated turn a [`[models.subagents]`](#modelssubagents-optional) overlay diverted carries the same pair, with `x-gateway-route-source` reading `subagent_type` or `subagent` — or, for the `llm_classifier` form, the [classifier's own sources](/guides/llm-classifier/#what-the-client-sees); both are omitted only when neither a router nor an overlay decided the turn. `count_tokens` uses only the first chain element, never fails over, and is left unstamped by that pair. `[server.codex_endpoint]` is pinned to its configured upstream for every model with no `[[server.codex_endpoint.routes]]` entry, and does not participate in this chain either way.

### Migrating existing configurations

Existing configurations require **no action**. Legacy providers retain their routing and name-sorted selection behavior. Three additive or deliberate behavior changes apply on upgrade:

1. Legacy providers that resolve to the same physical OAuth account now share quota windows, health, cooldown, refresh locks, and in-flight admission state. The pool persistence key schema was version-bumped, and version-2 quota caches migrate once to version 3 with independent utilization/status freshness.
2. Every proxied response gains the three `x-gateway-*` metadata headers described above.
3. On the Anthropic Messages route (`/v1/messages`), a Claude or Codex OAuth pool of any size in which every attempt fails before response headers now returns `all upstreams failed (N attempted)` instead of its pool-specific `all Claude OAuth accounts failed before receiving an upstream response` or `all Codex OAuth accounts failed before receiving an upstream response` message. The separate `[server.codex_endpoint]` inbound path is unaffected and retains the Codex-specific message.

To opt into ordered failover, rewrite each `[providers.<name>]` table as a `[[upstreams]]` entry with the same name, fold `api_key_env`, `api_key_header`, and OAuth `accounts` into the `auth` map, arrange the entries by preference, and add each participating name to the model's `upstream_model` map.

The `kimi` preset reads `MOONSHOT_API_KEY`. Older examples that explicitly used `api_key_env = "KIMI_API_KEY"` continue to work in the legacy form; an explicit upstream map also preserves that name with `auth = { mode = "api_key", env = "KIMI_API_KEY" }`. Only users relying on the preset default need to export `MOONSHOT_API_KEY`.

## `[providers.<name>]` (legacy)

Each provider is a table under a name of your choosing. Built-ins (`anthropic`, `openai`, `codex`, `xai`, `grok`, `cursor`, `gemini`, `antigravity`, `antigravity-cli`) can be partially overridden — config maps deep-merge.

| Key | Values | Meaning |
| :-- | :-- | :-- |
| `kind` | `anthropic` \| `responses` \| `cursor` \| `openai_chat` \| `gemini` \| `antigravity` \| `antigravity_cli` | Upstream protocol / adapter. `anthropic` = Messages API (passed through, optionally re-keyed); `responses` = Anthropic Messages translated to the OpenAI Responses API (the Responses API has no `stop` parameter, so `stop_sequences` is emulated gateway-side in the translation rather than silently dropped); `cursor` = the native Cursor ConnectRPC/protobuf AgentService adapter; `openai_chat` = bounded Anthropic Messages → OpenAI Chat Completions translation for text-only messages; it requires `auth = "api_key"` with `api_key_env` and accepts no other auth mode; `gemini` = Anthropic Messages translated to Gemini `generateContent`/`streamGenerateContent` on the Google Code Assist backend; `antigravity` = the Google Antigravity backend over HTTP, which speaks the same Code Assist protocol as `gemini` but authenticates with an Antigravity subscription token and identifies itself as `ideType: ANTIGRAVITY` during project discovery; `antigravity_cli` = **deprecated** — no upstream at all, running the local Antigravity CLI binary (`agy`) as a subprocess. Because `agy` resolves its own tool calls and no `tool_use` block can ever be returned, a request that asks for one — a non-empty `tools` array, or a `tool_choice` of `any` or `tool` — is refused with a `400 invalid_request_error` rather than silently answered as text. `tool_choice: none` (even alongside `tools`), `tool_choice: auto` with no tools, and an empty `tools: []` all oblige nothing and are accepted. |
| `base_url` | URL | Upstream base; shunt appends the endpoint path. For `kind = "cursor"`, this is the login/token-refresh surface only; it does not select the agent/inference host. For `kind = "antigravity"`, credential-path project discovery (`loadCodeAssist`) also addresses this host when a stored credential has no cached project ID — not just inference — as does first-time onboarding (`onboardUser`), except on the production default host, which is onboarded through its own `daily-` control-plane host. When several Antigravity upstreams are configured, [`shunt login antigravity`](/reference/cli/#shunt-login-antigravity) runs that discovery against the one your routes select. |
| `auth` | `passthrough` \| `api_key` \| `chatgpt_oauth` \| `claude_oauth` \| `kimi_oauth` \| `xai_oauth` \| `chatgpt_plan_oauth` \| `cursor_oauth` \| `google_oauth` \| `antigravity_oauth` \| `none` | `passthrough` forwards the client's own credential; `api_key` injects a key from `api_key_env`; `chatgpt_oauth` reuses `~/.codex/auth.json`; `claude_oauth` selects from explicit Anthropic accounts; `kimi_oauth` selects from explicit Kimi Code accounts (`shunt login kimi`), valid only with `kind = "anthropic"` and a `kimi.com` `base_url`; `xai_oauth` pools named logins from `~/.shunt/accounts/xai/` (`shunt login xai --name`) and otherwise reuses `~/.shunt/xai-auth.json` from `shunt login xai` (only sent to x.ai/grok.com hosts over HTTPS); `chatgpt_plan_oauth` pools named ChatGPT plan accounts from `~/.shunt/accounts/chatgpt-plan/` (`shunt login chatgpt-plan --name`), valid only with `kind = "responses"` and an `api.openai.com` `base_url` (see the [ChatGPT plan guide](/guides/chatgpt-plan/)); `cursor_oauth` reuses `~/.shunt/cursor-auth.json` (`shunt login cursor`); `google_oauth` reuses the gemini CLI login in `~/.gemini/oauth_creds.json` and is valid only with `kind = "gemini"`; `antigravity_oauth` reuses `~/.shunt/antigravity-auth.json` (`shunt login antigravity`), is valid only with `kind = "antigravity"`, and is **not** interchangeable with `google_oauth` — Antigravity requests two scopes (`cclog`, `experimentsandconfigs`) a Gemini CLI token never carries; `none` sends no credential at all, for adapters with no upstream to authenticate against (`kind = "antigravity_cli"`). |
| `api_key_env` | env var name | Where the key is read from, when `auth = "api_key"`. Its own value can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)). |
| `api_key_header` | `bearer` (default) \| `x_api_key` | Header the injected key is sent in. |
| `accounts` | array of account tables | OAuth account pool. Valid only with `auth = "claude_oauth"`, `"chatgpt_oauth"`, `"kimi_oauth"`, `"xai_oauth"`, `"chatgpt_plan_oauth"`, or `"antigravity_oauth"`; see below. |
| `effort` | `low` … `max` | Optional default reasoning effort (`responses` providers). Also applies to `kind = "antigravity"`, where it is appended to a bare `gemini-*` `upstream_model` as the catalog's effort suffix. |
| `service_tier` | `fast` \| `priority` \| `flex` \| `default` | Optional default Codex "Fast" mode opt-in (`responses` providers) — sent as the Responses API `service_tier` field. `fast` normalizes to `priority`; `default` is a client-only sentinel that is never sent on the wire. Off by default. Withheld for the `xai`/`grok` flavors even when configured (xAI 400s on it). A route-level `service_tier` (including an explicit `default`) overrides this value — see below. See [Codex → Fast mode](/guides/codex/#fast-mode). |
| `count_tokens` | `tiktoken` (default) \| `estimate` | `responses` and `cursor` providers: local tiktoken count vs. `501 not_supported` fallback ([details](/guides/effort-and-context/#token-counting-count_tokens)). |
| `classifier_model` | model id | `anthropic` providers only. Upstream model for Claude Code's auto-mode permission classifier request, identified by its request shape alone — every other request keeps the model it asked for. A remap **within this provider**, never a route to another one — the key is accepted on `anthropic` upstreams only. Unset by default. See [Anthropic → Auto-mode classifier](/providers/anthropic/#auto-mode-classifier). |
| `websocket` | `true` \| `false` (default) | Opt in to the Codex Responses WebSocket v2 transport (ChatGPT/Codex backend only; falls back to HTTP on any transport failure before the first event reaches the client, so it can never do worse than plain HTTP). |
| `tool_search` | unset ("auto", default) \| `true` \| `false` | Use the native client-executed `tool_search` protocol for Claude Code's tool search on a GPT-5.4+ model, gated on flavor (non-xAI/Grok). Unset defaults to native only for known-good hosts — the ChatGPT/Codex backend and `api.openai.com` — and the text shim everywhere else, including custom OpenAI-compatible endpoints (LiteLLM, vLLM, OpenRouter, self-hosted). Set `true` to opt a verified custom endpoint into native, or `false` to always force the shim. See [Codex → Tool search](/guides/codex/#native-protocol). |
| `request_compression` | `true` (default) \| `false` | zstd-compress the Responses **request** body (`content-encoding: zstd`, level 3), matching what the Codex CLI sends to the same backend. Effective only on the ChatGPT/Codex flavor (`auth = "chatgpt_oauth"`) — no other Responses upstream is verified to accept a compressed request body, so the flag is inert there. Set `false` to send plain JSON, e.g. behind a middlebox that mishandles compressed request bodies. |
| `retry` | sub-table | Bounded retry/backoff for supported transient upstream failures. On by default (conservative); see below. Normalized but inert for the Cursor streaming turn. |
| `workspace_roots` | array of paths (default `[]`) | `kind = "antigravity_cli"` only. Roots inside which a prompt-supplied `Working directory:` may land. The system prompt is client-controlled and routinely quotes fetched documents, so it is prompt-injectable; a prompt-derived path is canonicalized (resolving symlinks and `..`) and honored **only** if it falls inside one of these roots. A path outside them is refused — the *path* is ignored, not the request, and the run falls back to the gateway's own working directory, exactly as it would had the prompt named no directory at all. Refusing the request instead would let anyone able to inject a line of system-prompt text fail every turn. Empty (the default) means no prompt-derived path is ever honored — only `SHUNT_AGY_WORKSPACE` or the gateway's own directory. |
| `sandbox` | `true` (default) \| `false` | `kind = "antigravity_cli"` only. Runs the CLI with `--sandbox`, which keeps the agent's reads and writes inside the workspace. Print mode passes `--dangerously-skip-permissions` (it cannot service an approval prompt), so without the sandbox the agent has shell access and no workspace boundary — `workspace_roots` only changes where it *starts*. Set `false` only where unrestricted terminal access is genuinely needed and the caller is trusted. **Refused at startup when combined with a non-loopback `bind`**, which would hand arbitrary local execution to anyone who can post a Messages request. The adapter also enforces this rule per request against the listener bound at boot, so a hot reload cannot disable the sandbox while a public listener remains active. Restart shunt on a loopback bind before disabling it. |
| `profile_dir` | path | `kind = "antigravity_cli"` only. Private state directory for the CLI child process. `agy` resolves its whole state tree — credentials included — through `HOME`, so pointing each provider entry at its own directory gives it its own Google account and lets several be pooled concurrently. Ambient `GOOGLE_*`/`GEMINI_*` variables are stripped from the child environment so the gateway host's own configuration cannot silently change which account — and whose billing — serves a request. Each directory needs its own one-time `agy` sign-in. The directory is created on demand and resolved to an absolute path — the child reads `HOME` after its working directory has moved to the request workspace, so a relative value would name a different directory to the CLI than the one shunt created. A leading `~` is expanded. Unset (the default) keeps the previous behavior: the CLI inherits the gateway's environment and its single ambient `~/.gemini` profile. |

### `[providers.<name>.retry]`

Bounded retry for **transient** upstream failures on supported single-credential calls: the `passthrough`/`api_key` Anthropic path and the single-credential Responses path (`api_key`, a `chatgpt_oauth` provider with no pooled accounts, and an `xai_oauth` provider only while the xAI pool is empty, so it reads the legacy `~/.shunt/xai-auth.json`; a non-empty xAI pool rotates per the pool rules). It re-issues the request (full body, before any bytes reach the client) on connection-level transport errors (connect reset/refused, timeout). Transient response statuses are not retried on these non-idempotent creation POSTs because the upstream may already have accepted a billable generation. The current Cursor adapter's streaming turn is not wrapped in this retry layer, so its normalized `retry` table is inert and a pre-response connection failure surfaces directly. No supported path retries a `4xx` response, and retry never begins after response-body streaming starts.

Backoff is exponential with randomized (full) jitter, capped at `max_backoff_ms`. A server-supplied `Retry-After` takes precedence (both the delta-seconds and HTTP-date forms are honored); decimal delta-seconds are accepted and rounded upward to the next whole second, while malformed or overlong values are ignored. If it asks for longer than `max_backoff_ms`, the response is surfaced immediately rather than slept past budget. Retry is **held off `count_tokens`** regardless of this setting. The `claude_oauth` / `chatgpt_oauth` / `kimi_oauth` / `xai_oauth` account pools drive their own account-rotation failover and are unaffected by this table.

```toml
[providers.openai.retry]
max_retries = 2          # default; 0 disables retry entirely
initial_backoff_ms = 500 # default
max_backoff_ms = 8000    # default; also caps an honored Retry-After
multiplier = 2.0         # default; exponential growth factor (>= 1.0)
```

| Key | Values | Meaning |
| :-- | :-- | :-- |
| `max_retries` | integer (default `2`, max `10`) | Extra attempts after the first. `0` disables retry. |
| `initial_backoff_ms` | milliseconds (default `500`, must be `> 0` when `max_retries > 0`) | Backoff ceiling before the first retry (jitter fills `[0, this]`), grown by `multiplier` per attempt. |
| `max_backoff_ms` | milliseconds (default `8000`, must be `> 0` when `max_retries > 0`) | Upper bound on any single backoff and on an honored `Retry-After`. |
| `multiplier` | finite number ≥ 1.0 (default `2.0`) | Exponential growth factor applied to the backoff per attempt. |

### `[[providers.<name>.accounts]]`

Explicit account entries for an Anthropic provider using `auth = "claude_oauth"`:

```toml
[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
auth = "claude_oauth"

[[providers.anthropic.accounts]]
name = "primary"
credentials = "~/.claude/.credentials.json"
uuid = "00000000-0000-0000-0000-000000000000"

[[providers.anthropic.accounts]]
name = "backup"
token_env = "CLAUDE_BACKUP_OAUTH_TOKEN"
```

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `name` | yes | Unique account label containing only lowercase ASCII letters, digits, and `.`, `_`, `@`, `+` or `-`, not starting or ending with a dot (a login's email address works once lowercased). A name-only entry resolves from the shunt-managed store. Returned to the client in `x-shunt-account` (absent on streaming Responses pool turns, whose response commits before the winning account is known); avoid personal information. |
| `credentials` | one usable source | Path to a Claude Code `.credentials.json`-shaped file. `~/` is expanded. shunt refreshes near expiry and atomically writes refreshed tokens back. |
| `token_env` | one usable source | Environment variable holding a setup token. Used verbatim and not refreshable. Mutually exclusive with `credentials`. Its own value can also be written as `${VAR}` / `${file:...}` (see [Secret references](#secret-references)). |
| `uuid` | no | Replaces an existing `metadata.user_id.account_uuid` in requests selected for this account. |
| `threshold` | no | Per-account soft quota threshold in `[0.0, 1.0]`, for every window without a per-window value. A low value marks a backup account that rotates out early. |
| `threshold_5h` / `threshold_7d` / `threshold_fable` | no | Per-window soft thresholds; each beats `threshold` for its window. See [`[server.pool]`](#serverpool-optional) for the full resolution order. |
| `max_utilization` | no | Per-account hard cap in `[0.0, 1.0]` for every window without a per-window value. An account at or above it in a governing window is excluded from selection, not merely reordered. Works without `[server.pool]`. |
| `max_utilization_5h` / `max_utilization_7d` / `max_utilization_fable` | no | Per-window hard caps; each beats `max_utilization` for its window. The Fable cap governs Fable-model requests only. See [`[server.pool]`](#serverpool-optional) for the resolution order. |
| `priority` | no | Selection priority, lower first, default `100`. It orders failover and sessionless rotation and picks the tier a moved session lands in; `spread` ignores it when it first places a session. Applies to Codex pools too. |
| `disabled` | no | `true` removes the account from selection entirely (kept in config and on the admin pool dashboard). Applies to Claude and Codex pools. |

A name-only entry reads `~/.shunt/accounts/claude/<name>.json`, created with `shunt login claude --name <name> --mode <mode>` (`<mode>` is one of `oauth`, `import`, or `setup-token`); the interactive CLI prompts for these three modes and recommends refreshable OAuth. `--long-lived` remains a deprecated alias for `--mode setup-token`. `SHUNT_CLAUDE_ACCOUNTS_DIR` overrides the store directory. An empty account list scans all valid store files. Refreshable OAuth/import files are updated in place when the provider rotates their refresh token, so each file must have one active owner: do not share or independently copy it across running shunt processes. Provision each process separately, or use a static setup token when appropriate. `claude_oauth` additionally requires an HTTPS `base_url` whose host is `anthropic.com` or a subdomain, preventing bearer leakage to another origin — except for loopback hosts (`localhost`, `127.0.0.1`, `[::1]`, …), which are exempt from both checks so a local debugging proxy or mock can be used over plain HTTP.

Account selection binds each session to one account and is quota-aware. On every upstream response handled by the `claude_oauth` account pool, shunt records `anthropic-ratelimit-unified-5h-utilization`, `anthropic-ratelimit-unified-7d-utilization`, `anthropic-ratelimit-unified-7d_oi-utilization`, their matching per-window `*-reset` headers, the aggregate `anthropic-ratelimit-unified-status` with `anthropic-ratelimit-unified-reset`, and the matching `*-status` headers for `5h`, `7d`, and `7d_oi`. A `rejected` 5-hour or shared `7d` status makes every model near quota. A `rejected` `7d_oi` status makes Fable requests near quota. Status rejection is evaluated independently of whether the matching utilization header is present. For utilization thresholds and headroom, Fable uses `7d_oi` when that utilization is available and shared `7d` otherwise; all other families, including Sonnet, use shared `7d`. The aggregate status is a compatibility fallback only when no per-window status has been recorded. Shared 5-hour utilization at or above its threshold or the model's governing weekly utilization at or above its threshold also makes an account near quota — the threshold is the built-in `0.98` unless tuned per account (`threshold*` above) or pool-wide ([`[server.pool]`](#serverpool-optional)). A session with `x-claude-code-session-id` stays on its bound account until that account cannot serve the request, or has stayed past its soft threshold for 60 seconds while a healthy alternative exists ([session bindings](/guides/anthropic-multi-account/#session-bindings)); under `spread`, a new or displaced session is placed by the session id's rendezvous-hash ranking of the distinct accounts, so adding an account changes the placement only of sessions that now rank it first. The order behind it, and for sessionless requests, prefers available under-threshold accounts by `priority`, then by soonest governing-weekly reset (or, with `[server.pool]` configured, by largest burn-rate headroom — the projected time to threshold at the observed pace minus the time to reset; `burn_rate_avoidance = true` additionally treats a negative projection as near quota), then near-quota accounts (best headroom first when `[server.pool]` is set, so an all-near pool degrades to best-margin-first while accounts past `hard_threshold` still sort last), then cooled accounts. A request with a session id uses its session ranking wherever headroom would order, so a displaced session stays on one fallback account. A 429 that rejects only `7d_oi` on a Fable request creates a Fable-only cooldown; for a non-Fable request, the same `7d_oi`-only rejection creates an account-wide cooldown; `5h` or shared `7d` rejection also creates an account-wide cooldown. Utilization expires at the earlier of its own observation-time cap or that window's reset; if only its cap passes, a future reset for that window remains standalone metadata. Per-window status expires at the earlier of its own observation-time cap or the reset boundary captured when observed, and that captured boundary is cleared with the status. A stamped aggregate status expires at the earlier of its seven-day observation-time cap or the `anthropic-ratelimit-unified-reset` boundary captured when observed, and survives unrelated window expiry, while the legacy unstamped aggregate follows window expiry. Without a `max_utilization*` hard cap, every non-disabled account remains selectable; an account at or above a hard cap in a governing window is excluded instead (see [`[server.pool]`](#serverpool-optional)). Reactive failover remains active. Storm control for freshly switched account concurrency is available via [`[server.pool]` `ramp_initial_concurrency`](#serverpool-optional) (off by default).

See [Anthropic Multi-Account](/guides/anthropic-multi-account/) for the complete selection and failover behavior. The behavior reference is [KarpelesLab/teamclaude](https://github.com/KarpelesLab/teamclaude); shunt has no runtime dependency on it.

## `[[routes]]`

Legacy exact-match routing entries — checked after a matching `[models.upstream_model]` entry:

> **Legacy:** For exact model ids, prefer a `[[models]]` entry with `[models.upstream_model]`; it both routes and advertises the id as one source of truth. `[[routes]]` remains supported indefinitely, but is no longer the recommended exact-routing form.

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `model` | ✅ | The exact `model` id Claude Code sends |
| `provider` | ✅ | Configured upstream name |
| `upstream_model` | — | Rewrite the model id forwarded upstream |
| `effort` | — | Per-route reasoning-effort override. On an `antigravity` route it pins the effort suffix synthesized onto a bare `gemini-*` `upstream_model`. |
| `service_tier` | — | Per-route Codex "Fast" mode override; see `[providers.*]` `service_tier` above. An explicit route-level `default` opts the route out of a provider-level `priority`/`flex` tier instead of inheriting it. |

## `[[route_prefixes]]`

Prefix-match routing entries — checked after exact routes:

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `prefix` | ✅ | Model-id prefix, e.g. `gpt-` |
| `provider` | ✅ | Configured upstream name |

## `[[models]]`

Entries returned by `GET /v1/models` for [model discovery](/guides/model-discovery/). Ids must begin with `claude` or `anthropic` or Claude Code ignores them.

The top-level `auto_include_builtin_models` key defaults to `true`. When enabled, shunt returns these curated `[[models]]` entries first, then the models it discovers on its own, with exact-id duplicates removed in favor of the curated entry. Set it to `false` to expose only the `[[models]]` list — that also suppresses the upstream call described next.

Discovered models come from the live upstream list when shunt can get one. It issues `GET /v1/models` against `server.default_provider` when it is Anthropic-kind, using that provider's authentication mode. With `auth = "passthrough"`, shunt forwards the caller's credential, so each caller sees the list that credential is entitled to — except a slot holding shunt's own `[server.gateway]` JWT or a configured `[server.auth]` client token rather than a real upstream credential, which is not forwarded. `authorization` and `x-api-key` are filtered independently, so a genuine credential in the other slot is still forwarded; discovery falls back to the builtin snapshot only when neither slot has a forwardable credential left. With `api_key`, shunt uses the configured key. With `claude_oauth`, it uses the first resolvable, non-disabled account from the same effective account set as inference, including store-scanned accounts in `account_scope` order. Discovery performs no pool selection, cooldown, or quota accounting. Those two gateway-owned modes therefore expose a shared credential-scoped catalog. shunt caches nothing. When the default provider is not Anthropic-kind, there is no credential, or the call fails or times out (2 s cap), shunt falls back to a builtin snapshot of the Claude catalog. Either way these ids need no dedicated `[[routes]]` entry — they resolve through your normal routing rules, falling back to `server.default_provider` when no `[[routes]]` or `[[route_prefixes]]` entry matches.

A curated entry can include `[models.upstream_model]` to advertise, route, and translate one id in the same declaration; this is the recommended form for exact-id routing instead of `[[routes]]`. With ordered `[[upstreams]]`, the map may contain one or more `upstream = "backend-id"` pairs and resolves to a failover chain in `[[upstreams]]` declaration order. With legacy `[providers.*]`, it must contain exactly one pair because that form has no declared order. For that id the map takes precedence over `[[routes]]`, `[[route_prefixes]]`, and `server.default_provider`; each upstream's default `effort` applies to its chain element. An empty map, an empty or whitespace-only upstream name or backend id, an unknown upstream, a same-id `[[routes]]` entry, a mapped id ending in `[1m]` or `[1M]`, or a duplicate `[[models]]` id where either entry has a map is a startup error. Clients strip the context-window hint before matching, so including it in a mapped id would make that entry unreachable. Pure map-less duplicate ids retain their previous behavior, unless one of them carries a `[models.router]` table — see below.

```toml
[[models]]
id = "claude-opus-4-8"
display_name = "Claude Opus 4.8"

[models.upstream_model]
codex = "gpt-5.2"
```

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `id` | ✅ | Model id exposed to Claude Code |
| `display_name` | — | Label shown in the `/model` picker |
| `upstream_model` | — | Map from configured upstream names to backend model ids; ordered `[[upstreams]]` may produce a multi-entry failover chain, while legacy providers allow one entry |

### `[models.router]` (optional)

Per-request routing for one advertised id. Instead of naming a single
destination, the entry carries a `[models.router]` table whose `type` key picks
a routing algorithm, and the algorithm picks the destination. Absent this table
and the [`[models.subagents]`](#modelssubagents-optional) overlay, a `[[models]]`
entry behaves exactly as it did before. See the
[routing overview](/guides/routing/) for how to choose a type.

`type` — rather than shunt's usual `kind` or `mode` — is a **deliberate
exception to shunt's own naming convention**, and this is the one place the
reference says so. The routing algorithms come from
[NVIDIA-NeMo/Switchyard](https://github.com/NVIDIA-NeMo/Switchyard), and keeping
its key name means its schema documentation and its `type` values transfer here
unchanged instead of being translated twice.

Every target named by any router is an ordinary public model id, resolved one
hop through the normal ladder; the client is still told the id it asked for.

| `type` | Picks by | Reads the request body |
| :-- | :-- | :-- |
| `stage_router` | Recent tool-result metadata, per turn | Yes — `tool_use.name` and `tool_result.is_error` only |
| `auto` | The same router under upstream's preset | Yes, as above |
| `random` | A weighted draw, session-sticky by default | No |
| `noop` | Nothing — answers with an empty message | No |
| `prefill_router` | A learned classifier over the latest user turn (needs the `prefill-router` build) | Yes — the text of user turns |
| `llm_classifier` | An LLM judge's verdict, per `classify_trigger`; in `mode = "escalation"`, a judge's ruling on the completed weak turn | Yes — the transcript, via the packaged or a custom prompt |
| `composite` | An LLM judge sets the tier a stage router falls open to | Yes — the transcript for the judge, tool-result metadata for the signals |
| `advisor` | One executor serves every turn; a stronger reviewer approves or sends back its terminal turns | Yes — the transcript, for the reviewer |

`llm_classifier`'s [`mode = "escalation"`](#mode--escalation) and
[`type = "advisor"`](#type--advisor) hold the turn until the verdict is in, so
they are the only routes on which shunt buffers a response the client asked to
stream — see [buffered turns](#buffered-turns-escalation-and-advisor).
`prefill_router` is available only from a build that opts into the
off-by-default `prefill-router` cargo feature — see [below](#type--prefill_router).

`[models.router]` and `[models.upstream_model]` on the same entry are mutually
exclusive.

#### `type = "stage_router"`

Content-aware tier selection. The entry names **two** targets — a capable tier
and an efficient one — and lets the request's recent tool-result history pick
between them per turn. See the [stage router guide](/guides/stage-router/) for
how the signals and the hysteresis work.

```toml
[[models]]
id = "claude-auto"
display_name = "Auto (stage router)"

[models.router]
type = "stage_router"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `stage_router` |
| `capable_target` | ✅ required | Model id for hard reasoning, investigation, and error recovery |
| `efficient_target` | ✅ required | Model id for routine production once the plan is settled |
| `picker` | `efficient_first` | Tier used when the signals are inconclusive. `efficient_first` or `capable_first` |
| `confidence_threshold` | `0.5` | Minimum scorer confidence to act on a signal, in `(0.0, 1.0]` |
| `recent_turn_window` | `3` | Assistant turns of tool results fed to the scorer. Must be at least `1` |
| `min_dwell_turns` | `3` | Turns a tier is held before a de-escalation may fire; counted from the turn that chose it, so `0` and `1` both mean no dwell floor |
| `deescalate_threshold` | `0.75` | Confidence required to move *down* a tier. The default sits above `confidence_threshold`'s, making the down direction the harder one, but the two are range-checked independently — a value below `confidence_threshold` is accepted, and warns at load |
| `session_ttl_seconds` | `3600` | How long a quiet session's pinned tier survives |
| `capable_hold_turns` | `0` | Turns the capable tier is held after a signal-driven escalation. Those turns report route source `capable_hold`, and a hold is not evidence — it cannot move a pinned tier in either direction. The default of `0` keeps pinning exactly as it was; upstream's own default is `2` |
| `cache_aware` | `false` | Keeps the session on its tier when a move would cost too much in lost prompt cache. Such a turn reports route source `cache_stay`. See [Checking the cache cost of a move](/guides/stage-router/#checking-the-cache-cost-of-a-move) |
| `max_cache_penalty` | `2.5` | The limit for that check. A move is blocked when it costs more than staying and more than this many times what the destination would charge if no cache were lost. Must be a finite number of at least `1`; setting it without `cache_aware = true` is a startup error |

`cache_aware` and `max_cache_penalty` are accepted on `type = "stage_router"` only.
Either key on a `composite` or `auto` entry is a startup error.

#### `[models.router.tool_semantics]` (optional)

Four lists that extend shunt's built-in Claude Code tool vocabulary for one
router. They are applied **after** the built-in table, never instead of it, so
they reach only the names that table leaves uncategorised — `Bash`, `Skill`, and
`mcp__*` server tools. Naming a tool the built-in table already classifies as
observe, mutate, or plan (`Read`, `Edit`, `TodoWrite`, …) is a **startup
error**. So is a name carrying whitespace (`" Read "`, `"some tool"`): names are
matched exactly, so a padded one would match nothing at runtime.

```toml
[models.router.tool_semantics]
observe = ["mcp__jbcontext__code_search"]
mutate = []
plan = []
new = []
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `observe` | `[]` | Tool names that read without changing anything |
| `mutate` | `[]` | Tool names that change state; scored as a whole-file write |
| `plan` | `[]` | Tool names that plan or delegate |
| `new` | `[]` | Tool names counted as newly introduced tools by the scorer |

Editing any of the four drops that router's existing session pins on the next
load, the same way editing a threshold does.

#### `[models.router.handoff_notes]` (optional)

A system block appended to the **forwarded** request on the turns a signal moves
the tier, so the incoming model is told why it is taking over.

```toml
[models.router.handoff_notes]
escalation_note = "the previous model was stalling; pick up the diagnosis"
deescalation_note = "routine work resumes"
only_on_wrong_signal_escalation = true
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `escalation_note` | — | Appended when a signal drives the turn up to the capable tier |
| `deescalation_note` | — | Appended when the scorer hands work back down to the efficient tier |
| `only_on_wrong_signal_escalation` | `true` | Restrict `escalation_note` to the signal-driven escalations (route sources `override` and `dimensions`). Set `false` to append it on every scorer-made escalation |

The note is a new block at the **end** of the `system` array; Claude Code's
attribution block is never touched. A blank note is a startup error. Which turns
carry a note, and why each toggle costs a prompt-cache miss, is in the
[stage router guide](/guides/stage-router/#telling-the-incoming-model-why).

#### `[models.router.classifier]` (optional)

An LLM **judge** for the turns the signals cannot decide. Adding this table
moves the entry onto the driven lane: on a turn the scorer leaves undecided —
one that would otherwise report route source `fall_open` — on a session no pin
is holding, shunt consults the judge and routes on its verdict. It is accepted
on `type = "stage_router"` only.

```toml
[models.router.classifier]
target = "claude-haiku-4-5"
base_threshold = 0.5
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `target` | ✅ required | Public model id of the judge. Consulted, never served — it never answers the client |
| `base_threshold` | `0.5` | Lowest `p_solve` that keeps a supported task on the efficient tier, in `(0.0, 1.0]` |
| `classify_trigger` | `every_request` | When the judge may be consulted. `every_request` allows it on any undecided turn, tool continuations included. `user_turn` allows it only when the latest message is a human user turn — `role: user` carrying at least one block that is not a `tool_result` — so a tool continuation rides the session's pin instead of paying a judge call. `new_session` behaves exactly as `every_request` here, as it does upstream: this router already holds its decision in shunt's own session pin |

The judge target is held to the same one-hop rule as the tier targets, and must
not resolve to a **passthrough** route — the caller's credential is stripped from
a judge call, so such a target is a startup error. `auth = "none"` is accepted. A
judged turn reports route source `llm-classifier`, or `cache_stay` when
`cache_aware` blocked its move; a judge failure of any kind resolves as
`fall_open`. How the judge's credential, admission, and failures
work is in the
[stage router guide](/guides/stage-router/#the-judge-fallback).

#### Per-call bounds

Six keys bound every internal call an entry makes. They live on the table that
makes those calls: `[models.router]` of any driven type — a `stage_router`
carrying a `classifier`, `llm_classifier`, `composite`, or `advisor` — and a
classifier-form [`[models.subagents]`](#modelssubagents-optional) overlay, which
carries its own copy. Crossing one cancels the upstream call. Each must be at
least `1`; a `0` is a startup error naming the key.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `judge_timeout_ms` | `30000` | End-to-end deadline on the non-streaming judge call — headers *and* body, so a `200` that then stalls is cut here rather than left hanging |
| `judge_max_response_bytes` | `65536` | Largest judge reply collected; a larger one resolves as `fall_open` |
| `gated_max_bytes` | `8388608` | Largest retained turn: its SSE frame bytes, or its JSON body |
| `gated_idle_ms` | `60000` | Longest gap between completed content frames of a retained turn. SSE keep-alives (`event: ping` frames and `:` comment frames) do not reset it, and a frame split across chunks is reassembled before it is classified |
| `gated_max_duration_ms` | `600000` | Wall-clock ceiling on a retained turn, headers and body |
| `max_judge_calls` | `8` | Judge calls one session may make, counted when a call is sent and never refunded. Each delegated agent id has its own budget, and delegated turns with no agent id share one more per session. A turn that makes no judge call is never refused. The gated turn itself is not a judge call and is not counted |

The three `gated_*` keys bound the **gated** turns of an
[`escalation`](#mode--escalation) or [`advisor`](#type--advisor) entry — the
turns shunt holds until a verdict is in. On every other entry there is no gated
turn, and they bound nothing.

The byte and idle bounds also apply where an adapter builds a non-streaming
reply itself, before shunt collects it, and what the byte bounds count follows
what that adapter receives: the body as it arrived for Anthropic, Gemini, and
Responses over HTTP; each event's type and payload as compact JSON on the Codex
WebSocket; the CLI's stdout, line terminators included, on Antigravity; and the
retained text and tool-call fields on Cursor. The idle gap is timed between
WebSocket events, the first one included, and between Antigravity output lines
that carry content, so a tool step alone does not reset it. On an OpenAI
Responses target the gap starts when the request is sent, so the wait for the
response headers, or for the WebSocket handshake (or a pooled connection's
liveness check) and first event, counts toward it. shunt's own local token
count (up to 1 second) runs while the reply is read, so a reply that arrives
after the gap is still cut. An error response's body is read within the same
gap. The one a `chatgpt_oauth` account pool relays after every account failed
is read within a fresh gap, started when the last account failed. On an
OpenAI Responses target, an error body's read also stops after 5 seconds: a
body that has sent nothing by then is cut as a stall, even when the gap is
longer. When one has started arriving but not finished, the error is relayed
with its status, and a message naming that status replaces the unfinished
body. A retried request starts the gap again. A cold Antigravity
model-catalog fetch made during one of these calls is read under the same
bounds; a refused catalog falls back to the model id shunt would guess without
one, and the next client turn fetches it again.

#### `type = "llm_classifier"`

An LLM **judge** decides the whole turn. The entry names the judge, the
destinations it may pick, and `mode` — which of three verdict shapes the judge
produces. `capability` and `custom` are described here; `escalation` has
[its own section](#mode--escalation). `mode` is **required**, unlike upstream's
schema, where it defaults to `capability`. See the
[LLM Classifier guide](/guides/llm-classifier/).

**`mode = "capability"`** — the packaged judge returns a solve probability for
the task. A probability at or above `base_threshold` keeps the turn on
`weak_target`; below it, the turn goes to `strong_target`.

```toml
[[models]]
id = "claude-judged"

[models.router]
type = "llm_classifier"
mode = "capability"
classifier_target = "claude-haiku-4-5"
strong_target = "claude-opus-4-8"
weak_target = "claude-sonnet-4-6"
base_threshold = 0.5
# threshold_step = 0.0
# unmatched_steps = 1
# classify_trigger = "every_request"
# message_hash_fallback = false
# recent_turn_window = 3
# judge_max_images = 0          # 0: omit the latest message's images; unset: no limit
# max_output_tokens = 4096
# prompt = "…"
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `llm_classifier` |
| `mode` | ✅ required | `capability` |
| `classifier_target` | ✅ required | Public model id of the judge, or a [decision model](#decision_modelsname-optional) name. Consulted, never served |
| `strong_target` | ✅ required | Model id for a task the judge is not confident about |
| `weak_target` | ✅ required | Model id for a task the judge expects to be solved |
| `base_threshold` | ✅ required for a chat-model judge | Lowest solve probability that still routes to `weak_target`, in `(0.0, 1.0]`. Refused beside a decision model judge |
| `threshold_step` | `0.0` | Finite and non-negative; added once for an uncertain verdict, twice for an unsupported one, and `unmatched_steps` times (once by default) for an unmatched one. `base_threshold + 2 × threshold_step` must be at most `1.0` |
| `unmatched_steps` | `1` | How many times `threshold_step` is added for an unmatched verdict: `0`, `1`, or `2`. No effect while `threshold_step` is `0` |
| `prompt` | packaged prompt | Replaces the packaged capability prompt. The schema is sent separately as structured-output configuration, so the prompt must not contain `{{RESPONSE_SCHEMA}}`, and must not be blank |
| `decision` | — | [The `decision` table](#the-decision-table), for a decision model judge only |

With a [decision model](#decision_modelsname-optional) judge, `base_threshold`,
`threshold_step`, `unmatched_steps`, `prompt`, and `max_output_tokens` are refused.

**`mode = "custom"`** — you supply the prompt and the JSON Schema, and a JSON
Pointer picks a **model group name** out of the verdict. The first model of that
group serves the turn. `any` and `judge` are reserved and required; every other
group name is yours, which is how one entry chooses between more than two
models.

```toml
[models.router]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
prompt = "Select exactly one target for this turn. Return only JSON matching the response schema."
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `llm_classifier` |
| `mode` | ✅ required | `custom` |
| `models.any` | ✅ required | Every selectable destination. Every other answer group's targets must also appear here (`judge` is exempt); one that does not is a startup error |
| `models.judge` | ✅ required | One or more ordered judge candidates. Consulted, never served |
| `models.<name>` | — | A group you name; a verdict naming it selects the group's first model |
| `default_target` | ✅ required | Group used when the judge returns no usable verdict. Any configured group except `judge`, and it must be non-empty |
| `prompt` | ✅ required | Judge system prompt. Must be non-blank and must not contain `{{RESPONSE_SCHEMA}}` — the schema is sent separately |
| `response_schema` | ✅ required | The inner JSON Schema as a TOML string. Must parse as a JSON object; shunt adds the provider wrapper |
| `policy` | ✅ required | `{ type = "target_selector", selector = "…" }`, where `selector` is a JSON Pointer into the verdict, such as `/target` |

Both modes share these, and the six [per-call bounds](#per-call-bounds):

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `classify_trigger` | `every_request` | When the judge runs. `every_request` judges every turn, tool continuations included. `user_turn` judges each new human user turn and retains that target across the tool calls between them. `new_session` judges once and reuses that target for the session |
| `message_hash_fallback` | `false` | Keys retention on the first user message, for clients that send no session id. Requires `classify_trigger = "new_session"`; setting it on another trigger is a startup error |
| `recent_turn_window` | unset | When set, trailing turns the judge additionally sees. Must be at least `1`. A decision model judge always has a window, `10` when unset |
| `judge_max_images` | unset (no limit) | Images in the latest user message the judge may see. `0` sends the text with a placeholder for each image. A positive limit does not trim: a judged turn over it goes to the default target without a judge call, as outcome `input_rejected`. Also accepted on the classifier form of [`[models.subagents]`](#modelssubagents-optional), not on `escalation` or `composite`. See [Images the judge sees](/guides/llm-classifier/#images-the-judge-sees) |
| `max_output_tokens` | `4096` | Completion-token ceiling on the judge verdict. Must be at least `1` |

When a judge call fails in any way or `max_judge_calls` refuses it, or when a judged
turn is over `judge_max_images`, the turn goes to the algorithm's default —
`strong_target` in `capability` mode,
`default_target`'s first model in `custom` mode — under route source
`classifier_fail_open`. A `count_tokens` probe never consults the judge. How
retention, the budget, and probes behave is in the
[LLM Classifier guide](/guides/llm-classifier/#when-the-judge-runs).

Every target and every judge, except a
[decision model](#decision_modelsname-optional), is an ordinary public model id under
the same one-hop rule as the stage router's, and a chat-model judge must not resolve to a
**passthrough** route for the reason given
[above](#modelsrouterclassifier-optional).

#### `mode = "escalation"`

The third `llm_classifier` mode starts each session on `weak_target`, holds each
turn, and has a judge rule on the **completed** turn. After `confirmations`
consecutive escalate verdicts, each citing new evidence of the same kind of
failure, the session latches, and `strong_target` serves that turn and every later one, unless a return policy sends the session back. See the [Escalation guide](/guides/escalation/).

```toml
[[models]]
id = "claude-escalate"

[models.router]
type = "llm_classifier"
mode = "escalation"
classifier_target = "claude-haiku-4-5"
strong_target = "claude-opus-4-8"
weak_target = "claude-sonnet-4-6"
# prompt = "…"
# max_output_tokens = 4096

[models.router.escalation]
confirmations = 2
# recent_turn_window = 28
# window_message_chars = 500

# [models.router.escalation.deescalation]   # optional return policy
# strong_min_calls = 4
# strong_max_calls = 12
# confirmations = 2
# weak_cooldown_calls = 2
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `llm_classifier` |
| `mode` | ✅ required | `escalation` |
| `classifier_target` | ✅ required | Public model id of the trajectory judge. Consulted, never served |
| `strong_target` | ✅ required | Model id served once the session latches |
| `weak_target` | ✅ required | Model id served before the latch. It may be the same id as `classifier_target` |
| `prompt` | packaged prompt | Replaces the packaged trajectory-judge prompt |
| `max_output_tokens` | `4096` | Completion-token ceiling on the judge verdict. Must be at least `1` |
| `escalation.confirmations` | `2` | Consecutive escalate verdicts required to latch, each citing new evidence of the same kind of failure. Must be at least `1`. Above `1` needs a session id: without one every turn starts from zero and the session never latches |
| `escalation.recent_turn_window` | `28` | Trailing messages shown to the judge. Must be at least `1` |
| `escalation.window_message_chars` | `500` | Per-message character cap inside that window. Must be at least `50` |
| `escalation.deescalation` | — | Return policy. Left out, a latched session stays on `strong_target` |
| `escalation.deescalation.strong_min_calls` | ✅ required | The strong turn from which turns are held and judged, counting the one that latched as the first. Must be at least `1`; `1` behaves like `2`, because the latching turn is served live |
| `escalation.deescalation.strong_max_calls` | — | Hard limit: after this many strong turns the next turn starts on `weak_target` without a verdict. Must be at least `strong_min_calls`. Left out, there is no limit |
| `escalation.deescalation.confirmations` | ✅ required | Consecutive release verdicts required to return. Must be at least `1` |
| `escalation.deescalation.weak_cooldown_calls` | `0` | Weak turns served without a judge call after `strong_max_calls` forced a return |

The `[models.router.escalation]` table is optional; leaving it out keeps the
three defaults, which are upstream's benchmarked configuration. The six
[per-call bounds](#per-call-bounds) go on `[models.router]`. A classifier-form
[`[models.subagents]`](#modelssubagents-optional) overlay stays
`mode = "custom"` only.

The return policy needs a session id, and its judge calls draw on the same
`max_judge_calls` as the weak turns', so raise that bound when you add it. See
[Return to the weak target](/guides/escalation/#return-to-the-weak-target).

`weak_target` may be a **passthrough** route, although `classifier_target` may
not. See [buffered turns](#buffered-turns-escalation-and-advisor) for the route
sources and failure handling of the held turn.

#### `type = "composite"`

A judge sets the tier a stage router falls open to, and leaves the signal
scoring alone. The stage table takes **no `picker`** — the classifier supplies
that tier — so a `picker` key here is a startup error. See the
[Composite guide](/guides/composite/).

```toml
[[models]]
id = "claude-composite"

[models.router]
type = "composite"

[models.router.classifier]
target = "claude-haiku-4-5"
base_threshold = 0.5
classify_trigger = "user_turn"

[models.router.stage]
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
confidence_threshold = 0.5
# recent_turn_window = 3
# capable_hold_turns = 0
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `composite` |
| `classifier.target` | ✅ required | Public model id of the tier judge, or a [decision model](#decision_modelsname-optional) name. Consulted, never served |
| `classifier.base_threshold` | ✅ required for a chat-model judge | Lowest `p_solve` that still routes to the efficient tier, in `(0.0, 1.0]`. Refused beside a decision model judge |
| `classifier.classify_trigger` | ✅ required | `user_turn` re-picks the tier on each human user turn; `new_session` picks once and holds it. `every_request` is **rejected** here — a judge call per tool step is the cost this type exists to avoid |
| `classifier.message_hash_fallback` | `false` | Retains the tier by hashing the first user message, for clients that send no session id |
| `classifier.decision` | — | [The `decision` table](#the-decision-table), for a decision model judge only |
| `stage.capable_target` | ✅ required | Capable tier |
| `stage.efficient_target` | ✅ required | Efficient tier |
| `stage.confidence_threshold` | ✅ required | Corroboration a decisive signal needs, in `(0.0, 1.0]` |
| `stage.recent_turn_window` | `3` | Trailing tool results the signals are computed over. Must be at least `1` |
| `stage.capable_hold_turns` | `0` | Turns a tier is held after the signals switch to it, in either direction: route source `capable_hold` after an upward switch, `efficient_hold` after a downward one. Under `classify_trigger = "user_turn"` a new user turn clears the hold. shunt's default is `0`, upstream's is `2` |
| `stage.tool_semantics` | — | The same four lists as [`[models.router.tool_semantics]`](#modelsroutertool_semantics-optional), under the same rules; names libsy has built in, such as `bash` and `exec`, are also refused |

The six [per-call bounds](#per-call-bounds) go on `[models.router]`, not inside
either sub-table. A turn the classifier cannot reach falls open to
`stage.efficient_target`, which is also what a body-less surface reports.

#### `type = "advisor"`

One **executor** serves every client-visible turn. A stronger **advisor**
reviews the executor's terminal turns before the client sees them, and either
approves the held turn or sends the executor back to redo the work. The advisor
never serves a turn. See the [Advisor Gate guide](/guides/advisor/).

```toml
[[models]]
id = "claude-reviewed"

[models.router]
type = "advisor"
executor_target = "claude-sonnet-4-6"
advisor_target = "claude-opus-4-8"
gate_trigger = "no_tool_call"
max_reviews = 1
# gate_stall_turns = 0
# gate_min_tool_results = 0
# advisor_max_tokens = 2048
# transcript_max_chars = 200000
# fail_open = true
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `advisor` |
| `executor_target` | ✅ required | Serves every client-visible turn |
| `advisor_target` | ✅ required | Reviews gated turns. Never served |
| `gate_trigger` | `no_tool_call` | What fires a review: `no_tool_call`, the executor's first turn that ends without a tool call, or `pattern` |
| `gate_trigger_pattern` | unset | Regex for the `pattern` trigger, searched rather than anchored. Required and non-empty under `pattern`; setting it under `no_tool_call` is a startup error |
| `max_reviews` | `1` | Reviews allowed per session. Must be at least `1`. A request without `x-claude-code-session-id` counts as a session of its own, so sessionless callers never share one budget |
| `gate_stall_turns` | `0` | Reviews one turn as a mid-task checkpoint once the conversation carries this many assistant turns. `0` turns it off |
| `gate_min_tool_results` | `0` | Tool results a conversation needs before a `no_tool_call` turn is reviewable |
| `advisor_max_tokens` | `2048` | Output-token ceiling on each review. Must be at least `1` |
| `advisor_temperature` | unset | Sampling temperature for reviews. Omitted from the review request when unset |
| `transcript_max_chars` | `200000` | Cap on the transcript sent to the advisor; a longer one is trimmed from the middle. Must be at least `256` |
| `fail_open` | `true` | When a review fails, serve the held turn. `false` fails the request with a `502` instead — also when the review was never sent because the session spent `max_judge_calls`; the failed review is still counted under its outcome (e.g. `upstream_error`, `timeout`), or as `budget_exhausted` when `max_judge_calls` refused it |
| `reviewer_system_prompt` | packaged prompt | Replaces the APPROVE/REDO reviewer prompt |
| `redo_feedback_prefix` | packaged prompt | Replaces the text placed in front of a REDO plan fed back to the executor |

The six [per-call bounds](#per-call-bounds) go on `[models.router]`.
`executor_target` may be a **passthrough** route, although `advisor_target` may
not. While the session has review budget, every executor turn is held — see
[buffered turns](#buffered-turns-escalation-and-advisor).

#### Buffered turns: escalation and advisor

A **gated** turn — escalation's weak turn before the latch, a strong turn its
return policy judges, or an advisor executor turn while the session has review
budget — is made first, held, and
served only once the verdict is in, with response headers committed only when
the replay starts. Every other turn streams exactly as before. How the caller's
mode is kept, what counts as a complete turn, and what holding costs are in the
[routing overview](/guides/routing/#held-turns).

`x-gateway-route-source` — and the `source` label on
`shunt.router.decisions` — says what happened:

| Source | Entry | Meaning | Delivery |
| :-- | :-- | :-- | :-- |
| `escalation_weak` | escalation | The judge let the weak turn through: it declined, or the escalate streak is still below `confirmations`. Also a cooldown turn after a forced return, which is not judged | Replayed |
| `escalation_latch` | escalation | The session latched, on this turn or earlier, so the strong target served the turn | Live |
| `escalation_strong` | escalation | With a return policy, the strong turn was held and judged. It is served whatever the verdict | Replayed |
| `escalation_fallback` | escalation | The weak turn failed or was cut before its terminal marker, or its upstream refused it as too long for its context window, so the strong target served the turn. With a return policy, also a held strong turn that was cut before it completed, served by the weak target. The judge was not called | Live |
| `classifier_fail_open` | escalation | The judge failed after a complete held turn, weak or strong, so that turn was served | Replayed |
| `advisor_approve` | advisor | The executor turn was reviewed and approved | Replayed |
| `advisor_pass` | advisor | The executor turn was served without a review: it did not trip the gate — it ends in a tool call, for example — or no review could be reserved | Replayed |
| `advisor_fail_open` | advisor | The review failed after a complete executor turn, so the turn was served | Replayed |
| `advisor_redo` | advisor | The reviewer said REDO. The discarded turn was never sent; this is the executor's re-run | Live |
| `advisor_exhausted` | advisor | The session's `max_reviews` is spent, or its advisor has failed three consults (a failed consult refunds `max_reviews`), so the executor streams with no buffering | Live |
| `gated_error` | either | The gated turn could not be served — see below | Error |

**When something fails:**

| What fails | `escalation` | `advisor` |
| :-- | :-- | :-- |
| The gated turn crosses a `gated_*` bound, or ends before its terminal marker | Discarded before any header is sent; the strong target serves the turn live (`escalation_fallback`). For a held strong turn it is the weak target; the turn is not counted and the next one starts on `strong_target` | Discarded before any header is sent; the request fails with a gateway-owned `502` in the Anthropic error shape (`gated_error`). It is not a REDO and not a failover attempt: the upstream already answered `2xx` |
| The gated call's upstream refuses the turn as too long for its context window: a `400` whose `error.message` — or, when the message does not match, the whole raw body, JSON or not — contains `prompt is too long`, `maximum number of tokens`, `context window`, or `context length` | The strong target serves the turn live (`escalation_fallback`). For a held strong turn, relayed unchanged (`gated_error`) | Relayed unchanged (`gated_error`), so the client can compact |
| The gated call's upstream answers with any other error status | Relayed to the client unchanged, as a live turn's would be, with the upstream's `retry-after` (`gated_error`), including when a `chatgpt_oauth` account pool ran out of accounts | Relayed unchanged (`gated_error`) |
| The judge or review fails after a complete turn — a timeout, an oversized or unparseable reply, an upstream error, or `max_judge_calls` spent | The held turn is served (`classifier_fail_open`). A held strong turn is also counted and restarts the run of release verdicts. A strong turn due for judging that starts with `max_judge_calls` already spent is not held: it streams live (`escalation_latch`), counted as `budget_exhausted` | With `fail_open = true`, the executor turn is served (`advisor_fail_open`); with `fail_open = false`, the request fails with a gateway-owned `502` (`gated_error`), including when `max_judge_calls` refused the review — the failed review is still counted under its outcome (e.g. `upstream_error`, `timeout`), or as `budget_exhausted` when `max_judge_calls` refused it |

#### `type = "auto"`

Upstream's stage-router preset: `picker = "efficient_first"` and
`confidence_threshold = 0.5`, with every other stage key at its shunt default.
Only the two targets are accepted beside `type`; set any other stage key and use
`type = "stage_router"` instead. That includes `[models.router.classifier]` and
the per-call bounds — the preset carries no judge, and a classifier table on an
`auto` entry is a startup error.

```toml
[[models]]
id = "claude-quick"

[models.router]
type = "auto"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `auto` |
| `capable_target` | ✅ required | As for `stage_router` |
| `efficient_target` | ✅ required | As for `stage_router` |

#### `type = "random"`

A weighted split across two or more targets — a canary aid. By default one
Claude Code session stays on one arm.

```toml
[[models]]
id = "claude-canary"

[models.router]
type = "random"
targets = ["claude-sonnet-4-6", "gpt-5.6-terra"]
weights = [9, 1]
# seed = 0
# affinity = "session"
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `random` |
| `targets` | ✅ required | Model ids to split across |
| `weights` | equal | One positive-or-zero weight per target; a weight of `0` disables that target. Each weight must be finite, and so must their sum — a list that overflows to infinity is rejected at load |
| `seed` | `0` | Hash salt under `session` affinity; the draw seed under `request` affinity |
| `affinity` | `session` | `session` keeps one session on one arm; `request` draws per request |

Under `affinity = "session"` the arm is `sha256(seed ‖ model ‖ session id)`
scaled into the weight range; a request with no `x-claude-code-session-id` takes a
fresh weighted draw. Session affinity is stickiness, not access control. Surfaces
with no request body report the first target with a positive weight. See the
[routing overview](/guides/routing/#random).

#### `type = "noop"`

Answers without calling any upstream: an empty terminal assistant message in the
caller's own mode. For `stream: true` that is a valid SSE sequence
(`message_start`, `message_delta` with `stop_reason: "end_turn"`,
`message_stop`); otherwise one Message JSON object. `count_tokens` answers
`input_tokens: 0`. The route is authenticated exactly like any other, so this is
not an unauthenticated hole — it is a smoke test for client wiring that proves
the inbound path end to end without spending a token.

```toml
[[models]]
id = "claude-noop"

[models.router]
type = "noop"
```

`type` is the only key it accepts.

#### `type = "prefill_router"`

A learned router. Upstream's own classifier scores the latest text user turn
and picks one of the entry's targets, running its model in this process rather
than calling a judge upstream.

**This one needs a build that has it.** `prefill_router` is compiled in only
behind the `prefill-router` cargo feature, which is **off by default** and
which the release workflow never enables — so no release binary and no
Homebrew install has it. Build from source:

```sh
cargo build --release --features prefill-router          # add ,ui for the dashboard
```

The config below parses in every build. What differs is the load: on a binary
without the feature the load fails, so `shunt check` reports it rather than the
gateway starting without the algorithm it was configured for. That feature
error comes ahead of every other complaint about the table, so the key-level
rules (a blank target, an empty `checkpoint`, a non-positive `max_length` or
`batch_size`) are what a build with the feature on reports.

```text
models entry <id> router type = "prefill_router" is not compiled into this binary: it needs the `prefill-router` cargo feature, which is off by default and absent from release binaries; build from source with `cargo build --features prefill-router` (docs/routing-algorithms.md)
```

```toml
[[models]]
id = "claude-learned"

[models.router]
type = "prefill_router"
targets = ["claude-sonnet-4-6", "claude-opus-4-8"]
checkpoint = "/models/router.pt"
# device = "cpu"
# cache_dir = "/var/cache/huggingface"
# max_length = 2048
# batch_size = 32
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `prefill_router` |
| `targets` | ✅ required | Model ids to choose between, in the checkpoint's head order |
| `checkpoint` | ✅ required | Path to the tensor-only router checkpoint; a relative path resolves against the process working directory |
| `device` | auto-detected | Torch device the router runs on — `cpu`, `cuda`, `cuda:0` |
| `cache_dir` | — | Hugging Face cache directory for the encoder and its tokenizer |
| `max_length` | `2048` | Maximum tokenized encoder input length; longer input is truncated. Must be greater than `0`. Unset leaves upstream's own default |
| `batch_size` | `32` | Maximum prompts per encoder forward pass. Must be greater than `0`. Unset leaves upstream's own default |

**What the operator has to supply.** The feature embeds Python through PyO3,
so the build links libpython and the running gateway needs `torch`,
`transformers`, `numpy`, and `accelerate` importable in the interpreter it
embedded — set `PYO3_PYTHON` at build time to that interpreter (3.10 or newer,
with a shared libpython) rather than letting PyO3 take the first `python3` on
`PATH`. It also needs a router checkpoint: Switchyard v0.5.0 ships no
checkpoint, exporter, or encoder assets, so obtaining or training a compatible
one is the operator's job. When either is missing the gateway refuses to
start, and a hot reload that hits the same problem is refused with the running
config left in place:

```text
models entry <id> router type = "prefill_router" failed to load: <upstream error>
```

A reload rebuilds the router, and the per-session affinity lives inside it, so
a reload forgets which target each session was on.

**Admission comes first.** The router is driven only after `[server.auth]` and
the gateway's managed-model policy have admitted the request. Inbound
authentication ranges over every target the entry names rather than the one it
will pick, so a caller must authenticate if any target injects a credential;
the managed-model policy checks the requested id alone, so `availableModels`
lists this id and never its private targets. A caller either gate refuses
therefore triggers no inference and seeds no affinity for the session id it
sent.

Read the first half of that as the condition it is. An entry whose targets are
*all* passthrough injects no credential anywhere in its envelope, so inbound
authentication has nothing to demand and admits every caller — including an
anonymous one, which then drives the router. If the drive itself is what you
mean to protect, give the entry a credential-injecting target; neither
`[server.auth]` nor gateway login gates an all-passthrough entry.

**How a turn is decided.** Only `user` and `assistant` roles and only `text`
and `tool_result` blocks are handed to the algorithm; it scores the latest text
user turn, and treats a message whose blocks are all `tool_result` as a tool
continuation rather than a new human turn. Session identity comes from
`x-claude-code-session-id`, plus `x-claude-code-agent-id` for a delegated
child, so a continuation reuses the turn's decision instead of re-running
inference; a caller that sends neither falls back to upstream's hash of the
first user message. Inference runs on a blocking worker, one prediction at a
time per entry. `count_tokens` probes are decided the same way, and on a
continuation that is an affinity hit rather than an inference.

`x-gateway-route-source` — and the `source` label on
`shunt.router.decisions{algorithm="prefill_router"}` — reports which of the
three happened:

| Source | Meaning |
| :-- | :-- |
| `prefill` | The router decided the turn, by inference or by session affinity |
| `prefill_fail_open` | The routing call errored, so the request went to the default target: upstream's rule is the first entry in `targets` |
| `prefill_default` | A surface with no request body — `/v1/models` discovery, `GET /routes`, model resolution — has no turn to score, so it reports the first target |

`GET /routes` lists the entry with `algorithm: "prefill_router"` and its
targets. The `shunt.stage_router.*` metrics stay the signal-only router's and
never gain prefill rows.

#### Validation

A target that is itself a router, a blank target, a threshold outside
`(0.0, 1.0]`, a `recent_turn_window` of `0`, a router **id** ending in `[1m]` or
`[1M]`, a duplicate `[[models]]` id where either entry carries a router table, a
`type` this build does not implement, or the same entry also declaring
`[models.upstream_model]` is a startup error. On a `prefill_router` entry an
empty `targets`, the same target listed twice, a blank `checkpoint`, and a
`max_length` or `batch_size` of `0` are startup errors too — those are what a
build with the feature **on** reports, because a build without it refuses the
entry by naming the missing cargo feature before any of them is reached; and
repeated targets are compared after the trailing `[1m]`/`[1M]` hint is stripped
like every other target comparison. Two map-less entries may otherwise
share an id, but a router names a routing policy rather than discovery metadata,
so a duplicate would leave two policies for one id. Target ids are compared
after the trailing `[1m]`/`[1M]` hint is stripped, the same way routing matches
them — so a target resolving to any entry that carries its own router is
rejected whatever the two types are, which is what keeps resolution one hop. A
[`[models.router.classifier]`](#modelsrouterclassifier-optional) target is held
to that same one-hop rule and to two more checks:
`classifier.base_threshold` is range-checked exactly like
`confidence_threshold`, and the judge must not resolve to a passthrough route
— a target whose effective chain contains a passthrough upstream is a startup
error, because the caller's credential is stripped from a judge call and a
passthrough route has nothing else to run on. `auth = "none"` is accepted: an
endpoint that needs no credential is not the same as one whose credential went
missing. Any of the
six [per-call bounds](#per-call-bounds) set to `0` is a startup error naming
the key.

Four shapes warn instead of failing the load, each because it has a coherent
operator intent: a target that matches no explicit route (it still resolves
through `server.default_provider` like any other unmatched id, and this warning
now covers every router type), `capable_target` and `efficient_target` resolving
to the same id (both tiers deliberately flattened onto one model), a
`deescalate_threshold` below `confidence_threshold` (de-escalation made the
easier direction, which a cost-first deployment may want), and a `[[routes]]`
entry naming the router's own id (inert, since the router decides that id's
destination). A `[[route_prefixes]]` entry the id merely starts with is **not**
reported — it still serves every other id matching it. Each is emitted once per
load — and a hot reload is a load, so a config left unfixed warns again on each
one.

### `[models.subagents]` (optional)

An overlay for **delegated work** on any `[[models]]` entry: one with a
`[models.upstream_model]` map, one with a `[models.router]` table, or a map-less
id that resolves through `[[routes]]`. A `Task` sub-agent, a hook agent, or a
workflow sub-agent requesting the id is diverted to the overlay's target; the
parent session's own turns never see the table. See the
[Subagent Routing guide](/guides/subagents/).

```toml
[[models]]
id = "claude-opus-4-8"

[models.upstream_model]
anthropic = "claude-opus-4-8"

[models.subagents]
type = "passthrough"
target = "claude-haiku-4-5"
by_type = { Explore = "claude-haiku-4-5", fork = "claude-sonnet-4-6", teammate = "claude-sonnet-4-6" }
```

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `type` | ✅ required | `passthrough`, the fixed form above, or [`llm_classifier`](#subagents-type--llm_classifier), where a judge picks the child's target |
| `target` | ✅ required (`passthrough`) | Model id a delegated turn goes to when `by_type` names nothing for its agent type — and where every delegated turn goes when the agent-type header is not sent |
| `by_type` | `{}` | Agent type → model id, keyed on the literal `x-claude-code-agent-type` value |

**What counts as delegated work.** A request whose `x-claude-code-request-class`
is `subagent` or `workflow`; when that header is absent, a request carrying a
non-blank `x-claude-code-agent-id`. `main`, `compaction`, and `auxiliary` never
take the overlay, and `by_type` needs the client to set
`CLAUDE_CODE_GATEWAY_HINT_HEADERS=1` — see
[what counts as delegated work](/guides/subagents/#what-counts-as-delegated-work).

**`by_type` keys** are matched exactly, case included, against the literal
`x-claude-code-agent-type` values listed in the
[Subagent Routing guide](/guides/subagents/#the-passthrough-form). A blank key, or one carrying whitespace, is a
startup error: it could never match.

**Targets** are ordinary public model ids under the same one-hop rule as router
targets: `target` and every `by_type` value must not resolve, after the trailing
`[1m]`/`[1M]` hint is stripped, to an entry carrying its own `[models.router]` or
`[models.subagents]` table — and a router target may not resolve to an entry
carrying this overlay. A blank target, an overlaid id ending in `[1m]` or `[1M]`,
and a duplicate `[[models]]` id where either entry carries the table are startup
errors. A target matching no explicit route warns at load, as a router target
does, and still resolves through `server.default_provider`.

**No state.** The target is a function of the config and the request's headers
alone: no session pin, no store, no judge call. A diverted turn reports
`x-gateway-route-source` `subagent_type` for a `by_type` hit and `subagent` for
the `target` fallback, and is counted under `algorithm = "subagents"`. Surfaces
with no request never resolve the overlay's diverted target, and the overlay is
never listed in the `GET /routes` `routers` array.

#### subagents `type = "llm_classifier"`

The overlay's second form: instead of a fixed target, a judge reads the
delegated task and names the group that serves it. Only `mode = "custom"`
exists here — `mode = "capability"` is a startup error — and the keys are the
`custom` mode's, described in full [above](#type--llm_classifier). See the
[Subagent Routing guide](/guides/subagents/#the-llm_classifier-form).

```toml
[models.subagents]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
classify_trigger = "new_session"
max_output_tokens = 64
prompt = """
Select exactly one target for the delegated task.

- Select "capable" for code review, critique, auditing, or correctness analysis.
- Select "efficient" for implementation, research, explanation, and other delegated work.

Return only JSON matching the response schema.
"""
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

Three rules differ from the `[models.router]` form:

- **`classify_trigger` defaults to `new_session`,** and `user_turn` is
  rejected.
- **`message_hash_fallback` must be `false`.** The classification is keyed on
  `(session, agent)`.
- **The parent is never classified.** A turn that is not delegated work resolves
  the entry as if the table were absent, and makes no judge call.

The six [per-call bounds](#per-call-bounds) go on this table, since it is the
one making the calls. The judge is held to the same rules as any other: one hop
and no passthrough route.

## `[decision_models.<name>]` (optional)

A **decision model** answers a router's question with a probability for each of a fixed
set of choices. It only judges: it never answers a turn and is not listed in
`/v1/models`. Only the judge of a [`composite`](#type--composite) router or of an
[`llm_classifier` in `mode = "capability"`](#type--llm_classifier) may name it. Any
other use fails the load. The
[LLM Classifier guide](/guides/llm-classifier/#use-a-decision-model-as-the-judge)
explains how it routes and what it receives.

```toml
[decision_models.decide]
endpoint = "https://openrouter.ai/api/v1/decisions"
api_key_env = "DECISION_API_KEY"
model = "inception/mercury-decide:free"
```

| Key | Required | Meaning |
| :-- | :-- | :-- |
| `endpoint` | ✅ | Full URL of the service's decision route. `https`, or `http` on a loopback host, without userinfo |
| `api_key_env` | ✅ | Environment variable that holds the service's key. Read on each call and sent as `Authorization: Bearer`. The name must not contain `=` |
| `model` | ✅ | Model name sent to the service |

A judge writes `<name>`, with or without the `[1m]` hint. The name itself must not be
empty or end in `[1m]`, and must not equal a provider name, a `[[models]]` id, or a
`[[routes]]` model. The service must speak the System One format. Calls to an `http`
loopback endpoint bypass the host proxy, and no call follows a redirect.

For [admission](/guides/routing/#judge-calls), a decision model counts as a judge that
uses a gateway credential.

### The `decision` table

`[models.router.decision]` on a `capability` classifier, or
`[models.router.classifier.decision]` on a composite router. It is optional. Beside a
chat-model judge it fails the load, even when empty.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `cutoff` | `0.6` on `capability`, `0.92` on `composite` | From `0` to `1`. The turn is capable when the compared probability is strictly above it |
| `instructions` | packaged | Replaces the default instructions |
| `choices` | `capable` and `efficient` | Array of `{ id, description }`. Must not be empty, and ids must not repeat |
| `apply_cutoff_to` | `capable` | The choice whose probability is compared with `cutoff`. Must name a choice |

The default question asks whether the task should start with the capable or the
efficient model, aiming for higher whole-task success first and lower total cost
second. Custom `choices` without a `capable` id need `apply_cutoff_to`:

```toml
# On a composite router, write [models.router.classifier.decision].
[models.router.decision]
cutoff = 0.7
instructions = "Pick the kind of model this task needs."
apply_cutoff_to = "hard"
choices = [
  { id = "hard", description = "The task needs the more capable model." },
  { id = "routine", description = "The efficient model can complete the task." },
]
```

[Per-call bounds](#per-call-bounds) `judge_timeout_ms`, `judge_max_response_bytes`, and
`max_judge_calls` apply to a decision call.

## `[store]` (optional)

An optional transactional store for pool quota, gateway refresh tokens, and spend limits plus their audit trail, on SQLite or PostgreSQL. Without the table nothing changes: those three subsystems keep their JSON `state_path` snapshots and restore paths exactly as before. With it, the store replaces the snapshots, and each existing snapshot is imported once. The full behavior is in [`docs/store.md`](https://github.com/pleaseai/shunt/blob/main/docs/store.md). To move existing snapshots into a store, follow [Migrating to the Store](/guides/store-migration/). `[store]` is restart-only: changing it on a config reload logs a warning and takes effect after a restart.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `backend` | — (required) | `"sqlite"` or `"postgres"`. `"postgres"` needs a build with the `store-postgres` Cargo feature: prebuilt release binaries have it; `cargo build` and `cargo install` do not (build with `--features store-postgres`). Without the feature, config load fails and names it |
| `url` | — (required) | SQLite: a file path (used as written) or a `sqlite:` / `sqlite://` URL (its path is percent-decoded, so `sqlite:///data/my%20store.db` opens `/data/my store.db`); SQLite `file:` URIs, URL query options (`?...`), and an in-memory database are rejected at config load. PostgreSQL: a `postgres://` URL. Redacting secret — renders as `[redacted]` in diagnostic output; see [Secret references](#secret-references) |
| `max_connections` | `4` | PostgreSQL pool size, at least `1`. Rejected for SQLite, which always uses one connection |
| `password_env` | unset | PostgreSQL only: name of an environment variable holding the password. Used only when the URL has no password (in the userinfo or as `?password=`); if it is needed and the variable is unset or empty, startup fails |
| `allow_insecure_remote_tls` | `false` | Accept a PostgreSQL host that is not `localhost`, a loopback IP, or a unix socket without `sslmode=verify-full`. Logs a warning |
| `hold_stale_seconds` | `30` | Seconds without a heartbeat after which the instance hold is stale and the next process may take it over. At least `3`; the holder renews it every `hold_stale_seconds / 3` seconds |

**TLS rule.** A non-loopback PostgreSQL host requires `sslmode=verify-full` in the URL unless `allow_insecure_remote_tls = true`; otherwise config load (and `shunt check`) fails. The rule judges the host and `sslmode` that sqlx parses from the URL, so `?host=` and `?hostaddr=` cannot bypass it. The TLS client verifies against the bundled Mozilla root set, not the operating-system store; for a private CA add `sslrootcert=/path/ca.pem` to the URL.

**SQLite file.** A missing file is created with mode `0600` at boot (the `-wal` and `-shm` sidecars inherit it); an existing file keeps its mode. shunt opens one connection in WAL mode.

**Durability.** Spend limits and gateway refresh tokens are written synchronously, before the admin API call or the token response returns. Pool quota is written behind, every 15 seconds and once more at graceful shutdown, so a hard crash can lose up to the last 15 seconds of quota; quota is re-derived from upstream responses.

**Import once.** On the first boot the pool, gateway (`[server.gateway]` configured), and spend (`[server.spend]` configured) snapshots named by their `state_path` (the gateway and spend defaults apply) are copied into the store in one transaction per subsystem, together with a record that it happened. A subsystem that has a record never re-imports, even if its data was since deleted, and a snapshot that appears later is ignored. shunt never modifies the snapshots; it writes a `<state_path>.imported` sidecar beside each imported one. A malformed or version-mismatched snapshot fails the boot, naming the subsystem and the file, and imports nothing for that subsystem. With a store attached, `state_path` is only an import source.

**Rolling back.** Import is a copy, not a sync. Removing `[store]` later starts from the snapshot as of import time, which can bring back sessions revoked and undo spend-limit changes made in the store since. A store-less boot that loads a snapshot still identical to the imported one logs a warning saying so; the warning stops once that boot rewrites the file.

**One process per store.** The store carries an instance hold. A second `shunt run` against a live hold exits non-zero, naming the holder (`{HOSTNAME}:{pid}`) and how long ago it last renewed. On PostgreSQL, a second process that cannot lock the hold row within 5 s, because a transaction left open (usually by a backend whose client is gone) holds it, exits with a lock-timeout error instead. A hold not renewed for `hold_stale_seconds` is taken over and the takeover is logged, so after a crash a restart can be refused for up to that long. If a running process finds its hold taken, it refuses further store writes but keeps serving proxied requests. Graceful shutdown releases the hold.

**When a store write fails.** The proxy path never waits on the store. An admin spend-limit change that cannot be written returns the usual Anthropic-shaped `500`, and nothing changes. On the gateway `/oauth/token` endpoint, issuing a token (device grant) or rotating a refresh token that cannot be written returns `503` `{"error":"temporarily_unavailable"}` with `Cache-Control: no-store`, and the rotation is rolled back so the client's retry still works; a device-grant issue that fails after the grant was consumed means that user restarts the login. A replayed (already rotated) token still gets `401` `invalid_grant` and its family stays revoked; if the store cannot record that revocation, it is written by the next successful store write or the next 15 second flush, and is lost if the process crashes first. Every failed write increments the `shunt.store.write_failures` counter (`subsystem` = `pool`, `spend`, or `gateway`).

**`shunt check`.** With `[store]`, [`shunt check`](/reference/cli/#shunt-check) opens the store read-only and reports its schema version; it never migrates, modifies the database, or creates a missing SQLite file (SQLite may create or remove the `-wal` / `-shm` sidecar files while inspecting a WAL database).

**Security.** The store holds refresh-token hashes (SHA-256, never the raw token) and the identity each was issued to, and the spend audit trail — restrict database access and backups.

```toml
# SQLite (always available)
[store]
backend = "sqlite"
url = "/var/lib/shunt/shunt.db"

# PostgreSQL (needs the store-postgres feature)
# [store]
# backend = "postgres"
# url = "postgres://shunt@db.example.com:5432/shunt?sslmode=verify-full"
# password_env = "SHUNT_STORE_PASSWORD"
# max_connections = 4
```

## `[sentry]` (optional)

Opt-in error reporting to your own Sentry project. Off unless `dsn` is set; independent of `[otel]`. Reports gateway-owned diagnostics — fatal gateway startup/serve errors, panics, and `error`-level log events (`warn`/`info` as breadcrumbs, message only) — plus, unconditionally once `dsn` is set, an error/warning event whenever an upstream provider itself returns a failure: `error` for a 5xx response, `warning` for 429/529 (rate limit/overload), each tagged with `model`, `provider`, and `upstream_status` only. A streaming request that answers `200` and then fails mid-stream — an `event: error` frame, or the connection cut before a terminal event — also reports an event (`error`/`warning` respectively), tagged with `model`, `provider`, and `outcome`, and marks the request span `otel.status_code = error` (issue #287). A cut additionally carries a `cut_kind` tag saying which kind it was — `eof` (the body simply ended), `transport_error` (the body read failed), or `marker` (shunt had already detected the cut and synthesized a completion so the client stream stayed well-formed) — and every mid-stream event carries diagnostic context: how many SSE events and body bytes reached the client, the last event type seen, elapsed and time-to-first-token in milliseconds, and, for a `transport_error`, the upstream error's message (issue #310). These events are rate-limited in-process to a handful per minute, so one client retrying a cut stream cannot flood the project. Each combination of provider, model, and failure kind gets its own budget, and the three cut kinds count separately from each other and from an error-event failure — so a burst of `eof` cuts cannot hide a `transport_error` on the same model. A suppressed run is reported as a `suppressed_count` on the next event that gets through. The `shunt.stream_outcome` metric is never throttled. Request/response bodies, headers, and credentials are never sent. Metrics and tracing are each a further, separate opt-in.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `dsn` | — | Sentry project DSN. Empty disables; an invalid DSN is a startup error. Redacting secret — renders as `[redacted]` in diagnostic output; see [Secret references](#secret-references). |
| `environment` | — | Optional environment tag on reported events |
| `metrics` | `false` | Also send usage metrics — the gateway metric series documented in the OpenTelemetry guide (aggregates only) |
| `traces_sample_rate` | `0.0` | Also send performance traces: the per-request span becomes a Sentry transaction, head-sampled at this rate in `[0.0, 1.0]`. `0.0` sends no spans; out of range is a startup error. |
| `include_session_id` | `false` | Attach the client session id to request spans sent to Sentry |

## `[otel]` (optional)

Opt-in OpenTelemetry (OTLP/HTTP) export of traces, metrics, and logs to your own collector ([details](/guides/opentelemetry/)). Off unless `endpoint` is set; independent of Sentry.

| Key | Default | Meaning |
| :-- | :-- | :-- |
| `endpoint` | — | OTLP/HTTP base URL (e.g. `http://localhost:4318`); shunt appends `/v1/{traces,metrics,logs}`. Empty disables; a non-`http(s)` URL is a startup error. |
| `service_name` | `shunt` | `service.name` resource attribute (takes precedence over `OTEL_SERVICE_NAME`) |
| `environment` | — | Optional `deployment.environment.name` |
| `sample_ratio` | `1.0` | Head-based trace sampling in `[0.0, 1.0]`; out of range is a startup error |
| `traces` | `true` | Export the per-request `proxy_request` span |
| `metrics` | `true` | Export the gateway metric series documented in the OpenTelemetry guide |
| `logs` | `true` | Export `tracing` log events (stderr logs unaffected) |
| `include_session_id` | `false` | Attach the client session id to request spans |

## `[otel.headers]` (optional)

Extra headers on every OTLP request (e.g. a hosted-collector token). Merged under the standard `OTEL_EXPORTER_OTLP_HEADERS`. Each header value is a redacting secret and renders as `[redacted]` in diagnostic output; see [Secret references](#secret-references).

| Key | Meaning |
| :-- | :-- |
| any | Header name → value, e.g. `authorization = "Bearer <token>"` |

## Routing precedence

On a delegated turn, a matching `[models.subagents]` overlay → a matching `[models.router]` entry → a matching `[models.upstream_model]` entry → exact `[[routes]]` match → `[[route_prefixes]]` prefix match → `server.default_provider`.

The overlay comes first, and only for delegated work: a `Task` child's request
for an overlaid id is diverted to the overlay's target before the entry's own
router or map is consulted, while the parent's own turns — and `compaction` and
`auxiliary` — resolve the entry as if the table were absent. Everything below is
what they, and every id carrying no overlay, resolve through.

The router comes next because it is matched on the `[[models]]` entry itself: a
request for a router-backed id is answered by the router, which picks a tier and
resolves **that target** through the rest of the ladder — so the target, not the
router id, is what a `[[routes]]` entry should name. An exact entry naming the
router id is never consulted and warns at load. A `[[route_prefixes]]` entry is
unaffected: the router takes only its own id out of that prefix's reach.
