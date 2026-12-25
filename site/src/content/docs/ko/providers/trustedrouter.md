---
title: TrustedRouter
description: TRUSTEDROUTER_API_KEY로 매핑된 모델을 TrustedRouter의 Responses 엔드포인트로 라우팅하기.
---

**TrustedRouter**는 OpenAI 호환 LLM 게이트웨이입니다. API 키 하나로 여러 벤더의 모델을 사용할 수
있습니다. 내장된 `trustedrouter` preset은 `kind = "responses"`,
`base_url = "https://api.trustedrouter.com/v1"`(shunt가 `/responses`를 덧붙임) 및
`TRUSTEDROUTER_API_KEY`의 API 키 인증을 제공합니다. shunt는 Claude Code의 Messages 요청을
Responses API로 변환하고 응답을 다시 변환합니다. Claude 모델은 변환 없이 TrustedRouter의
**Anthropic Messages** 엔드포인트를 사용할 수도 있습니다 — [Claude 모델](#claude-모델)을 참고하세요.

## 빠른 시작

코딩 에이전트에게 맡기세요 — `shunt add`는 내장된 설정 블루프린트를 출력합니다(오프라인, 읽기 전용. 구성을 편집하는 건 에이전트고 명령은 아무것도 바꾸지 않습니다):

```bash
shunt add upstream trustedrouter --print | claude
```

또는 아래 수동 단계를 따르세요.

## 업스트림 구성

```toml
[[upstreams]]
name = "anthropic"
provider = "anthropic"   # 라우트가 없는 모델(예: claude-*)의 기본값으로 Anthropic을 유지

[[upstreams]]
name = "trustedrouter"
provider = "trustedrouter"

[[routes]]
model = "openai/gpt-5.4"
provider = "trustedrouter"
```

순서가 있는 `[[upstreams]]`는 shunt의 내장 provider를 대체하므로, 구성이 여전히 폴백하는
`anthropic` 기본값을 선언해야 합니다(`server.default_provider`의 기본값은 `anthropic`).

## 자격 증명

```bash
export TRUSTEDROUTER_API_KEY='...'
```

[trustedrouter.com](https://trustedrouter.com/console/api-keys?utm_source=shunt)에서 키를 만드세요. 키를 구성 파일에 쓰지
마세요. `shunt check`는 구성 구조를 검증할 뿐 키 값을 읽지 않습니다.
`TRUSTEDROUTER_API_KEY`가 설정되지 않았다면 `trustedrouter`로 라우팅된 첫 요청은 인증
오류를 반환합니다.

## 모델

모델 ID는 `vendor/model` 형식입니다. [모델 목록](https://api.trustedrouter.com/v1/models)은 공개되어
있어 키가 필요 없으며, 목록에 있는 모든 채팅 모델을 사용할 수 있습니다. 예시 ID:

| 모델 ID | 참고 |
| :-- | :-- |
| `openai/gpt-5.4` | OpenAI 모델 |
| `deepseek/deepseek-v4-flash` | DeepSeek 모델 |
| `z-ai/glm-5.3` | Z.ai 모델 |
| `moonshotai/kimi-k3` | Moonshot AI 모델 |

새 ID를 라우팅하기 전에 최신 목록을 확인하세요. Claude Code에서 `ANTHROPIC_MODEL`,
`ANTHROPIC_CUSTOM_MODEL_OPTION`, 또는 서브에이전트의 `model:` frontmatter로 라우팅된 ID를
선택하세요. 대신 `/model` 선택기에 노출하려면 `[models.upstream_model]` 맵과 함께 `claude`
프리픽스가 붙은 별칭을 선언하세요 — [모델 디스커버리](/ko/guides/model-discovery/)를 참고하세요.

## Claude 모델

TrustedRouter의 Messages 엔드포인트(`/v1/messages`)는 Claude 모델만 지원합니다. shunt는 이 요청을
그대로 전달하므로, Claude 모델을 이 엔드포인트로 라우팅하려면 같은 키로 두 번째 업스트림을 추가하세요:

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

## 검증

```bash
shunt check    # -> config ok
shunt run
curl -sSi http://127.0.0.1:3001/v1/messages \
  -H 'anthropic-version: 2023-06-01' \
  -H 'content-type: application/json' \
  -d '{"model":"openai/gpt-5.4","max_tokens":16,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

응답의 `x-gateway-upstream` 헤더가 `trustedrouter`를 가리키는지 확인한 뒤
[Claude Code를 shunt에 연결](/ko/guides/connect-claude-code/)하세요.
