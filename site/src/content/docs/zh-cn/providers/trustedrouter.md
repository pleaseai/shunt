---
title: TrustedRouter
description: 用 TRUSTEDROUTER_API_KEY 将映射的模型路由到 TrustedRouter 的 Responses 端点。
---

**TrustedRouter** 是一个兼容 OpenAI 的 LLM 网关。一个 API 密钥即可使用多家厂商的模型。内置的
`trustedrouter` 预设提供 `kind = "responses"`、`base_url = "https://api.trustedrouter.com/v1"`
(shunt 会追加 `/responses`),以及来自 `TRUSTEDROUTER_API_KEY` 的 API 密钥认证。shunt 将 Claude Code
的 Messages 请求转换为 Responses API,再把响应转换回来。对于 Claude 模型,也可以不经转换直接使用
TrustedRouter 的 **Anthropic Messages** 端点 —— 见 [Claude 模型](#claude-模型)。

## 快速开始

让一个编码代理替你接线 —— `shunt add` 打印内嵌的安装蓝图(离线且只读;代理编辑配置,命令本身从不改):

```bash
shunt add upstream trustedrouter --print | claude
```

或按以下手动步骤操作。

## 配置上游

```toml
[[upstreams]]
name = "anthropic"
provider = "anthropic"   # 让 Anthropic 作为无路由匹配模型(例如 claude-*)的默认项

[[upstreams]]
name = "trustedrouter"
provider = "trustedrouter"

[[routes]]
model = "openai/gpt-5.4"
provider = "trustedrouter"
```

有序的 `[[upstreams]]` 会替换 shunt 的内置提供方，因此该配置必须声明它仍然回退到的
`anthropic` 默认项(`server.default_provider` 默认为 `anthropic`)。

## 凭据

```bash
export TRUSTEDROUTER_API_KEY='...'
```

请在 [trustedrouter.com](https://trustedrouter.com/console/api-keys?utm_source=shunt) 创建密钥。绝不要把密钥写进配置。
`shunt check` 校验配置的结构，但不会读取密钥的值 —— 如果 `TRUSTEDROUTER_API_KEY` 未设置，
第一个被路由到 `trustedrouter` 的请求会返回认证错误。

## 模型

模型 ID 采用 `vendor/model` 格式。[模型列表](https://api.trustedrouter.com/v1/models)是公开的,无需密钥;
其中的所有聊天模型均可使用。部分示例 ID:

| 模型 ID | 说明 |
| :-- | :-- |
| `openai/gpt-5.4` | OpenAI 模型 |
| `deepseek/deepseek-v4-flash` | DeepSeek 模型 |
| `z-ai/glm-5.3` | Z.ai 模型 |
| `moonshotai/kimi-k3` | Moonshot AI 模型 |

路由新 ID 前请先查看最新列表。在 Claude Code 中通过 `ANTHROPIC_MODEL`、
`ANTHROPIC_CUSTOM_MODEL_OPTION` 或子 agent 的 `model:` frontmatter 选择一个已路由的 ID。要在
`/model` 选择器中展示条目,请用 `[models.upstream_model]` 映射声明一个以 `claude` 为前缀的别名
—— 见 [模型发现](/zh-cn/guides/model-discovery/)。

## Claude 模型

TrustedRouter 的 Messages 端点(`/v1/messages`)仅支持 Claude 模型。shunt 会原样转发这些请求,因此要把
Claude 模型路由到该端点,请用同一个密钥添加第二个上游:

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

## 校验

```bash
shunt check    # -> config ok
shunt run
curl -sSi http://127.0.0.1:3001/v1/messages \
  -H 'anthropic-version: 2023-06-01' \
  -H 'content-type: application/json' \
  -d '{"model":"openai/gpt-5.4","max_tokens":16,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

确认响应的 `x-gateway-upstream` 头写的是 `trustedrouter`,然后
[将 Claude Code 指向 shunt](/zh-cn/guides/connect-claude-code/)。
