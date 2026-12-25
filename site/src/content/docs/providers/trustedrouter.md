---
title: TrustedRouter
description: Route mapped models to the TrustedRouter Responses endpoint with a TRUSTEDROUTER_API_KEY.
---

**TrustedRouter** is an OpenAI-compatible LLM gateway. One API key gives access to models from
many vendors. The built-in `trustedrouter` preset supplies `kind = "responses"`,
`base_url = "https://api.trustedrouter.com/v1"` (shunt appends `/responses`), and API-key auth from
`TRUSTEDROUTER_API_KEY`: shunt translates Claude Code's Messages request into the Responses API and
translates the reply back. For Claude models you can use TrustedRouter's **Anthropic Messages**
endpoint instead, without translation — see [Claude models](#claude-models).

## Quick start

Let a coding agent wire it up for you — `shunt add` prints an embedded setup blueprint (offline and read-only; the agent edits the config, the command never does):

```bash
shunt add upstream trustedrouter --print | claude
```

Or follow the manual steps below.

## Configure the upstream

```toml
[[upstreams]]
name = "anthropic"
provider = "anthropic"   # keep Anthropic as the default for unrouted models (e.g. claude-*)

[[upstreams]]
name = "trustedrouter"
provider = "trustedrouter"

[[routes]]
model = "openai/gpt-5.4"
provider = "trustedrouter"
```

Ordered `[[upstreams]]` replace shunt's built-in providers, so the config must declare the
`anthropic` default it still falls back to (`server.default_provider` defaults to `anthropic`).

## Credentials

```bash
export TRUSTEDROUTER_API_KEY='...'
```

Create a key at [trustedrouter.com](https://trustedrouter.com/console/api-keys?utm_source=shunt). Never write the key into the
config. `shunt check` validates the config's structure but does not read the key's value — if
`TRUSTEDROUTER_API_KEY` is unset, the first request routed to `trustedrouter` returns an
authentication error.

## Models

Model ids are `vendor/model`. The [model list](https://api.trustedrouter.com/v1/models) is public and
needs no key; any chat model in it works. Some example ids:

| Model id | Notes |
| :-- | :-- |
| `openai/gpt-5.4` | OpenAI model |
| `deepseek/deepseek-v4-flash` | DeepSeek model |
| `z-ai/glm-5.3` | Z.ai model |
| `moonshotai/kimi-k3` | Moonshot AI model |

Check the live list before routing a new id. Select a routed id in Claude Code via
`ANTHROPIC_MODEL`, `ANTHROPIC_CUSTOM_MODEL_OPTION`, or a subagent's `model:` frontmatter. To
surface an entry in the `/model` picker instead, advertise a `claude`-prefixed alias with a
`[models.upstream_model]` map — see [Model Discovery](/guides/model-discovery/).

## Claude models

TrustedRouter's Messages endpoint (`/v1/messages`) takes Claude models only. shunt forwards those
requests as-is, so to route Claude models there, add a second upstream with the same key:

```toml
[[upstreams]]
name = "trustedrouter-claude"
kind = "anthropic"
base_url = "https://api.trustedrouter.com"
auth = { mode = "api_key", env = "TRUSTEDROUTER_API_KEY" }

[[routes]]
model = "anthropic/claude-sonnet-5.5"
provider = "trustedrouter-claude"
```

## Verify

```bash
shunt check    # -> config ok
shunt run
curl -sSi http://127.0.0.1:3001/v1/messages \
  -H 'anthropic-version: 2023-06-01' \
  -H 'content-type: application/json' \
  -d '{"model":"openai/gpt-5.4","max_tokens":16,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

Confirm the response's `x-gateway-upstream` header names `trustedrouter`, then
[point Claude Code at shunt](/guides/connect-claude-code/).
