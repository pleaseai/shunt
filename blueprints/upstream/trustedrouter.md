# shunt blueprint: TrustedRouter

You are a coding agent adding the TrustedRouter gateway to an operator's shunt gateway. Follow these steps; verify each before moving on.

## Prerequisites

- Confirm `shunt` is installed and `shunt --help` runs.
- Confirm the operator has a TrustedRouter API key (https://trustedrouter.com/console/api-keys).

## Locate the config

Honor an explicit `--config` path first. Otherwise, shunt probes `shunt.toml`, then `shunt.yaml`, then `shunt.yml` in the current directory, `$XDG_CONFIG_HOME/shunt/` (normally `~/.config/shunt/`), and Homebrew's `etc/` directory. Edit the active file. If none exists, create `./shunt.toml`. Do not replace or weaken existing entries.

## Add the upstream

The `trustedrouter` preset supplies `kind = "responses"`, `base_url = "https://api.trustedrouter.com/v1"`, and API-key auth from `TRUSTEDROUTER_API_KEY`:

```toml
[[upstreams]]
name = "trustedrouter"
provider = "trustedrouter"
```

When replacing the built-in provider set with `[[upstreams]]`, keep an `anthropic` passthrough upstream unless the operator intentionally changes `server.default_provider`.

Do not add `[[upstreams]]` to a file that already declares the legacy `[providers.*]` table form: `shunt check` rejects a file that mixes the two. In that case, stop and ask the operator whether to migrate the file to `[[upstreams]]` first.

## Credentials

Export the key in the environment that launches shunt:

```bash
export TRUSTEDROUTER_API_KEY='...'
```

Never write, print, log, or commit the key.

## Optional model routing

```toml
[[models]]
id = "claude-gpt-5-4-via-trustedrouter"
display_name = "GPT-5.4 (via TrustedRouter)"

[models.upstream_model]
trustedrouter = "openai/gpt-5.4"
```

TrustedRouter serves models from many vendors under `vendor/model` ids such as `openai/gpt-5.4`, `deepseek/deepseek-v4-flash`, or `z-ai/glm-5.3`. Verify the id against `https://api.trustedrouter.com/v1/models` (public, no key) before routing. Claude Code appends its `[1m]` context-window hint to the inbound model id, never to `upstream_model` values; shunt strips the hint from inbound requests before route matching.

## Claude models over the Messages API

Skip this unless the operator wants Claude models through TrustedRouter. Its Messages endpoint takes Claude models only, and shunt forwards those requests without translating them. Add a second upstream with the same key and route `anthropic/claude-*` ids to it:

```toml
[[upstreams]]
name = "trustedrouter-claude"
kind = "anthropic"
base_url = "https://api.trustedrouter.com"
auth = { mode = "api_key", env = "TRUSTEDROUTER_API_KEY" }

[[route_prefixes]]
prefix = "anthropic/claude-"
provider = "trustedrouter-claude"
```

## Validate

Run `shunt check` in the same environment as the key and continue only after it prints `config ok`. Start `shunt run`, send one minimal `/v1/messages` request for a routed model, and confirm `x-gateway-upstream` is `trustedrouter`, or `trustedrouter-claude` for a Claude model sent over the Messages API.

## Safety rules

- Keep credentials in the process environment or a secret manager.
- Preserve unrelated configuration and security controls.
- Make the smallest reversible edit and report exactly what changed.
