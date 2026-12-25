---
title: MartLLM
description: Route mapped models to the MartLLM Messages endpoint with a MARTLLM_API_KEY.
---

**MartLLM** is an LLM gateway with OpenAI-compatible and **Anthropic Messages** endpoints. One API
key gives access to models from many labs (Claude and GPT chat models are not offered). Because it serves
`/v1/messages`, shunt forwards Claude Code's Messages request as-is and injects the key. The
built-in `martllm` preset supplies `kind = "anthropic"`, `base_url = "https://api.martllm.com"`,
and API-key auth from `MARTLLM_API_KEY`.

## Quick start

Let a coding agent wire it up for you — `shunt add` prints an embedded setup blueprint (offline and read-only; the agent edits the config, the command never does):

```bash
shunt add upstream martllm --print | claude
```

Or follow the manual steps below.

## Configure the upstream

```toml
[[upstreams]]
name = "anthropic"
provider = "anthropic"   # keep Anthropic as the default for unrouted models (e.g. claude-*)

[[upstreams]]
name = "martllm"
provider = "martllm"

[[routes]]
model = "deepseek/deepseek-v4.1-flash"
provider = "martllm"
```

Ordered `[[upstreams]]` replace shunt's built-in providers, so the config must declare the
`anthropic` default it still falls back to (`server.default_provider` defaults to `anthropic`).

## Credentials

```bash
export MARTLLM_API_KEY='...'
```

Create a key at [martllm.com](https://martllm.com/signup). Never write the key into the config.
`shunt check` validates the config's structure but does not read the key's value — if
`MARTLLM_API_KEY` is unset, the first request routed to `martllm` returns an authentication
error.

## Models

Model ids use the `vendor/model` form. The public list is at `https://api.martllm.com/v1/models`
(no key needed), with prices at [martllm.com/models](https://martllm.com/models); some example ids:

| Model id | Notes |
| :-- | :-- |
| `deepseek/deepseek-v4.1-flash` | DeepSeek model |
| `z-ai/glm-5.3` | Z.ai (GLM) model |
| `moonshotai/kimi-k2.6` | Moonshot AI (Kimi) model |

Check the live list before routing a new id. Select a routed id in Claude Code via
`ANTHROPIC_MODEL`, `ANTHROPIC_CUSTOM_MODEL_OPTION`, or a subagent's `model:` frontmatter. To
surface an entry in the `/model` picker instead, advertise a `claude`-prefixed alias with a
`[models.upstream_model]` map — see [Model Discovery](/guides/model-discovery/).

## Verify

```bash
shunt check    # -> config ok
shunt run      # stays in the foreground; run the request below from a second terminal

curl -sSi http://127.0.0.1:3001/v1/messages \
  -H 'anthropic-version: 2023-06-01' \
  -H 'content-type: application/json' \
  -d '{"model":"deepseek/deepseek-v4.1-flash","max_tokens":16,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

Confirm the response's `x-gateway-upstream` header names `martllm`, then
[point Claude Code at shunt](/guides/connect-claude-code/).
