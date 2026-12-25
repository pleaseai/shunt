---
title: 구성 레퍼런스
description: 모든 shunt.toml 키 — server, providers, routes, models.
---

파일 위치, 우선순위, 주석이 달린 예시는 [구성](/ko/guides/configuration/)을 참고하세요. 전체 템플릿: [`shunt.toml.example`](https://github.com/pleaseai/shunt/blob/main/shunt.toml.example).

## Secret 참조

설정 파일의 문자열 값은 리터럴 대신 `${VAR}` 또는 `${file:/절대/경로}`로 쓸 수 있습니다. `${VAR}`는 환경 변수 `VAR`의 값으로 치환되며 `"Bearer ${TOKEN}"`처럼 더 긴 문자열 안에 포함될 수 있습니다(변수가 없으면 로드 실패). `${file:/절대/경로}`는 해당 파일의 내용(trim)으로 치환되며, 반드시 절대 경로여야 하고 필드의 값 전체여야 합니다 — 다른 문자열에 포함될 수 없습니다(파일을 읽을 수 없거나, 상대 경로이거나, 다른 문자열에 포함되어 있으면 로드 실패). `$${`는 리터럴 `${`로 이스케이프됩니다. 치환은 재귀적이지 않습니다 — 치환된 값은 다시 스캔되지 않습니다. 이 치환은 설정 파일에만 적용되며 `SHUNT_*` 환경 변수 오버라이드는 그대로 사용됩니다. 부팅, `shunt check`, [핫 리로드](https://github.com/pleaseai/shunt/blob/main/docs/config-reload.md)(SIGHUP과 파일 감시)를 포함해 매 설정 로드마다 다시 실행되므로, `${file:}`로 참조한 시크릿은 파일을 다시 쓰고 리로드를 트리거하는 것만으로 재시작 없이 교체할 수 있습니다. 다만 교체한 값이 실제로 적용되는지는 해당 필드 자신의 리로드 동작을 따릅니다. `[sentry]`와 `[otel]`은 시작 시 한 번만 초기화되므로, 이 두 섹션의 시크릿을 교체하면 설정은 갱신되지만 적용하려면 재시작이 필요합니다.

`[sentry] dsn`, `[otel.headers]` 값, `[server.gateway.telemetry] forward_to[].headers` 값, `[server.gateway.session] jwt_secret`, `[server.auth.exchange] signing_secret`, 그리고 `[[server.admin.write_keys]]`·`[[server.admin.read_keys]]` 각 항목의 `key` — 이 일곱 경로는 redacting secret 타입으로 진단 출력에서 `[redacted]`로 표시됩니다. 앞의 다섯 필드는 리터럴 값을 적어도 이전과 완전히 동일하게 동작하며, 리터럴을 담고 있으면 shunt는 설정을 읽을 때마다(부팅 시와 핫 리로드 때마다) 해당 필드 경로만(값은 절대 포함하지 않음) 알리는 권고성 경고를 한 번 기록합니다. 관리자 key 배열 두 개는 예외로, 리터럴을 적으면 경고가 아니라 **설정 로드 자체가 실패**합니다.

기존 `tokens_env`, `jwt_secret_env`, `client_secret_env`, `api_key_env`, `users_env`, `token_env`, `tokens_file` 필드는 이 변경의 영향을 받지 않으며 그대로 환경 변수(또는 `tokens_file`의 경우 파일 경로)를 가리킵니다(`jwt_secret_env`는 별도로 [`session.jwt_secret`](#servergatewaysession-선택)로 대체되어 deprecated됨).

## `[server]`

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `bind` | `127.0.0.1:3001` | shunt가 리슨하는 주소 |
| `default_provider` | `anthropic` | 일치하는 라우트가 없는 모든 모델의 프로바이더 |
| `shutdown_timeout_seconds` | `30` | 첫 SIGTERM/SIGINT 뒤 진행 중인 HTTP/SSE/WebSocket 작업을 드레인한 후 나머지를 취소하기까지의 초. `1`–`3600`이어야 하며 변경 후 재시작 필요 |
| `max_concurrent_requests` | `1024` | 응답 본문이 끝날 때까지 진행 중으로 계산하는 인바운드 요청의 최대 수. 초과 요청은 대기열에 넣지 않고 즉시 `503`과 `Retry-After: 1`로 거부합니다. `0`은 제한을 비활성화하며 `/`와 `/health`는 제한에서 제외됩니다. 이 키를 변경한 뒤에는 재시작해야 합니다 |
| `sse_keepalive_seconds` | `30` | SSE `ping`이 주입되기 전의 유휴 초; `0`은 비활성화([상세](/ko/guides/shared-gateway/#sse-keepalive-ping)) |

## HTTP 튜닝 테이블

`[server.access_control]`은 `allow_cidrs = []`, `deny_cidrs = []`, `trust_forwarded_for = false`를 제공합니다. deny 규칙이 우선하며 `/`와 `/health`에도 적용됩니다. allow 목록이 비어 있지 않으면 기본 거부가 되지만 두 상태 경로는 allow 검사만 면제됩니다. 전달 헤더 신뢰는 클라이언트가 보낸 값을 덮어쓰는 신뢰할 수 있는 프록시 뒤에서만 활성화하세요. 변경 후 재시작해야 합니다.

이 `trust_forwarded_for` 설정은 `[server.gateway] trust_forwarded_for`와 독립적입니다. access-control 설정은 CIDR 허용/거부 규칙과 토큰 교환 실패 제한(`[server.rate_limits.exchange_failure]`)의 클라이언트 주소를 결정하고, gateway 설정은 디바이스 플로 속도 제한에만 적용되며 토큰 교환에는 영향을 주지 않습니다. 두 표면 모두 신뢰할 수 있는 리버스 프록시 뒤에서 실행한다면 두 설정을 모두 활성화해야 합니다. 하나만 설정하면 다른 표면은 소켓 피어 주소를 계속 사용합니다.

`[server.limits]`의 `max_request_bytes`는 Anthropic Messages 및 인바운드 Codex Responses 요청 본문에 적용되며 기본값은 `33554432`(32 MiB)입니다. 초과 시 `413`을 반환합니다. 그 외 게이트웨이, 관리, 텔레메트리 및 분석 경로는 각 엔드포인트별 본문 제한을 유지합니다. `max_request_header_bytes`와 `max_url_length`는 기본적으로 설정되지 않으며 각각 `431`과 `414`를 반환합니다. 헤더 크기는 파싱된 모든 헤더의 이름 길이와 값 길이의 합입니다. 본문 제한은 핫 리로드되지만 헤더/URL 제한은 재시작해야 합니다.

`[server.timeouts] upstream_ttfb_ms` 기본값은 `120000`이며 `0`으로 비활성화합니다. 추론 업스트림 HTTP 응답 헤더를 기다리는 시간만 제한하므로 응답 본문과 긴 SSE 스트림에는 전체 시간 제한이 없습니다. SSE 응답을 아직 커밋하지 않은 요청은 `504 timeout_error`를 반환하고, 커밋된 스트리밍 요청은 동일한 엔벨로프를 담은 하나의 터미널 SSE `error` 이벤트로 타임아웃을 표시합니다 — 타임아웃이 체인을 진행시키는 일은 없습니다. Anthropic Messages, OpenAI Responses HTTP(웹소켓 폴백 포함), Gemini HTTP, 인바운드 Codex Responses 패스스루를 포함하며 Codex 웹소켓, Cursor, Antigravity와 보조 HTTP 호출은 포함하지 않습니다.

`[server.rate_limits.device_authorization]` 기본값은 `max = 30`, `window_seconds = 600`이고 `[server.rate_limits.device_verify]`는 `max = 10`, `window_seconds = 600`입니다. 두 per-IP 제한은 서로 독립적이며 `[server.gateway]`가 없으면 비활성 상태입니다. 변경 후 재시작해야 합니다.

`POST /v1/oauth/token`에는 선택 테이블 두 개가 있으며 각각 기본값과 필드 단위로 병합됩니다(`max`만 설정하면 기본 윈도가 유지됨). `max`와 `window_seconds`는 0보다 커야 하므로 제한을 끌 수 없습니다. `[server.rate_limits.exchange]`(기본 `max = 60`, `window_seconds = 600`)는 검증된 ID별 성공한 교환 횟수를 제한합니다. ID는 일치하는 `[[server.auth.jwt]]` 항목이 추출한 값(identity claim)이며 항목별로 집계됩니다. 한 issuer의 두 항목은 별도로 집계되고, 한 주소의 서로 다른 두 ID도 별도로 집계됩니다. `[server.rate_limits.exchange_failure]`(기본 `max = 10`, `window_seconds = 600`)는 클라이언트 주소별 실패한 시도를 제한합니다. 잘못된 `Content-Type`, 읽을 수 없거나 너무 크거나 형식이 잘못된 본문, 잘못된 필드 타입 또는 누락된 `assertion`, 지원하지 않는 `grant_type`, 옵트인한 어떤 항목도 검증하지 못한 assertion(`400`과 `401`)이 실패로 집계됩니다. 성공한 교환, 키 세트를 가져오지 못해 발생한 `503`, ID 제한 `429`는 집계되지 않습니다. 주소가 제한을 넘으면 본문을 읽거나 assertion을 검증하기 전에 요청이 거부되며, 유효한 assertion도 마찬가지입니다. 두 테이블은 `[server.gateway]` 유무와 관계없이 `[server.auth.exchange]`가 구성되면 적용됩니다.

어느 쪽이든 제한을 넘으면 `429`와 `{"error":"slow_down","error_description":"Too many requests. Wait before retrying."}` 본문을 반환하고, `Retry-After`에 해당 키의 윈도가 초기화될 때까지의 정수 초를, `Cache-Control: no-store`를 담습니다. 두 제한의 본문은 같으며 `Retry-After`만 다를 수 있습니다. 클라이언트 주소는 TCP 피어이며, `[server.access_control] trust_forwarded_for`가 `true`이면 첫 `X-Forwarded-For` 값, 그다음 `X-Real-IP`입니다(`[server.gateway] trust_forwarded_for`는 영향을 주지 않으며, 전달된 `ip:port`는 IP로 키가 정해집니다). 실패는 응답할 때 집계되므로, 한도에 도달할 때 이미 처리 중인 같은 주소의 요청은 그대로 완료되고 이후 요청은 거부됩니다. 카운터는 메모리에만 있어 재시작하면 사라지고, 제한기마다 최대 4,096개 키를 추적하며 유휴 키를 정리합니다. 용량이 가득 차면 새 ID는 `429`로 거부되고, 새 주소는 유효한 assertion을 계속 교환할 수 있지만 그 실패는 추적 없이 `429`로 응답됩니다. 거부된 키에는 자체 윈도가 없으므로, 용량 때문에 거부할 때는 `Retry-After`에 윈도 전체 길이를 담습니다. 제한기는 부팅 시 만들어지므로 값을 바꾸면 재시작해야 합니다. 오류 표는 [엔드포인트 문서](/ko/reference/endpoints/)를 참고하세요.

## `[server.auth]` (선택)

이 테이블의 존재가 인바운드 클라이언트 토큰 인증을 활성화합니다([상세](/ko/guides/shared-gateway/)):

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `header` | `x-shunt-token` | 클라이언트 토큰을 담는 헤더 |
| `tokens_env` | `SHUNT_CLIENT_TOKENS` | 쉼표로 구분된 `name:token` 쌍을 담는 env 변수 |
| `jwt_header` | 미설정 | 인바운드 Codex 엔드포인트(및 Codex 형태 모델 탐색)가 IdP JWT를 추가로 읽는 헤더. Codex `gateway_oauth`의 `delivery.kind = "header"`용 |
| `jwt_cookie` | 미설정 | 인바운드 Codex 엔드포인트(및 Codex 형태 모델 탐색)가 IdP JWT를 추가로 읽는 쿠키. `delivery.kind = "cookie"`용 |

지정된 환경 변수에는 하나 이상의 자격 증명이 있어야 합니다. 예: `SHUNT_CLIENT_TOKENS="alice:<token>,bob:<token>"`. 테이블이 있는데 변수가 설정되지 않았거나, 비어 있거나, 형식이 잘못되면 시작은 닫힌 채로 실패(fail closed)합니다. 게이팅되는 라우트(매핑된 `/v1/messages` 추론과 `GET /v1/models` 디스커버리)는 구성된 헤더, `Authorization: Bearer`, `x-api-key`로 토큰을 받습니다 — 여러 슬롯에 유효한 토큰이 있으면 전용 헤더가 우선합니다.

`tokens_env` 자신의 값도 다른 설정 파일 문자열과 마찬가지로 `${VAR}` / `${file:...}`로 쓸 수 있습니다([Secret 참조](#secret-참조) 참고) — shunt가 토큰을 읽어오는 환경 변수 이름을 가리키는 역할은 그대로입니다.

인바운드 인증이 구성되지 않은 경우(이 테이블도 `[server.gateway]` 로그인도 없는 경우), 자격 증명을 주입하는 라우트는 교차 출처 요청을 `403 permission_error`로 거부합니다. `Sec-Fetch-Site`가 있으면 이를 우선 신뢰하며 `same-origin`과 `none`만 허용합니다. 따라서 `Host`를 다시 쓰는 리버스 프록시 뒤에서도 교차 출처 보호를 약화하지 않고 동일 출처 브라우저 요청을 허용합니다. `Sec-Fetch-Site`가 없으면 `Origin`과 `Host`를 비교하므로, 이런 프록시는 `Sec-Fetch-Site`를 보존해야 합니다. 브라우저는 HTTPS 또는 루프백 주소로 보내는 요청에만 이 헤더를 붙이므로, 그 밖의 주소에 있는 shunt로 일반 `http://`를 통해 보내는 요청에는 항상 이 비교가 쓰입니다. 이런 구성에서 프록시가 `Host`를 다시 쓰면 동일 출처 요청도 `403`으로 거부되므로, 원래 `Host`를 전달하도록 프록시를 설정하세요. 인바운드 Codex 라우트는 이 테이블이 없을 때 같은 요청을 OpenAI 형식의 `403 forbidden`으로 거부합니다. `Origin`을 보내지 않는 비브라우저 클라이언트는 영향을 받지 않습니다. 인바운드 인증이 구성되어 있으면 이 검사를 적용하지 않습니다. 다른 출처에서 shunt를 호출하는 브라우저 앱에는 `[server.auth]`가 필요합니다. 설정과 관계없이 shunt는 요청을 업스트림으로 전달하기 전에 `Origin`, `Referer`, `Sec-Fetch-*`를 제거합니다.

### `[[server.auth.jwt]]` (선택)

인바운드 자격 증명의 두 번째 종류를 추가하는 테이블 배열입니다. 외부 identity provider가 발급한 JWT를 shunt가 발급자의 key set으로 **검증합니다**. 이 경로에서 shunt는 자체 토큰을 발급하지 않습니다 — 로그인 플로우도, 세션 저장소도, 서명 secret도 없습니다. 다만 항목을 [워크로드 토큰 교환](#serverauthexchange-선택)에 옵트인하면 예외입니다. 클라이언트는 정적 토큰과 똑같이(base URL + bearer) 구성하므로, `[server.gateway]` 로그인과 달리 Claude Code를 gateway provider 모드로 넣지 않고 그 모드가 비활성화하는 클라이언트 기능도 잃지 않습니다. [동작 명세](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md)를 참고하세요.

```toml
[server.auth]
tokens_env = "SHUNT_CLIENT_TOKENS"   # JWT issuer가 구성되면 선택

[[server.auth.jwt]]
issuer = "https://accounts.google.com"
audience = ["<shunt 전용 client id>"]
email_domains = ["example.com"]

# 워크로드 ID: GitHub Actions OIDC 토큰에는 email이 없습니다
[[server.auth.jwt]]
issuer = "https://token.actions.githubusercontent.com"
audience = ["https://shunt.example.com"]
require = { repository_owner_id = "1234567", repository_id = ["7654321"] }
identity_claim = "repository"
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `issuer` | 필수 | 정확한 `iss` 일치. HTTPS여야 하며 `localhost`와 `127.0.0.1`에서만 HTTP 허용, 경로는 가능 |
| `audience` | 필수 | 허용되는 `aud` 값. 문자열 또는 배열 |
| `email_domains` | `[]` | 대소문자 무시 도메인. 마지막 `@` 뒤 부분과 **정확히** 일치해야 하며 접미사 매칭이 아님 |
| `allowed_emails` | `[]` | 대소문자 무시 전체 이메일 주소 |
| `require` | `{}` | 클레임 이름 → 문자열 또는 문자열 배열 테이블. 나열된 각 클레임은 최상위 JSON **문자열**이어야 하며 값 중 하나와 정확히(대소문자 구분) 일치해야 함. 클레임 간에는 AND. `email`이 없는 워크로드 issuer용 |
| `subject_prefix` | `[]` | 문자열 또는 배열. 설정하면 `sub`가 이 중 하나로 시작해야 함(대소문자 구분). 구분자에서 끝내세요 — 예: `repo:pleaseai/` (`repo:pleaseai`는 `pleaseai-evil`도 일치). GitHub의 `sub` 형식은 저장소 생성 시점과 관리자 설정에 따라 달라지므로 ID 클레임에 대한 `require`를 우선 사용하세요 |
| `identity_claim` | `email` | 문자열 값(비어 있지 않고 256바이트 이하)이 호출자 신원이 되는 클레임. 항목에 `email_domains`/`allowed_emails`가 없으면 필수. `sub`가 아니라 `repository` 같은 길이가 제한된 클레임을 선택. 신원에는 issuer 접두사가 붙지 않으므로, 정적 클라이언트 이름이나 다른 항목의 신원과 값이 같으면 사용량·spend에서 같은 호출자로 취급됨. `actor` 같은 단순 사용자 이름 클레임은 피할 것 |
| `algorithms` | `["RS256"]` | 허용되는 서명 알고리즘. 비대칭만 가능 |
| `authorized_parties` | `audience` | `azp` 클레임이 있을 때 허용되는 값 |
| `clock_skew_seconds` | `0` | `exp`와 `nbf`에 적용되는 허용 오차 |
| `max_token_age_seconds` | `3600` | `exp - iat`가 이 값을 넘으면 거부 |
| `jwks_url` | discovery | discovery 문서를 제공하지 않는 issuer용 명시적 JWKS 엔드포인트 |
| `exchange` | `false` | 이 항목을 [워크로드 토큰 교환](#serverauthexchange-선택)에 옵트인. `[server.auth.exchange]`가 필요 |

각 항목에는 `issuer`, `audience`, 그리고 인가 규칙이 최소 하나 필요합니다: `email_domains`/`allowed_emails` 값, `aud`·`iss` 외의 클레임을 지정한 `require` 테이블(이 둘은 shunt가 이미 하는 검사를 반복할 뿐입니다), 또는 `subject_prefix`. `audience`만으로는 인가 규칙이 되지 않습니다 — issuer에 따라서는 호출자가 audience를 스스로 정하기 때문입니다(어떤 GitHub 저장소든 임의의 `aud`로 토큰을 발급할 수 있습니다). 이메일 규칙이 없는 항목은 `identity_claim`도 설정해야 합니다. 구성된 모든 그룹(이메일 규칙, `require`, `subject_prefix`)을 통과해야 합니다. `email_verified = true`는 항목에 이메일 규칙이 있거나, 신원 클레임이 `email`이거나, `require`가 `email`을 지정할 때 강제되며, 그 밖의 항목은 `email`을 읽지 않습니다. `algorithms`에 대칭 알고리즘이나 알 수 없는 값이 있어도, `issuer`가 `[server.gateway]`의 `public_url`과 같아도 시작은 닫힌 채로 실패합니다. 두 검증기가 같은 bearer 슬롯을 읽으므로, issuer가 겹치면 토큰의 소유권이 평가 순서에 좌우됩니다.

항목이 하나라도 있으면 `tokens_env`는 비어 있어도 됩니다 — 인증을 전부 IdP로 하는 배포에는 설정할 정적 토큰이 없습니다. 토큰 목록도 항목도 없으면 `[server.auth]`는 여전히 시작에 실패합니다.

JWT는 `Authorization: Bearer`로 받습니다 — Claude Code가 이미 `ANTHROPIC_AUTH_TOKEN`을 보내는 슬롯입니다. 인바운드 Codex 엔드포인트와 Codex 형태 모델 탐색에 한해 아래의 선택 슬롯 `jwt_header`와 `jwt_cookie`로도 받습니다. 구성된 `header`나 `x-api-key`에서는 JWT를 읽지 않습니다. 게이팅되는 라우트에서는 정적 토큰을 먼저 확인하고, 그 라우트가 받는 경우 gateway JWT를, 그다음 `iss`로 JWT 항목을 확인합니다. 검증은 알고리즘을 config에서 고정하고(토큰 헤더의 `alg`는 절대 선택하지 않습니다) `kid`를 요구하며, `exp`/`nbf`, `aud`, `azp`, `exp - iat`, 구성된 `require`/`subject_prefix` 연산자, 이메일 허용 목록, 그리고 항목이 `email`을 읽는 경우 `email_verified = true`를 확인합니다. 검증된 신원 클레임(기본값은 이메일)이 로그와 사용량 귀속에서 호출자 신원이 되며, 256바이트를 넘는 값은 잘라내지 않고 거부합니다. 게이팅되는 라우트는 `[server.auth]`가 이미 보호하는 라우트입니다: 자격 증명을 주입하는 `/v1/messages`와 `/v1/messages/count_tokens`, `GET /v1/models`, `GET /usage`, `GET /api/oauth/usage`(loopback이 아닐 때만), 그리고 인바운드 Codex 엔드포인트(HTTP, WebSocket, analytics).

key set은 issuer별로 최초 사용 시점에 lazy하게 가져오므로 IdP에 접근할 수 없어도 시작을 막지 않습니다. 캐시된 key set은 최대 5분 동안만 신뢰하고, 그 뒤에는 다음 요청이 재조회를 시도합니다(60초 재조회 하한 적용). 재조회에 성공하면 key set을 통째로 교체하므로 issuer가 철회한 키는 약 5분 안에 검증에서 빠집니다. 재조회에 실패하면 IdP 장애가 전면 장애로 번지지 않도록 만료된 key set을 계속 쓰고, discovery 자체가 실패하면 마지막으로 발견한 `jwks_uri`를 대신 시도합니다. config reload는 항목의 `issuer`와 `jwks_url`이 모두 그대로일 때만 캐시된 키를 유지합니다. 알 수 없는 `kid`는 key set당 60초 창에서 최대 한 번만 재조회를 유발합니다. 어떤 항목으로도 검증되지 않은 토큰은 `401`이고, 검증된 항목이 없으면서 토큰의 issuer와 일치하는 항목 중 캐시된 key set이 없는데 가져오기도 실패한 것이 있으면 **`503`**입니다 — IdP 장애가 잘못된 자격 증명으로 보고되지 않습니다.

shunt는 취소(revocation) 상태를 보관하지 않으므로 유효한 토큰은 만료될 때까지 동작합니다. 그 범위를 제한하는 것이 `max_token_age_seconds`이며, issuer는 분 단위 수명의 토큰을 발급해야 합니다. 허용 목록에서 도메인이나 주소를 제거하면 다음 요청부터 적용됩니다.

### `[server.auth.exchange]` (선택)

워크로드가 검증된 JWT를 shunt가 직접 서명한 수명이 짧은 토큰으로 바꾸게 합니다. 실행 내내 새 IdP 토큰을 들고 있을 수 없는 클라이언트(예: AWF sidecar 뒤의 GitHub Agentic Workflows)가 게이트웨이를 계속 호출할 수 있습니다. `POST /v1/oauth/token`을 추가하며, shunt가 이미 신뢰하는 신원의 수명만 늘릴 뿐 같은 JWT를 직접 쓸 때 인가되지 않을 호출자를 인가하지는 않습니다. 기본값은 없음이며, 없으면 이 라우트는 `404`로 응답합니다. [동작 명세](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md)와 [GitHub Actions 가이드](/ko/guides/github-actions-oidc/#github-agentic-workflows-gh-aw)를 참고하세요.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `signing_secret` | 필수 | 32바이트 이상의 HS256 서명 secret. 문자열 하나 또는 로테이션용 배열이며, 첫 항목이 서명하고 모든 항목이 검증합니다. `Secret` 타입 필드로 [`[server.gateway.session] jwt_secret`](#servergatewaysession-선택)과 문법이 같습니다 |
| `max_ttl_seconds` | `3600` | 발급 토큰의 수명이자 엔드포인트가 보고하는 `expires_in`. 0보다 커야 합니다. assertion 자체의 수명과 무관합니다. 짧게 유지하세요 — 토큰이 그 뒤의 신원보다 오래 살아남는 기간의 상한입니다. 다만 gh-aw에서는 300초보다 넉넉히 크게 두세요. 그 이하면 AWF sidecar가 토큰을 받자마자 다시 교환합니다 |

엔드포인트는 `exchange = true`인 `[[server.auth.jwt]]` 항목만 시도하며, assertion은 그 항목에서 같은 JWT를 `Authorization: Bearer`로 보냈을 때와 똑같이 검증됩니다. 시작과 `shunt check`는 다음의 경우 실패합니다: 이 테이블 없이 `exchange = true`(메시지가 항목을 지목), 옵트인한 항목이 없는 이 테이블, 빈 `signing_secret` 목록, 32바이트 미만 secret(메시지가 인덱스를 지목), `max_ttl_seconds = 0`, `[server.gateway]` 세션 서명 secret과 같은 secret(두 토큰 계열은 secret을 공유하면 안 됩니다), `issuer`가 `urn:shunt:workload-exchange`인 항목(예약됨).

라우트는 부팅 시 이 테이블이 있을 때만 등록되므로 추가하려면 재시작이 필요하고, reload로 테이블을 제거하면 라우트가 `404`가 됩니다. 나머지는 모두 핫 리로드됩니다.

발급된 토큰은 `[[server.auth.jwt]]` JWT를 받는 모든 라우트(`/v1/messages`, `count_tokens`, 모델 탐색, `GET /usage`, `GET /api/oauth/usage`, 인바운드 Codex 엔드포인트)에서 `Authorization: Bearer`로만 받으며, JWT를 직접 쓸 때와 같은 신원, 사용량, spend 주체로 처리됩니다. `x-api-key`, `[server.auth]`의 `header`, `jwt_header`, `jwt_cookie`에서는 읽지 않고, 관리자 화면, spend Admin API, 텔레메트리 수집은 인증하지 않습니다. 둘 다 있으면 정적 토큰이 우선합니다. shunt는 발급된 토큰을 상태와 관계없이 업스트림으로 전달하지 않습니다.

발급된 토큰은 assertion을 검증한 항목에 묶입니다. 그 항목의 `issuer`, `audience`, `algorithms`, `authorized_parties`, `email_domains`, `allowed_emails`, `require`, `subject_prefix`, `identity_claim`의 지문을 담습니다(`jwks_url`, `clock_skew_seconds`, `max_token_age_seconds`는 제외). 항목을 제거하거나, `exchange = true`를 지우거나, 이 규칙을 하나라도 바꾸거나, 토큰을 검증하는 서명 secret을 전부 빼면 이미 발급된 토큰은 다음 핫 리로드부터 거부됩니다. 옵트인한 항목이 그것 하나뿐이면 같은 수정에서 `[server.auth.exchange]`도 지우세요. 옵트인한 항목이 없는 테이블은 검증에 실패하고, 리로드는 이전 설정을 유지합니다. 따라서 규칙을 수정하면 실행 중인 GitHub Agentic Workflows 실행은 AWF sidecar의 다음 예약 갱신까지 끊깁니다. 토큰 단위 취소는 없습니다. 엔드포인트는 검증된 ID별, 실패한 클라이언트 주소별로 속도 제한됩니다(위의 HTTP 튜닝 테이블 참고).

### Codex gateway OAuth: `jwt_header`와 `jwt_cookie`

Codex CLI의 네이티브 `gateway_oauth`는 `Authorization`을 예약해 두고, ID 공급자(IdP)의 액세스 토큰을 쿠키나 사용자 지정 헤더로 전달합니다. 선택 사항인 두 `[server.auth]` 키가 shunt가 그 토큰을 어디서 읽을지 알려 주며, 토큰은 bearer JWT와 같은 `[[server.auth.jwt]]` 항목으로 검증합니다. Microsoft Entra ID 예시를 포함한 전체 설정은 [Codex CLI 연결 가이드](/ko/guides/connect-codex-cli/)에 있습니다.

```toml
[server.auth]
jwt_cookie = "auth-openid"        # Codex: delivery = { kind = "cookie", name = "auth-openid" }
# jwt_header = "X-Gateway-Token"  # Codex: delivery = { kind = "header", name = "X-Gateway-Token", scheme = "Bearer" }
```

- **검증.** 시작 시 다음을 거부합니다: `[[server.auth.jwt]]` 항목 없이 키만 설정한 경우, 빈 값, 유효하지 않거나 `authorization`, `x-api-key`, `cookie`, `x-shunt-token`, `x-shunt-admin-token`, `x-shunt-inbound-client`, Codex 엔드포인트에서 shunt가 읽거나 다시 쓰는 헤더(`session-id`, `x-claude-code-session-id`, `content-type`, `content-length`, `content-encoding`, `transfer-encoding`, `host`, `origin`, `upgrade`, `connection`, `openai-beta`, `sec-websocket-*`), Codex CLI가 보내거나 shunt가 그곳에서 합성하는 헤더(`originator`, `x-codex-routing-hint`, `thread-id`, `x-client-request-id`, `x-codex-window-id`), `[server.auth]`의 `header`, `[server.admin]`의 `header`인 헤더 이름. 쿠키 이름은 RFC 6265 token이어야 하며 관리 대시보드의 `shunt_admin_session`이어서는 안 됩니다. 두 키 모두 hot-reload됩니다.
- **범위.** 인바운드 Codex 엔드포인트만 이 키를 읽습니다: Responses 라우트(`/v1/responses`, `/backend-api/codex/responses`, `/responses`의 HTTP와 WebSocket), `/alpha/search`, analytics sink, Codex 형태 모델 탐색 응답(`GET /models`, `GET /backend-api/codex/models`, `[server.codex_endpoint]`가 활성화되어 있고 요청에 `client_version` 쿼리 필드가 있는 `GET /v1/models`). 탐색은 이전에 받던 자격 증명을 그대로 받고 빈 Codex 카탈로그 `{"models":[]}`로 응답합니다. `/v1/messages`, `/usage`, Anthropic 형태의 `/v1/models`(`client_version`이 없거나 Codex 엔드포인트가 비활성화된 경우)는 JWT를 `Authorization: Bearer`로만 받습니다.
- **슬롯 순서.** 정적 토큰, `Authorization: Bearer` JWT, `jwt_header`(원본 JWT 또는 `Bearer <jwt>`, scheme은 대소문자 무관), `jwt_cookie` 순입니다. 검증에 성공한 첫 슬롯이 채택되므로 `Authorization`의 ChatGPT 토큰은 쿠키로 넘어갑니다. 슬롯은 스캔이 도달했을 때만 확인합니다. 구성된 헤더나 쿠키 이름이 두 번 이상 나타나면, 앞선 슬롯이 이미 인증한 경우가 아닌 한 요청을 거부합니다. 자격 증명이 없거나 유효하지 않으면 `401`, issuer의 키를 가져올 수 없으면 `503`이며, 이 엔드포인트에서는 둘 다 OpenAI 오류 형태입니다.
- **Origin 규칙.** 쿠키는 요청에 `Origin` 헤더가 없거나, 요청의 scheme, `Host`, 유효 포트와 일치하는 `Origin`이 정확히 하나일 때만 사용합니다. scheme은 첫 번째 `X-Forwarded-Proto` 값(`http` 또는 `https`)이며, 없으면 shunt 자체가 평문 HTTP로 수신하므로 `http`입니다. TLS를 종료하는 프록시 뒤에서는 프록시가 `X-Forwarded-Proto`를 보내도록 설정하세요. cross-origin(scheme이 다른 경우 포함), `null`, 해석할 수 없는, 또는 중복된 `Origin`, 그리고 `Host`가 없거나 `X-Forwarded-Proto`를 인식할 수 없는 요청의 `Origin`은 쿠키 슬롯을 비활성화하며, 헤더 슬롯에는 영향이 없습니다. 브라우저는 게이트웨이 도메인에 대해 보유한 쿠키를 요청에 붙이므로, `jwt_cookie`가 그런 쿠키(예: shunt 앞단 SSO 프록시의 쿠키, Cloudflare Access의 `CF_Authorization`)를 가리키게 하지 마세요.
- **전달.** 구성된 헤더와 모든 `cookie` 헤더는 풀과 라우팅된 프로바이더 모두에서 업스트림 요청 전에 제거됩니다.
- **WebSocket.** 핸드셰이크 자격 증명은 매 턴마다 다시 검증합니다. IdP 토큰이 만료되면 다음 턴이 `401` 오류 프레임으로 실패하고, Codex는 갱신된 토큰으로 다시 연결합니다.
- **크기.** Entra 액세스 토큰은 큽니다. `[server.limits]`의 `max_request_header_bytes`를 설정했다면 그 값에 포함되고, 리버스 프록시는 보통 쿠키 하나를 약 4 KB로 제한합니다. 둘 중 하나가 문제가 되면 헤더 전달을 쓰세요.

## `[server.admin]` (선택)

이 테이블의 존재가 브라우저 계정 프로비저닝과 계정 풀 상태를 위한 관리자 웹 화면을 활성화합니다([상세](/ko/guides/admin-remote-provisioning/)). 테이블이 없으면 `/admin*` 라우트는 하나도 등록되지 않습니다. 같은 자격 증명이 [`[server.spend]`](#serverspend-선택) spend-limit API도 인증합니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `header` | `x-shunt-admin-token` | API/curl 호출용 관리자 자격 증명을 담는 헤더. 관리자·spend-limit 라우터에서는 `x-api-key`도 함께 허용됩니다 |
| `tokens_env` | `SHUNT_ADMIN_TOKENS` | 쉼표로 구분된 `name:token` 쌍을 담는 env 변수. **쓰기(write)** 티어입니다 |
| `tokens_file` | _(설정 안 함)_ | `name:token` 쌍을 담는 파일 경로(한 줄에 하나, 또는 쉼표로 구분). `tokens_env`가 설정되지 않았거나 비어 있을 때 사용합니다. 이것도 **쓰기(write)** 티어입니다 |
| `session_ttl_secs` | `3600` | 로그인 후 브라우저 세션 수명(초) |
| `pending_ttl_secs` | `600` | 시작된 프로비저닝 플로우를 끝낼 수 있는 시간(초) |
| `hide_observed` | `false` | `true`이면 shunt는 호스트의 CLI/앱 로그인을 전혀 읽지 않습니다. `GET /admin/api/observed`는 여전히 관리자 인증이 필요하지만 빈 목록을 반환하고, 대시보드의 **Accounts and usage** 표에는 관리형 풀 계정만 표시됩니다. 설정 핫 리로드 시 적용되며, 이미 열려 있는 대시보드는 페이지를 새로고침한 뒤에 새 값을 따릅니다 |

관리자 토큰은 환경 변수나 파일에서 가져올 수 있습니다. 지정된 환경 변수에는 하나 이상의 자격 증명이 있어야 합니다. 예: `SHUNT_ADMIN_TOKENS="ops:<token>"`. 또는 `tokens_file`에 경로(`~`는 확장됩니다)를 지정하고 그 파일에 쌍을 넣어도 됩니다 — `shunt dashboard setup`이 `~/.shunt/admin-token`에 쓰는 것이 바로 이 파일이므로, 실행 환경에 비밀 값을 두지 않아도 됩니다. 둘 다 설정되면 비어 있지 않은 `tokens_env`가 우선합니다. 테이블이 있는데 세 자격 증명 소스(`tokens_env`/`tokens_file`, `write_keys`, `read_keys`)가 **모두** 비어 있거나 형식이 잘못되면 시작은 닫힌 채로 실패(fail closed)합니다. `tokens_env`를 설정하지 않고 key 배열만 쓰는 구성은 정상적으로 부팅됩니다.

관리자 자격 증명은 `[server.auth]` 아래에 구성되는 클라이언트 토큰과 별개의 자격 증명입니다; 하나의 자격 증명을 두 표면에 재사용하지 마세요. 관리자 자격 증명은 `/admin*`과 spend-limit 라우트만 인증하며 추론 라우트는 절대 인증하지 않습니다 — 그곳의 `x-api-key`는 호출자 자신의 Anthropic 자격 증명 슬롯입니다. 또한 이들 라우터가 어떤 슬롯에서 받아들인 값이든 업스트림 요청 전에 그 슬롯에서 제거되므로, 관리자 자격 증명이 provider로 전달되는 일은 없습니다.

`[server.auth]`의 `tokens_env`와 마찬가지로, 이 `tokens_env`와 `tokens_file`의 값도 `${VAR}` / `${file:...}`로 쓸 수 있습니다([Secret 참조](#secret-참조) 참고).

### `[[server.admin.write_keys]]` / `[[server.admin.read_keys]]` (선택)

`{ id, key }` 테이블을 원소로 갖는 두 개의 key 배열입니다. `id`는 로그에 남겨도 안전하며 spend-limit 감사 기록에 `admin-key:<id>`로 기록됩니다. `tokens_env`/`tokens_file` 쌍은 대신 `admin-token:<name>`으로 기록됩니다.

```toml
[[server.admin.write_keys]]
id = "terraform"
key = "${SHUNT_ADMIN_KEY_TERRAFORM}"

[[server.admin.read_keys]]
id = "reporting"
key = "${file:/run/secrets/shunt-reporting-key}"
```

| 배열 | 접근 권한 | 의미 |
| :-- | :-- | :-- |
| `write_keys` | `write` | 전체 접근. `write`는 `read`를 포함합니다. `tokens_env`/`tokens_file`과 같은 티어입니다 |
| `read_keys` | `read` | 관리자 화면과 spend-limit API의 모든 `GET`을 통과하며, 모든 변경 작업에서는 `403 permission_error`로 거부됩니다. 대시보드에는 읽기 전용 세션으로 로그인할 수 있습니다: `POST /admin/login`이 이를 받아들이고, 세션이 `read` 등급을 기록하며, 그 쿠키로 보내는 모든 변경 작업은 여전히 `403`으로 거부됩니다 |

자격 증명의 권한은 매칭된 모든 집합에 대한 **최댓값**이므로, 집합을 검사하는 순서가 권한을 바꿀 수 없습니다. 각 `id`는 공백이 아니어야 하고 각 key는 32자 이상이어야 합니다. id와 key 값은 각각 세 자격 증명 집합(`tokens_env`/`tokens_file`, `write_keys`, `read_keys`) 전체에서 고유해야 하며, 충돌하면 key 값을 로그에 남기지 않고 충돌한 id만 알립니다. 32자보다 짧은 기존 `tokens_env` 토큰은 이 규칙보다 먼저 존재했기 때문에 실패가 아니라 경고로 처리됩니다.

각 `key`는 redacting secret이며([Secret 참조](#secret-참조) 참고), 리터럴이 경고가 아니라 **설정 로드 실패**로 이어지는 유일한 필드입니다. `${VAR}`, `${file:/절대/경로}`, 또는 `SHUNT_*` 환경 변수 오버라이드로 공급하세요.

## `[server.spend]` (선택)

이 테이블의 존재가 `/v1/organizations/spend_limits` 아래의 spend-limit Admin API를 등록하고 `/v1/messages`와 [인바운드 Codex 엔드포인트](#servercodex_endpoint-선택)의 지출 계측과 제한 적용을 켭니다. **정책만** 담는 최상위 섹션으로 key 자료는 전혀 갖지 않습니다: 라우트는 [`[server.admin]`](#serveradmin-선택) 자격 증명으로 인증하므로 spend limit을 켜는 데 gateway 로그인 표면이 필요하지 않습니다. `[server.admin]` 없이 `[server.spend]`만 두면 설정 검증에 실패합니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `blocked_message` | 미설정 | `429` 거부 메시지(`spend limit reached`, `spend limit unavailable`) 뒤에 em dash와 함께 덧붙임 |
| `audit_retention_days` | `365` | 향후 감사 레코드 보존 일수 |
| `spend_retention_months` | `13` | counters 파일에 보존할 meter 카운터의 달력 개월 수. 아직 열려 있는 window는 정리하지 않음 |
| `identity_retention_days` | `90` | 향후 아이덴티티 보존 일수 |
| `group_limit_mode` | `min` | 향후 그룹 제한 결정 모드. `min` 또는 `max` |
| `state_path` | `~/.shunt/gateway-spend.json` | 제한과 감사 레코드를 저장하는 버전이 있는 JSON. `""`은 메모리 전용. [`[store]`](#store-선택)를 설정하면 제한과 감사 레코드의 가져오기 원본으로만 쓰입니다. meter 카운터는 `[store]` 설정과 관계없이 형제 파일 `<stem>.counters.json`(기본값 `~/.shunt/gateway-spend.counters.json`)에 저장되며 10초마다와 종료 시 flush됨 |

관리자 자격 증명은 구성된 `[server.admin] header` 또는 `x-api-key`로 보냅니다. `read_keys` 자격 증명은 `GET`만 사용할 수 있습니다. 상태 파일은 변경할 때마다 비공개 임시 파일로 원자적으로 교체됩니다. 홈 디렉터리를 확인할 수 없으면 기본값은 메모리 전용입니다. 제한 적용과 지출 계측은 현재 구성을 읽으므로, 리로드로 테이블을 제거하면 즉시 멈추고 추가하면 즉시 시작됩니다. spend-limit Admin API 라우트와 영속화는 부팅 시 고정됩니다. 테이블을 추가하거나 제거해도 라우트가 등록되거나 빠지지 않고, 상태 경로를 바꿔도 저장소가 옮겨지지 않으며, 재시작 전까지 리로드는 두 경우 모두 경고를 기록합니다.

### `[server.spend.pricing]` (선택)

요청의 비용을 정의합니다. 테이블을 생략하면 내장 정가에 multiplier 1이 적용됩니다. meter는 계측 대상인 각 `/v1/messages` 응답과 완료된 각 인바운드 Codex 턴을 이 테이블로, 응답을 처리한 업스트림 모델 기준으로 계산합니다. 가격을 알 수 없는 모델은 백만 토큰당 입력 / 출력 / 캐시 읽기 / 캐시 쓰기 `$5 / $25 / $0.50 / $6.25`(여기에 `multiplier` 적용)로 계산하며, 처음 256개의 서로 다른 모델 id까지는 id마다 경고를 한 번 기록하고 그 이후에는 더 이상 보고하지 않는다는 경고를 한 번만 기록합니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `multiplier` | `1` | 정가와 override를 가리지 않고 확정된 모든 rate에 곱해집니다. 할인을 표현하므로 최소 `0.000001`, 최대 `1` |

각 `[[server.spend.pricing.overrides]]` 행은 한 upstream의 한 모델에 대해 정가를 대체합니다.

| 키 | 필수 | 의미 |
| :-- | :-- | :-- |
| `upstream` | 예 | 구성된 upstream 이름이거나 [`[decision_models]`](#decision_modelsname-선택) 항목 이름이어야 함 |
| `model` | 예 | 클라이언트 또는 upstream 모델 id. 대소문자 구분 없이 매칭 |
| `input`, `output`, `cache_read`, `cache_write` | 예 | 100만 토큰당 USD. 각각 최소 `0.001`, 최대 `18,446,744,073` |

rate는 토큰당 정수 femto-USD(1e-15 USD)로 저장됩니다. 두 하한은 그 곱이 정확히 토큰당 1 femto-USD, 즉 meter가 표현할 수 있는 가장 작은 0이 아닌 rate가 되도록 정해져 있습니다. 따라서 허용되는 rate와 multiplier의 조합은 항상 토큰당 1 femto-USD 이상으로 계산됩니다. 하한 아래 값을 거부하는 이유는, 다른 쪽 값이 충분히 작으면 곱이 `0`으로 내림되어 유효한 할인처럼 보이면서 실제로는 요청 가격이 0이 되기 때문입니다.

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

범위를 벗어난 multiplier, 누락되었거나 범위를 벗어난 rate, 비어 있는 `upstream`, 구성된 upstream도 `[decision_models]` 항목도 가리키지 않는 `upstream`, 한 upstream에서 같은 모델을 가리키는 두 행은 모두 부팅 시 검증에 실패합니다. 두 행은 문자열이 같을 때가 아니라 같은 모델을 가리킬 때 충돌합니다. `claude-sonnet-4-6`과 `claude-sonnet-4-6-20260217`은 하나의 모델입니다. 내장 모델도 아니고, **해당 행의 `upstream`에서** 어떤 `[[models]]`·`[[routes]]`·`[[route_prefixes]]` 항목으로도 요청할 수 없는 `model`은 오류 대신 경고를 기록합니다. 이 검사는 upstream 단위이며 prefix 라우트도 포함하고, prefix는 라우팅과 달리 대소문자를 구분하지 않고 비교합니다(단, 라우팅은 첫 번째 일치를 사용하므로 다른 곳으로 라우팅하는 앞선 prefix가 대소문자까지 동일한 접두사로 포함하는 prefix는 가려져 포함되지 않습니다). 행은 요청 모델과 대소문자 구분 없이 매칭되므로, 그 모델의 어떤 철자든 해당 upstream으로 라우팅되면 행은 도달 가능하며, 철자를 고르는 쪽은 클라이언트이기 때문입니다. 다른 upstream의 `upstream_model`로만 매핑된 모델은 여전히 경고 대상이고, 해당 행의 upstream에 있는 `[[route_prefixes]]` 항목이 서빙하는 모델은 경고하지 않습니다. `[models.router]` id는 그 라우터의 target과 judge가 해석되는 upstream에서 요청할 수 있고(judge 호출도 라우터 id로 가격이 매겨집니다) `noop` 라우터는 스스로 upstream을 호출하지 않습니다. 같은 항목의 `[models.subagents]` 오버레이는 그 호출도 부모 id로 가격이 매겨지므로 오버레이의 target과 judge가 해석되는 upstream을 더합니다. 그 밖의 upstream에 있는 그 id의 행은 경고합니다. `server.default_provider`를 가리키는 행은 경고하지 않습니다. 라우팅이 어떤 route나 prefix도 잡지 않은 모델을 모두 그 provider로 보내기 때문입니다. 인바운드 Codex 엔드포인트의 provider를 가리키는 행, 그리고 `[[server.codex_endpoint.routes]]` 항목의 provider를 가리키면서 그 route의 모델 또는 upstream 모델을 지정한 행도 경고하지 않습니다. 내장 요금표에는 GPT/Codex 가격이 없으므로, override 행을 추가하기 전까지 Codex 엔드포인트의 모델은 알 수 없는 모델 요율로 청구됩니다.

모델 id는 매칭 전에 정규화됩니다. Claude Code의 `[1m]` 컨텍스트 윈도 힌트, Bedrock 리전 접두사와 `anthropic.` 네임스페이스, Bedrock `-v<major>:<minor>` 버전 접미사, 날짜 스냅샷 접미사(`-20260217`, `@20251101`), 그리고 OpenRouter·Vercel AI Gateway 형식이 대상입니다. 후자는 `anthropic/` 네임스페이스를 제거하고 점으로 쓴 버전을 하이픈으로 바꾸므로 `anthropic/claude-opus-4.8`은 `claude-opus-4-8`로 가격이 매겨집니다. `~anthropic/claude-sonnet-latest` 같은 부동 별칭은 버전을 지정하지 않으므로 가격을 매길 수 없는 상태로 남습니다.

rate는 upstream 단위로 가장 구체적인 것부터 매칭됩니다. upstream 모델 id와 일치하는 override, 다음으로 클라이언트 모델 id와 일치하는 override, 다음으로 같은 내장 모델을 다른 id(날짜 스냅샷, Bedrock id)로 가리키는 override, 다음으로 upstream 모델의 내장 정가(클라이언트 모델의 정가는 쓰지 않으므로, 내장 클라이언트 id를 Anthropic이 아닌 upstream 모델로 재매핑해도 Anthropic 요금으로 과금되지 않음), 그다음은 없음 — 가격을 매길 수 없는 요청입니다. 서버 측 웹 검색은 토큰이 아니라 요청 단위(`$0.01`)로 과금되므로 multiplier만 적용됩니다. 모든 금액은 USD **추정치**로, 보고된 토큰 수를 공개 정가에 대입해 계산하므로 실제 청구서와 센트 단위까지 일치하지는 않습니다.

#### 결정 호출에 가격 매기기

[결정 모델](#decision_modelsname-선택)은 자기 이름으로 가격이 매겨집니다. `upstream`에 그 이름을,
`model`에 항목의 `model`을 적습니다(라우터 id도 매칭됩니다).

```toml
[[server.spend.pricing.overrides]]
upstream = "decide"
model = "inception/mercury-decide:free"
input = 0.10
output = 0.40
cache_read = 0.10
cache_write = 0.10
```

행이 없으면 `model`이 내장 정가표에 있는 경우 그 정가로, 그렇지 않으면 위의 알 수 없는 모델
요율로 청구됩니다. `usage`를 보고하지 않는 응답은 크기로 추정해 청구하는데, 대개 실제보다
적게 청구됩니다. 비용은 판정 대상 턴의 호출자에게 청구되며, passthrough 라우트가 그 턴을
처리해도 마찬가지입니다. `2xx` 응답만 청구합니다. 어떤 라우터도 그 모델에 묻지 않거나
`model`이 두 id 중 어느 것과도 맞지 않으면, 결정 모델의 행은 경고를 남깁니다.

### `[server.spend.enforcement]` (선택)

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `fail_closed_on_error` | `false` | 주체의 meter를 신뢰할 수 없을 때(복원에 실패한 카운터 레코드, 해당 window가 끝날 때까지): `false`는 요청을 전달하고 경고를 기록, `true`는 cap이 있는 주체에 대해 `429` `spend limit unavailable`로 거부(cap이 없는 주체는 전달) |

제한은 `POST /v1/messages`에 적용됩니다(`count_tokens`는 제외). 주체(principal)는 정적 `[server.auth]` 토큰 이름, 검증된 JWT 신원(`identity_claim`, 기본값은 이메일), 또는 gateway 로그인 이메일이며 `user` 한도의 `user_id`와 그대로 일치시킵니다. 자격 증명을 주입하지만 신원이 없는 요청은 `shunt:anonymous`를 공유하고, passthrough 또는 `type = "noop"` 라우트만으로 이루어진 체인은 제한도 계측도 하지 않습니다. UTC 기간(일, 월요일 시작 주, 월)별 상한은 해당 주체의 `user` 행, 없으면 `organization` 행(공유 풀이 아니라 사용자별 기본값), 그것도 없으면 무제한입니다. `amount: null`인 `user` 행은 명시적 무제한입니다. 검사는 예약 없는 사전 검사이므로 진행 중인 요청은 상한을 넘을 수 있습니다. 상한에 도달한 주체는 `retry-after`와 `x-should-retry: false`가 붙은 `429 billing_error`(`spend limit reached (<period>; resets YYYY-MM-DD 00:00 UTC)`)를 받고, 상한이 있는 주체의 계측 대상 응답에서는(passthrough 또는 `noop` 라우트만으로 이루어진 체인은 업스트림 헤더를 그대로 유지) 모든 상태 코드에서 업스트림 `anthropic-ratelimit-*` 헤더가 제거되고, 해당 주체 자신의 `anthropic-ratelimit-unified-*` 헤더는 `2xx`와 두 가지 지출 한도 거부 응답, 즉 상한 초과 `429`와 `anthropic-ratelimit-unified-overage-disabled-reason: fetch_error`가 붙는 fail-closed `429 spend limit unavailable`에만 붙습니다(그 밖의 오류나 fail-open 전달에는 붙지 않음). `/audit`, 감사·아이덴티티 보존 sweep, group scope는 아직 구현하지 않았습니다. 전체 동작은 [Gateway spend limits](https://github.com/pleaseai/shunt/blob/main/docs/gateway-spend-limits.md)(영문)를 참고하세요.

인바운드 Codex 엔드포인트(`[server.codex_endpoint]`)도 같은 상한과 카운터로 검사하고 계측하므로, 하나의 상한이 두 표면에 걸친 주체의 지출을 함께 제한합니다. 모든 턴은 HTTP와 Responses WebSocket 모두에서 업스트림을 호출하기 전에 검사합니다. 주체는 정적 토큰 이름, 검증된 JWT 신원(`identity_claim`, 기본값은 이메일), 또는 `[server.auth]`가 없을 때의 `shunt:anonymous`입니다. 상한을 넘은 턴은 `429`를 받으며, `error.type`과 `error.code`는 `usage_limit_reached`이고, `resets_at`(에포크 초, 도달한 상한 중 가장 늦게 리셋되는 것), `retry-after`, `x-should-retry: false`가 붙고, `blocked_message`가 순수 ASCII이면 `x-codex-promo-message`로도 전달됩니다. `fail_closed_on_error`는 상한이 있는 주체를 같은 type으로, `resets_at`과 `retry-after` 없이 거부합니다. 완료된 턴은 Responses `usage`로 청구합니다. 캐시된 입력 토큰은 `cache_read` 요율, 나머지 입력은 `input` 요율이며 추론 토큰은 출력에 포함됩니다. 사용량 보고 없이 끝난 턴은 추정 입력 하한에 전달된 출력을 더해 청구합니다. 클라이언트에 보이는 동작은 [인바운드 Codex 엔드포인트](/ko/guides/inbound-codex-endpoint/#지출-한도)를 참고하세요.

## `[server.gateway]` (선택)

이 테이블은 Claude Code의 managed `forceLoginMethod: "gateway"`에서 사용하는 [OAuth device-flow gateway 로그인](/ko/guides/gateway-login/)을 활성화합니다. 테이블이 없으면 shunt는 `/.well-known/oauth-authorization-server`, `/oauth/device_authorization`, `/oauth/token`, `/device`, `/managed/settings`를 등록하지 않습니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `public_url` | 필수 | JWT issuer와 OAuth endpoint 기준으로 사용하는 외부 공개 HTTPS origin. `http`는 loopback에서만 허용 |
| `jwt_secret_env` | `SHUNT_GATEWAY_JWT_SECRET` | 32 bytes 이상의 HS256 signing secret을 담는 env 변수. **Deprecated**, 단독 사용 시 계속 완전히 지원됨 — [`session.jwt_secret`](#servergatewaysession-선택)로 대체됨 |
| `users_env` | `SHUNT_GATEWAY_USERS` | 쉼표로 구분된 `email:secret` approval user를 담는 env 변수 |
| `token_ttl_seconds` | `3600` | access token 수명. `expires_in`으로 반환. **Deprecated**, 단독 사용 시 계속 완전히 지원됨 — [`session.ttl_hours`](#servergatewaysession-선택)로 대체됨. 다만 시간 미만 수명을 지정할 수 있는 유일한 방법으로는 계속 남아 있음 |
| `trust_forwarded_for` | `false` | `/device` rate-limit identity로 `X-Forwarded-For`/`X-Real-IP`를 신뢰. client 제공 값을 교체하는 trusted proxy 뒤에서만 활성화 |
| `state_path` | `~/.shunt/gateway-sessions.json` | 재시작 후에도 refresh session을 유지하는 파일. token은 SHA-256 hash로 저장하고 Unix에서는 소유자 전용 권한(`0600`)으로 원자적으로 기록. `""`로 설정하면 memory-only session 사용(home directory를 찾지 못한 경우에도 동일). [`[store]`](#store-선택)를 설정하면 가져오기 원본으로만 쓰입니다 |

URL이 경로 등을 포함하지 않은 HTTPS origin이 아니거나(`http`는 loopback에서만 허용), TTL이 0이거나, secret이 없거나 32 bytes 미만이거나, user list가 비었거나 잘못되면 시작은 fail closed합니다. secret에는 `:`를 포함할 수 있으며 첫 번째 colon만 email과 secret을 구분합니다. `jwt_secret_env`와 `users_env`의 값도 다른 설정 파일 문자열과 마찬가지로 `${VAR}` / `${file:...}`로 쓸 수 있습니다([Secret 참조](#secret-참조) 참고). env-backed secret과 user 변경은 config reload 시 반영되지만, route tree는 boot 시 고정되므로 테이블 추가·제거에는 restart가 필요합니다.

deprecated 키와 그에 대응하는 `[server.gateway.session]` 대체 키를 함께 설정하면 키별로 시작이 실패합니다: `jwt_secret_env`와 `session.jwt_secret`를 함께 쓰면 오류이고, `token_ttl_seconds`와 `session.ttl_hours`를 함께 쓰면 오류입니다. 두 쌍을 교차해서 섞는 것(예: `session.jwt_secret`과 함께 `token_ttl_seconds`를 쓰는 것)은 문제없습니다. shunt는 deprecated 키가 설정 파일이든 `SHUNT_*` 환경 변수 override든 명시적으로 설정될 때마다 deprecation 경고를 한 번 기록하며, 그 키 자체가 전혀 설정되지 않아 기본값이 적용될 때만 조용히 넘어갑니다 — `jwt_secret_env`를 설정하지 않고 `SHUNT_GATEWAY_JWT_SECRET` env 변수에 secret 값만 담아 두는 설정은 그 변수가 deprecated 키 자체가 아니라 secret의 값을 담고 있을 뿐이므로 여전히 경고하지 않습니다. 쌍 중 한쪽만 설정된 경우 `session.*`이 있으면 그 값이, 없으면 deprecated 키가, 둘 다 없으면 기본값이 우선합니다.

발급된 bearer는 선택된 provider가 server-side credential을 주입할 때 `/v1/models`, `/v1/messages`, `/v1/messages/count_tokens`를 인증합니다. passthrough provider는 open 상태를 유지합니다. `[server.auth]`도 있으면 어느 credential이든 access를 허용합니다. refresh session은 기본적으로 재시작 후에도 유지됩니다. boot 시 `state_path`의 token hash를 복원하므로 사용자는 계속 silent refresh할 수 있습니다. 이 파일을 여러 shunt process가 동시에 공유하면 안 됩니다. `state_path = ""`이면 session은 memory-only이며, config reload에서는 유지되지만 shunt를 재시작하면 access JWT 만료 후 다시 로그인해야 합니다. Device grant와 rate-limit counter는 항상 memory-only이므로 로그인 도중 재시작하면 해당 시도만 손실됩니다. 만료된 grant와 idle rate-limit identity는 opportunistic하게 정리되며 각각 최대 4,096개로 제한됩니다. 사용한 refresh-token tombstone은 30일 동안 family당 최대 64개 유지되고, 30일 동안 사용하지 않은 active refresh token은 만료됩니다.

### `[server.gateway.session]` (선택)

Claude 앱의 gateway `session:` 블록과 대응됩니다:

```toml
[server.gateway.session]
jwt_secret = "${SHUNT_GATEWAY_JWT_SECRET}"
ttl_hours = 1
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `jwt_secret` | 이 테이블이 있으면 필수 | HS256 signing secret, 32 bytes 이상의 entropy 필요(예: `openssl rand -base64 32`). 단일 문자열이거나, rotation을 위한 배열도 가능 — index 0이 새 토큰에 서명하고 모든 항목이 검증에 쓰임 |
| `ttl_hours` | `1` | access token 수명(시간 단위, 정수) |

`jwt_secret`은 `Secret` 타입 필드입니다: 다른 설정 파일 문자열과 마찬가지로 `${VAR}` / `${file:/절대/경로}`를 쓸 수 있고([Secret 참조](#secret-참조) 참고), 진단 출력에서는 redact됩니다. 기존 세션을 무효화하지 않고 rotate하려면 새 secret을 배열 앞에 추가하고, `ttl_hours`만큼 기다려 기존 access token이 만료되게 한 뒤, 이전 항목을 제거하세요:

```toml
[server.gateway.session]
jwt_secret = ["new-secret-value", "old-secret-value"]
```

### `[[server.gateway.policies]]` (선택)

`[server.gateway]`가 있으면 인증된 `GET /managed/settings`가 등록되고, 순서가 있는 비어 있지 않은 policy 목록은 이 managed document를 제공합니다. 각 policy는 선택적 `[server.gateway.policies.match]`와 필수 open-schema `[server.gateway.policies.cli]` object를 가집니다. `match` 생략, `match = {}`, 또는 `emails` 없음은 catch-all입니다. 명시적으로 빈 `emails` 목록이나 빈 entry는 시작 오류입니다.

모든 catch-all policy를 순서대로 merge한 뒤, 대소문자를 무시하고 정확히 일치하는 첫 번째 email policy를 위에 merge합니다(`match.emails` 항목과 로그인한 email을 모두 소문자로 바꿔 비교). object는 재귀 merge하고 array는 교체하되, key에 `deny`가 포함된 array는 중복 없는 union으로 합칩니다. 알려진 key는 시작과 hot reload 때 검증합니다. `availableModels`는 string만 담은 array여야 하고, `env`는 string·number·boolean scalar value만 담은 table이어야 합니다. 알려지지 않은 key는 open-schema로 유지하지만, 모든 value는 JSON으로 표현할 수 있어야 하며 non-finite float는 거부됩니다.

`policies`가 없으면 endpoint는 `404`를 반환합니다. policy가 구성됐지만 일치하는 user-specific 또는 catch-all settings가 없으면 telemetry 활성 시 telemetry 전용 `settings.env`를, 비활성 시 `settings: {}`를 담은 `200`을 반환합니다. response에는 `uuid`, `checksum`, checksum을 담은 quoted `ETag`가 있으며, 일치하는 `If-None-Match`에는 `304`를 반환합니다.

해석된 `cli.availableModels`는 gateway JWT request의 `/v1/messages`와 `/v1/messages/count_tokens`에 적용됩니다. top-level `model` 끝의 Claude Code context-window hint(`[1m]` 또는 `[1M]`) 하나를 제거한 뒤 비교하며, 목록에 없으면 `400 invalid_request_error`로 거부합니다. static `[server.auth]` credential은 gateway policy user를 식별하지 않으므로 이 제한을 받지 않습니다.

### `[server.gateway.desktop_bootstrap]` (선택)

디바이스 코드 로그인 뒤 Claude Desktop의 [bootstrap 로그인](/ko/guides/connect-claude-desktop/#bootstrap-로그인-디바이스-코드)이 가져가는 구성 엔드포인트 `GET /user/bootstrap`을 제공합니다. 이 테이블이 없으면 라우트는 `404`를 반환합니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `template` | 필수 | 최상위가 object인 JSON 파일 경로. 설정 로드와 `shunt check` 때 존재하고 파싱되어야 하며, 요청마다 읽으므로 수정 내용은 재시작 없이 적용됩니다. 상대 경로는 설정 파일이 아니라 shunt의 작업 디렉터리를 기준으로 해석됩니다 |

파일은 경로만 가능하고 URL은 지원하지 않습니다. 응답은 템플릿 그대로이며, 문자열 값 안의 `${user.email}`, `${user.sub}`, `${user.name}`만 로그인한 사용자의 값으로 바뀝니다(알 수 없는 `${...}` 토큰과 객체 키는 그대로 둡니다). `[[server.gateway.policies]]`가 없거나, policy의 `match.emails`에 사용자가 포함되거나, catch-all policy가 있으면 그 사용자는 대상이며, 그 외 사용자는 `403`을 받습니다.

```toml
[server.gateway.desktop_bootstrap]
template = "/etc/shunt/claude-desktop-bootstrap.json"
```

### `[server.gateway.telemetry]` (선택)

`forward_to`는 필수 base OTLP/HTTP `url`, 선택적 string `headers` map, signal별 opt-in boolean(`metrics` 기본 `true`, `logs`/`traces` 기본 `false`)을 가진 destination array입니다. `headers`의 각 값은 redacting secret 타입으로 진단 출력에서 `[redacted]`로 표시됩니다([Secret 참조](#secret-참조) 참고). signal을 하나 이상 opt-in한 목록은 managed `settings.env`에 값 6개를 주입합니다. `CLAUDE_CODE_ENABLE_TELEMETRY=1`, 각 `OTEL_METRICS_EXPORTER`/`OTEL_LOGS_EXPORTER`/`OTEL_TRACES_EXPORTER`는 해당 signal을 opt-in한 destination이 있으면 `otlp`, 없으면 `none`, `OTEL_EXPORTER_OTLP_ENDPOINT=public_url`, `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`입니다. 어떤 signal도 opt-in되지 않았으면 아무것도 주입하지 않습니다. 충돌 시 policy env value가 우선합니다. 같은 목록이 inbound ingest도 구동합니다(M-C, #189). `[server.gateway]`가 있으면 항상 등록되는 `POST /v1/{metrics,logs,traces}` 라우트가 클라이언트의 OTLP payload를 받아 해당 signal을 opt-in한 모든 destination에 verbatim으로 relay하고, opt-in한 destination이 없는 signal은 수신 후 폐기합니다. `logs`/`traces`가 기본 off인 이유는 Claude Code log record와 span에 command line, prompt, 파일 경로가 담길 수 있기 때문입니다.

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
headers = { "x-api-key" = "..." }
```

기본적으로 `/device`는 forwarding header를 무시하고 socket peer를 rate limit합니다. shunt가 client 제공 forwarding header를 제거하고 자체 값을 설정하는 trusted reverse proxy를 통해서만 도달 가능한 경우에만 `trust_forwarded_for = true`를 설정하세요. 직접 노출된 gateway에서는 활성화하지 마세요.

## `[server.codex_endpoint]` (선택)

이 테이블은 **Codex CLI**가 `base_url`을 shunt로 지정하고 ChatGPT/Codex OAuth 계정 풀 사이에서 load balancing될 수 있도록 inbound OpenAI Responses passthrough를 활성화합니다([상세](/ko/guides/inbound-codex-endpoint/)). 테이블이 없으면 해당 route는 등록되지 않습니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `provider` | `codex` | 어떤 route에도 `model`이 일치하지 않는 inbound request를 처리할 `[providers.<name>]` 테이블 이름. `auth = "chatgpt_oauth"`를 사용해야 함 |
| `routes` | `[]` | 선택적인 모델별 라우팅(아래 참고) |

`/backend-api/codex/responses`, `/responses`, `/v1/responses` 각각에 `POST`와 `GET`(WebSocket 업그레이드)을 등록하며, 모두 지정한 provider의 account pool이 처리합니다. `[server.auth]`가 있으면 다른 server-side credential route처럼 유효한 client token을 요구합니다. `[server.auth]`가 없으면 operator의 Codex credential을 주입하면서도 접근 가능한 누구에게나 **open** 상태이므로 loopback 외 환경에서는 반드시 보호하세요. `/v1/messages`와 달리 request는 Anthropic Messages로 변환하거나 그 반대로 변환하지 않고 upstream과 verbatim relay합니다.

### `[[server.codex_endpoint.routes]]` (선택)

각 항목은 위의 고정 `provider` 대신 특정 모델 하나를 다른 Responses 호환 upstream으로 보냅니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `model` | *(필수)* | Codex 클라이언트가 Responses 본문에 보내는 공개 모델 id. **정확 일치**이며 **대소문자를 구분**합니다 — prefix 매칭도, `[1m]` 제거도, 문자 집합 제한도 없으므로 `MiniMax-M3`, `openai/gpt-5.6-sol`, `~openai/gpt-latest` 같은 벤더 슬러그도 적은 그대로 라우팅됩니다 |
| `provider` | *(필수)* | 이 모델을 제공할 provider. `kind = "responses"`여야 하며 자격 증명이 없는 auth 모드(`passthrough` 또는 `none`)를 쓰면 안 됩니다 |
| `upstream_model` | `model` | upstream으로 보낼 모델 id. `model`과 다르면 shunt가 본문 최상위 `model`만 바꾸고 나머지 필드는 그대로 둡니다 |

알 수 없는 provider, `responses`가 아닌 provider, 자격 증명이 없는 인증 모드(`passthrough` 또는 `none`)를 쓰는 provider로 향하는 route는 검증에서 거부되며 중복된 `model`이나 빈 필드도 거부됩니다. route는 라이브 config 스냅샷에서 읽으므로 추가·수정·삭제가 **리로드** 시점에 반영됩니다. 재시작이 필요한 것은 `[server.codex_endpoint]` 테이블 자체를 켜고 끌 때뿐입니다. ChatGPT가 아닌 provider로 라우팅된 request는 새 헤더 허용 목록에서 시작합니다. 클라이언트에서는 `content-type`(없으면 `application/json`)과 `accept`만 가져오고, shunt가 해석된 자격 증명, flavor 게이트를 통과한 `OpenAI-Beta`, `xai_oauth` 라우트의 Grok CLI identity 헤더 세트, 그리고 호스트가 정확히 `api.openai.com`이고 비어 있지 않은 conversation id가 해석된 `api_key` 라우트에 새로 생성한 `session-id`, `thread-id`, `x-client-request-id`, `x-codex-window-id`를 추가합니다. 호출자가 보낸 자격 증명, Codex identity, session, `x-codex-*` 헤더는 계속 제거됩니다. xAI와 다른 서드파티 OpenAI 호환 호스트에는 친화도 헤더가 추가되지 않으며, API 키 경로는 `accept: text/event-stream`을 새로 만들지 않습니다. 요청은 identity 인코딩 본문과 자격 증명 하나만 사용하며 페일오버는 없습니다. `xai_oauth` route에서 그 자격 증명은 xAI 풀이 비어 있지 않을 때 풀 선택 순서에서 로그인을 불러올 수 있는 첫 번째 계정입니다(프로바이더의 `account`/`accounts` 범위, `priority`, `disabled`, 관리자 일시정지가 모두 적용됨). xAI 풀이 비어 있으면 레거시 `~/.shunt/xai-auth.json`입니다. 로그인을 불러오지 못한 계정은 쿨다운되고 건너뛰지만, 업스트림에서 실패한 요청을 다른 계정으로 다시 보내지는 않습니다.
같은 옵트인이 `GET /models`와 `GET /backend-api/codex/models`를 등록하며, 이 경로들은 일반 모델 탐색 인증 게이트 후 유효한 Codex 폴백 `{"models":[]}`를 반환합니다. 공유 `GET /v1/models`에서도 `client_version` 쿼리가 있으면 Anthropic 형태의 헤더보다 우선하여 Codex 빈 형태를 선택합니다. `client_version`이 없으면 기존 Anthropic 탐색 응답은 변경되지 않습니다. shunt는 불완전한 Codex `ModelInfo` 행을 만들지 않습니다.

## `[server.usage]` (선택)

이 테이블은 공유 계정 풀의 쿼터 상태를 정제해 집계한 클라이언트용 `GET /usage`를 등록하므로, 관리자 화면 없이도 클라이언트가 스로틀링을 예상할 수 있습니다([엔드포인트 상세](/ko/reference/endpoints/)). 테이블이 없으면 라우트도 등록되지 않습니다.

현재 이 테이블에는 키가 없으며, 존재만으로 활성화됩니다. [`[server.auth]`](#serverauth-선택) 또는 [`[server.gateway]`](#servergateway-선택)가 필수입니다. 엔드포인트는 클라이언트 토큰이나 게이트웨이 로그인으로 호출자를 식별하므로 둘 다 없이 `[server.usage]`를 설정하면 시작이 실패하고(`UsageEndpointRequiresAuth`), 인증 없이 풀 텔레메트리를 제공하지 않습니다.

`GET /usage`는 `/v1/messages`와 같은 클라이언트 토큰(구성된 헤더, `x-api-key`, `Authorization: Bearer`)이나 `Authorization: Bearer`로 보낸 [게이트웨이 로그인](/ko/guides/gateway-login/) 액세스 토큰(`shunt gateway claude` 세션이 보내는 값)으로 인증하고 창별 잔여 여유(해당 창을 보고한 비활성 아님 계정들의 `mean(clamp(cap - utilization, 0, 1))`, 여기서 `cap`은 그 창에 대해 계정에 적용되는 `max_utilization*` 하드 캡이며 적용되는 캡이 없으면 `1.0`, 즉 캡이 계정을 제외하기 전까지 풀 전체 용량 중 아직 쓸 수 있는 비율 — 소진된 계정 9개와 캡 없는 새 계정 1개면 `0.1`, 50% 캡 아래에서 44%인 계정은 `0.06`으로 계산됨. 캡이 이미 해당 창의 요청에서 제외한 계정은 0으로 계산되며 `5h` 또는 `7d` 캡은 Fable 요청에서도 그 계정을 제외함 — 풀 전체 집계이지 다음 요청이 통과될지에 대한 예측은 아님), 그 계정들이 보고한 리셋 시각 중 가장 이른 값, `ok`/`degraded`/`exhausted`/`capped` 상태를 반환합니다. 계정 이름, 수, priority, `disabled`, 임계값, 계정별 수치는 노출하지 않습니다. 비활성 계정이 아닌 계정 중 해당 창을 보고한 계정이 하나도 없을 때만 창이 `null`입니다. Codex 응답의 `x-codex-*` 헤더는 5시간 및 공유 주간 창을 채웁니다. Codex 자체에는 Fable 범위(`7d_oi`) 신호가 없지만 혼합 프로바이더 풀에서는 다른 프로바이더가 집계 Fable 값을 제공할 수 있습니다. 양수 `usage_refresh_seconds`를 설정하면 선택적인 `wham/usage` 폴러도 imported이며 갱신 가능한 `chatgpt_oauth` 계정의 해당 창을 채웁니다. 폴링은 기본적으로 꺼져 있습니다.

응답은 풀 전체 집계를 `pool`에 담고, `providers`에는 풀링되는 프로바이더별로 같은 정제된 집계를 구성된 프로바이더 이름(`[providers.<name>]`의 `<name>` 또는 `[[upstreams]]` 항목의 `name`이며, 계정 신원이 아님)을 키로 담습니다. 모델을 그 키에 대응시키는 것은 클라이언트의 몫입니다. [`GET /routes`](/ko/reference/endpoints/)는 `[[routes]]`에 명시된 모델만 다루고, `[[models]].upstream_model`, `[[route_prefixes]]`, `server.default_provider` 매핑을 노출하는 엔드포인트는 없으며, `GET /v1/models` 항목에는 프로바이더 필드가 없습니다. 혼합 풀에서 `pool`은 모든 프로바이더의 계정을 하나의 평균으로 섞어 보고하므로, 특정 프로바이더로 라우팅하는 클라이언트는 해당 프로바이더의 여유분과 상태를 `providers.<name>`에서 읽어야 합니다. 풀링되지 않는 인증 모드의 프로바이더는 생략되며, Fable 범위 신호가 없는 프로바이더의 `fable` 창은 `pool`이 값을 보고하더라도 `null`입니다. 전체 형태는 [엔드포인트 레퍼런스](/ko/reference/endpoints/)를 참고하세요.

## `[server.pool]` (선택)

계정 풀을 위한 쿼터 인지 로드 밸런싱 튜닝 — Claude(Anthropic)([상세](/ko/guides/anthropic-multi-account/#선택-튜닝-serverpool))와, 이슈 #195부터는 Codex/ChatGPT([상세](/ko/guides/codex-multi-account/)). 테이블이 없으면 선택은 이 테이블이 존재하기 이전과 동일하게 단일 내장 `0.98` 임계값을 사용합니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `hard_threshold` | `0.98` | 모든 쿼터 창에 대한 안전 백스톱; 이 값 이상인 계정은 사용 가능한 계정 중 항상 마지막으로 정렬됨 |
| `default_threshold` | 미설정 | 더 구체적인 값이 없는 모든 창에 적용되는 소프트 기본 임계값 |
| `default_threshold_5h` | 미설정 | 5시간 창의 소프트 기본값 |
| `default_threshold_7d` | 미설정 | 공유 주간(`7d`) 창의 소프트 기본값 |
| `default_threshold_fable` | 미설정 | fable 전용 주간(`7d_oi`) 창의 소프트 기본값 |
| `default_max_utilization` | 미설정 | 더 구체적인 값이 없는 모든 창의 하드 캡 기본값; 이 값 이상인 계정은 선택에서 제외됨 |
| `default_max_utilization_5h` | 미설정 | 5시간 창의 하드 캡 기본값 |
| `default_max_utilization_7d` | 미설정 | 공유 주간(`7d`) 창의 하드 캡 기본값 |
| `default_max_utilization_fable` | 미설정 | fable 전용 주간(`7d_oi`) 창의 하드 캡 기본값; Fable 모델 요청에만 적용됨 |
| `burn_rate_avoidance` | `false` | 창이 리셋되기 전에 소프트 임계값을 소진할 것으로 예측되는 계정도 함께 회피 |
| `sort_by_reset` | `false` | 번-레이트 헤드룸 대신 사용 가능한 계정을 쿼터 리셋이 가장 빠른 순(오름차순; 알 수 없는 리셋은 맨 뒤)으로 정렬. `shunt.toml`을 편집하지 않고 관리자 대시보드나 `PATCH /admin/api/pool`로 런타임에 토글 가능 — [풀 계정 제어](/ko/guides/pool-account-controls/) 참고. 페일오버 순서와 세션 없는 트래픽의 순서에만 영향을 주며, 세션 바인딩을 배치하거나 옮기지 않음 |
| `assignment` | `spread` | 새 세션을 어느 계정에 바인딩할지 정하는 방식([세션 바인딩](/ko/guides/anthropic-multi-account/#세션-바인딩)). `spread`는 정상 계정들에 대한 rendezvous 해시로 배치하며 `priority`를 무시. `soonest_weekly_reset`은 `priority` 순, 그다음 적용되는 주간 리셋이 가장 빠른 순(알 수 없는 리셋은 맨 뒤)으로 배치. 값은 대소문자를 구분하며, 그 밖의 값은 설정 오류 |
| `usage_refresh_seconds` | 비활성(`0`/미설정) | Claude `GET /api/oauth/usage`, Codex `GET /wham/usage`, Antigravity `POST :retrieveUserQuotaSummary`, 풀에 등록된 xAI(Grok) 계정의 `GET /billing` 폴링 간격(초); 60 미만의 양수 값은 60초 하한으로 올림 |
| `state_path` | 미설정 | 풀의 계정별 쿼터 상태와 세션 바인딩을 저장할 파일; 재시작 시 빈 풀 대신 마지막으로 관측된 사용률에서 워밍업하고, 각 세션을 원래 계정에 유지. 미설정이면 영속화 비활성(기본값). [`[store]`](#store-선택)를 설정하면 저장소가 쿼터와 바인딩을 보관하고 이 파일은 가져오기 원본으로만 쓰입니다 |
| `ramp_initial_concurrency` | 비활성(`0`/미설정) | 폭주 제어: 방금 트래픽을 받기 시작한 계정 아이덴티티의 초기 동시 허용치. `0` 또는 미설정이면 허용 게이팅 비활성 |
| `reprobe_seconds` | 이 테이블이 존재하면 `900`; `0`이면 비활성 | 오래된 근접 쿼터 Codex/ChatGPT 계정을 위한 기회적 재탐침 간격(초); 60 미만의 양수 값은 60초 하한으로 올림. `0`이면 재탐침 비활성; `[server.pool]` 자체가 없으면 이 값과 무관하게 재탐침 비활성(#135 이전 동작). 비WS outbound Responses 선택과 선택형 inbound Codex HTTP 엔드포인트는 재탐침을 유지하며, WebSocket을 켠 outbound 선택은 비활성화 |

각 창 `X`에 대해 유효 소프트 임계값은 계정 `threshold_X` → 계정 `threshold` → `default_threshold_X` → `default_threshold` → `hard_threshold` 순으로 결정되며 `hard_threshold`가 상한입니다. 모든 임계값은 `[0.0, 1.0]` 범위의 사용률입니다. 선택에 임계값과 번레이트가 적용되는 두 계열은 Anthropic과 Codex/ChatGPT입니다. Anthropic은 `anthropic-ratelimit-unified-*` 헤더, Codex/ChatGPT는 `x-codex-*` 5시간/주간 윈도우를 사용합니다(Codex에는 Fable 전용 `7d_oi`가 없습니다). `usage_refresh_seconds`는 imported `antigravity_oauth` 계정도 Code Assist `retrieveUserQuotaSummary` RPC로 폴링합니다. Antigravity summary는 **Gemini Models**와 **Claude + GPT Models**라는 두 개의 공유 쿼터 풀을 반환하며, 계정 플랜에서 제공되는 경우 각 풀에 5시간 및 주간 윈도우가 있습니다. 이 값은 대시보드 표시 전용이며 풀 선택에는 사용되지 않습니다.

하드 캡은 소프트 임계값과 별개입니다. 각 창 `X`에 대해 유효 하드 캡은 계정 `max_utilization_X` → 계정 `max_utilization` → `default_max_utilization_X` → `default_max_utilization` → 캡 없음 순으로 결정됩니다. `hard_threshold`로 제한되지 않으며, 계정 캡은 `[server.pool]`이 없어도 동작합니다. 스토어 스캔으로 찾은 계정(`[[providers.X.accounts]]` 항목이 없는 계정)은 풀 기본값만 받습니다. 모든 캡은 `[0.0, 1.0]` 범위의 사용률이며, 그 밖의 값은 시작과 `shunt check`를 실패시킵니다. 계정을 재정렬만 하는 `threshold_*`와 `hard_threshold`와 달리, 적용되는 창에서 관측된 사용률이 캡 이상인 계정은 선택에서 제외됩니다. 5시간 캡과 공유 주간 캡은 모든 요청에 적용되고, Fable 캡은 Fable 모델 요청에만, 그리고 해당 계정의 `7d_oi` 사용률이 관측된 뒤에만 적용됩니다. 사용률이 관측되지 않은 창은 제외하지 않습니다. 제외된 계정은 사용률이 캡 아래로 내려가면 자동으로 다시 선택 대상이 됩니다. 창 리셋 또는 만료, 더 낮은 관측값, 구성 리로드 시 캡 상향이 그 경로입니다. 캡은 새 라우팅만 막으며 정밀한 예산이 아니고 디스패치된 요청을 위해 사용량을 미리 확보하지도 않으므로, 진행 중이거나 동시에 들어온 요청은 소비하는 만큼 캡을 초과할 수 있습니다. 캡 때문에 선택 가능한 계정이 풀에 남지 않으면 shunt는 게이트웨이가 만든 HTTP `429` `rate_limit_error`("all selectable accounts for provider '…' are at their max_utilization cap for this request")를 반환하며, 가장 이른 재선택 가능 시각을 알면 `retry-after`를 붙입니다. 업스트림 `429`와 마찬가지로 [`[[upstreams]]`](#upstreams-순서가-있는-페일오버) 페일오버 체인을 진행시키므로, 뒤의 업스트림(종량제일 수 있음)이 요청을 처리하고, 어느 것도 처리하지 못할 때만 클라이언트가 `429`를 받습니다. 단, 이미 Codex/ChatGPT 풀로 커밋된(HTTP `200`이 전송된) 스트리밍 요청은 뒤의 업스트림이 처리하지 못하면 HTTP `429`와 `retry-after` 헤더 없이 스트림 안의 종료 SSE `error` 이벤트를 받습니다. 인바운드 Codex 엔드포인트에서는 같은 오류가 OpenAI 오류 형태로 반환됩니다. 캡은 Claude OAuth 풀(5h, 7d, `7d_oi`)과 Codex/ChatGPT 풀(5시간 및 주간 창; Fable 키는 여기서 무효)에서 유효하고, Kimi OAuth 풀에서도 Kimi 업스트림이 사용률 헤더를 보고하면 캡이 적용됩니다. 지금까지 보고가 관측된 적이 없어 실제로는 비활성 상태이며, 관측되지 않은 창은 제외하지 않습니다. Antigravity 쿼터는 캡에 반영되지 않습니다. 관리자 대시보드는 캡이 걸린 계정을 "Capped"로, Fable 전용 캡이면 "Capped (Fable)"로 표시하고 설정된 각 캡을 계정의 사용량 막대와 풀 표에 나타내며, `GET /admin/api/pool`은 계정별로 확정된 `max_utilization_5h`, `max_utilization_7d`, `max_utilization_fable`을 보고합니다(비율이며, 해당 창에 적용되는 캡이 없으면 `null`). `GET /usage`는 사용 가능한 계정이 없고 활성화된(`disabled`가 아닌) 계정 중 일시 정지되지 않은 계정 하나 이상에 캡이 걸려 있으면 풀 상태 `capped`를 보고합니다. 예: 계정에 `max_utilization_fable = 0.5`를 두면 Opus는 계속 그 계정을 쓰는 동안 Fable은 그 계정의 Fable 주간 버킷의 약 50%까지만 사용합니다.

계정 수준 키 `max_utilization`, `max_utilization_5h`, `max_utilization_7d`, `max_utilization_fable`은 각 `[[providers.X.accounts]]` 항목에 설정합니다. 자세한 내용은 영문 레퍼런스의 [accounts 표](/reference/configuration/#providersnameaccounts)를 참고하세요.

양수 `usage_refresh_seconds`는 Claude의 공식 usage API, Codex/ChatGPT의 비공식 `wham/usage`, Antigravity의 비공개 `retrieveUserQuotaSummary` RPC, 풀에 등록된 갱신 가능한 xAI 계정(스토어 로그인과 `credentials` 파일이 있는 인라인 항목)용 Grok CLI 프록시의 비공개 `billing` 엔드포인트를 대상으로 백그라운드 폴러를 시작합니다. 미설정 또는 `0`이면 비활성(기본값)입니다. imported(갱신 가능) 계정만 폴링하며, 장기 `claude setup-token`과 `token_env` 자격 증명은 건너뜁니다. Claude는 보고된 각 윈도우의 사용률·리셋 시각·사용률 관측 시각을 보정하되 status freshness는 헤더에서 유지합니다. Codex는 사용률과 관측 시각을 보정하고 리셋 메타데이터는 응답에서, status는 헤더에서 유지합니다. 미래의 저장된 리셋은 보존하고 이미 지난 리셋만 새 사용률을 쓰기 전에 지우며 wham의 `reset_at`은 실제 리셋 메타데이터로 채택하지 않습니다. Antigravity는 프로덕션 호스트 표기를 기존 daily-host resolver로 정규화하고 Gemini / Claude+GPT grouped windows를 대시보드용 quota-bucket 필드에만 기록합니다. generic 선택용 quota state에는 반영하지 않습니다. xAI는 풀에 등록된 각 계정의 크레딧 합계와 제품별 사용량(예: "Grok Build")을 같은 방식으로 표시 전용으로 기록하며, 제공자가 추론 요청을 어느 호스트로 보내든 항상 Grok CLI 프록시에 요청합니다. 비공개 schema는 fail-soft하게 처리하며 간격은 부팅 시 고정되고 설정 리로드는 폴러를 시작·중지·재조정하지 않습니다.

`state_path`는 풀의 쿼터 상태(모든 provider 계정의 창별 사용률과 각 창의 고유 리셋 시각, 사용률과 status의 독립 관측 시각 및 캡처한 status 리셋 경계)를 디스크에 저장합니다. 세션 바인딩도 같은 버전 3 파일의 선택적 `bindings` 배열로 저장합니다. 각 항목에는 provider, 세션의 SHA-256 hex 해시(원본 ID는 저장하지 않음), 바인딩된 계정, 시 단위로 내림한 `last_used`가 들어갑니다. 이전 릴리스는 이 파일을 읽고 배열을 무시하며, 복원 시 만료된 바인딩과 계정이 더 이상 설정에 없는 바인딩은 버립니다. 이 값도, 같은 상태를 자체적으로 저장하는 `[store]`도 없으면 재시작이 빈 풀로 시작해, 각 계정이 재시작 후 첫 응답 전까지 미관측 상태로 보이면서 burn-rate 회피가 비활성화되고 `GET /usage`가 트래픽으로 풀이 다시 채워질 때까지 빈 값을 반환합니다. 이 파일은 권위 있는 소스가 아니라 best-effort 캐시이며, `[store]`가 없으면 파일이 없거나·오래됐거나·손상돼도 부팅 실패로 이어지지 않습니다. `[store]`가 설정돼 있으면 첫 부팅에서 이 파일을 한 번 import합니다. 파일이 없으면 건너뛰고 나중에 생긴 파일도 import하지 않지만, 파일을 읽을 수 없거나 유효한 JSON이 아니거나 지원하지 않는 버전이면 시작을 멈춥니다. 쿼터는 어차피 업스트림 응답에서 재도출되므로 cold start만 발생합니다. 세션 바인딩은 재도출되지 않으므로, 잃으면 기존 세션이 다시 배치되며 다른 계정으로 갈 수 있습니다. 쓰기는 비공개 temp 파일(Unix에서 `0600`)을 대상 위로 원자적으로 rename하는 방식이며, 쿼터나 세션 바인딩이 변경됐을 때만 백그라운드 타이머로 이뤄집니다. 쓰기에 실패하면 다음 tick에서 재시도합니다. 쿨다운은 저장되지 않고(재시작 시 소멸), 복원된 창 중 이미 리셋이 지난 것은 복원 시 import 단계에서 첫 선택이나 snapshot보다 먼저 폐기됩니다. 사용률은 자체 관측 시각 상한과 해당 창의 리셋 중 이른 시각에 만료되고, 상한만 지났으면 해당 창의 미래 리셋을 남깁니다. status는 자체 관측 시각 상한과 관측 때 캡처한 status 리셋 경계 중 이른 시각에 만료되며 캡처한 경계도 함께 지워집니다. 버전 2 파일은 명시적 migration 경로로 버전 3으로 다시 쓰며, `observed_at_status`가 없는 집계 `status`는 저장된 `reset_5h`, `reset_7d`, `reset_7d_oi` 중 가장 이른 리셋을 변경할 수 없는 기한으로 포착합니다. 그 리셋이 이미 지났으면 만료된 리셋, stamp가 없는 집계 `status`, 합성한 stamp를 같은 import에서 함께 제거합니다. 7일이라는 타당한 범위를 넘는 미래 리셋은 부팅 시각부터 7일 후를 상한으로 삼고, 리셋이 없으면 부팅 시각부터 7일 cap을 시작합니다. 이미 stamp된 v2 값은 리셋으로 다시 해석하지 않지만, 일반 import는 고아 메타데이터를 정규화하고 경과한 신호를 만료시키며 미래 시각을 부팅 시각으로 보정하고, 남은 stamp 없는 집계에는 필요하면 부팅 시각을 넣습니다. 이후 reset-only나 usage 갱신은 포착한 기한을 연장하지 않으며 v3으로 다시 쓴 뒤 두 번째 복원에서도 같은 상태를 유지합니다. 버전 3의 리셋 없는 status는 reset-only 갱신 뒤에도 리셋 없는 상태로 유지됩니다. 시각이 찍힌 집계 status는 자체 관측 시각의 7일 상한과 관측할 때 함께 받은 `anthropic-ratelimit-unified-reset` 중 더 이른 시각에 만료됩니다. 경로는 부팅 시 고정되며, 설정 리로드는 영속화를 시작·중지하거나 경로를 바꾸지 않습니다.

양수 `ramp_initial_concurrency`는 모든 계정 풀에 **폭주 제어**(storm control)를 활성화합니다: 페일오버 전환 후에는 진행 중인 동시 요청이 방금 선택된 계정에 한꺼번에 몰릴 수 있습니다. 게이트를 켜면, 방금 트래픽을 받기 시작한 아이덴티티(신규, 쿨다운에서 복귀, 또는 60초간 유휴)는 최대 구성된 개수만큼의 동시 요청만 허용합니다; 성공 응답마다 허용치가 두 배로 늘고(슬로 스타트), 페일오버에 해당하는 실패는 램프를 다시 시작하며, 거부된 요청은 선택 순서상 다음 계정으로 넘어갑니다. 마지막 남은 후보는 게이트와 무관하게 항상 시도되므로, 게이팅은 요청을 미룰 수는 있어도 게이트가 없었다면 서빙됐을 요청을 실패시키는 일은 절대 없습니다. 이는 곧 풀의 모든 계정이 하나의 업스트림 아이덴티티로 귀결되면 사실상 게이트가 없는 것과 같다는 뜻이기도 합니다: 유일한 후보가 곧 마지막 후보이므로, 이 설정은 서로 다른 계정 아이덴티티가 둘 이상일 때만 효력이 있습니다.

`reprobe_seconds`는 out-of-band usage 폴러가 없거나 다음 폴링을 기다리는 Codex/ChatGPT 풀을 위한 안전망입니다. rotation 대표 계정이 Codex/ChatGPT 계열이고 근접 쿼터이며 쿨다운이 아니고 최신 관측 시각이 이 간격보다 오래됐으면 간격당 한 번 선택 순서 맨 앞으로 승격하고 예약합니다. 신선도는 네 논리 값으로 판단합니다. 5h, 공유 7d, Fable 7d_oi에서는 각각 사용률 관측 시각과 status 관측 시각 중 최신 값을 사용하고, 네 번째 값으로 독립된 aggregate status 관측 시각을 사용합니다. 사용률만 갱신하는 폴링은 사용률 신선도만 갱신하고 창별 status 신선도는 갱신하지 않습니다. admission이나 자격 증명 확인에 실패하면 예약을 취소하고 첫 실제 HTTP 전송이 시작될 때 probe 시각과 `shunt.pool.reprobes`를 커밋합니다. 그러면 다음 실제 요청이 그 계정의 쿼터를 갱신하므로 먼 미래의 주간 리셋까지 계정이 계속 배제 상태로 남는 일을 막습니다. Codex/ChatGPT 계정만 대상입니다. Claude와 Kimi는 일반 429 거부 시 더 느린 쿨다운 복구(`PauseSame`, 최대 5분)를 쓰므로 기회적 탐침이 실제 요청을 지연시킬 위험이 있고 Claude 계정에는 대신 위의 `usage_refresh_seconds`가 있습니다. 구성한 폴러는 imported이며 갱신 가능한 `chatgpt_oauth` 계정에만 조기 복구를 제공하고, 폴러가 없거나 대상이 아닌 계정의 outbound 마크는 관측시각 기반 창 수명 경계에서 만료됩니다. 재탐침은 out-of-band 메타데이터 폴링인 `usage_refresh_seconds`와 달리 승격마다 실제 업스트림 요청 하나만큼의 트래픽 비용이 듭니다. 프로바이더의 WebSocket 전송을 켜면 outbound Responses 풀은 예약을 만들지 않고 재탐침을 억제합니다. 선택형 inbound Codex HTTP 엔드포인트는 계속 탐침하며 해당 프로바이더의 `shunt.pool.reprobes`는 inbound 탐침만 셉니다.

## `[server.status]` (선택)

provider Statuspage `summary.json` 엔드포인트를 관측 목적으로만 백그라운드 폴링합니다. 이 정보는 라우팅, 페일오버, pool/cooldown 동작에 영향을 주지 않습니다. 공유 상태는 `shunt.upstream.status` 메트릭과 admin dashboard의 "Upstream status" 영역에만 표시됩니다. 테이블이 없거나 `sources`가 비어 있으면 poller가 시작되지 않습니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `refresh_seconds` | `300` | polling 간격(초). 60 미만의 양수는 60초로 올림. `0`이면 polling 비활성 |
| `sources` | `[]` | polling할 Statuspage `summary.json` 엔드포인트별 `{ provider, url }` 테이블 배열 |

```toml
[server.status]
refresh_seconds = 300

[[server.status.sources]]
provider = "claude"
url = "https://status.claude.com/api/v2/summary.json"
```

각 source에는 비어 있지 않은 고유 `provider` label과 query, fragment, embedded credential이 없는 `http`/`https` URL이 필요합니다. 잘못된 설정은 시작 시 거부됩니다. 아직 첫 polling이 끝나지 않은 source는 `unknown`으로 표시되며, polling 실패·non-2xx response·1 MiB 초과 body·잘못된 JSON·알 수 없는 indicator도 false all-clear 대신 `unknown`으로 저장됩니다.

## `[[upstreams]]` (순서가 있는 페일오버)

`[[upstreams]]`는 이름이 지정된 업스트림의 순서 있는 배열입니다. 선언 순서가 전역 페일오버 순서이며, 모델의 `[models.upstream_model]` 맵이 참여할 항목을 선택합니다. 맵에 적힌 텍스트 순서는 라우팅에 영향을 주지 않습니다.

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

이 예시는 `anthropic-primary`, `kimi-overflow`, `codex-fallback` 순서로 시도합니다. 모델 맵에 없는 업스트림은 참여하지 않습니다.

| 키 | 필수 | 의미 |
| :-- | :-- | :-- |
| `name` | 예 | 비어 있지 않은 고유 업스트림 이름. 라우트, 모델 맵, `server.default_provider`, 메트릭, 관리자 화면에서 사용합니다. |
| `provider` | `kind`와 `base_url`을 직접 설정하지 않은 경우 | 내장 preset. `kind`, `base_url`, 기본 auth를 제공합니다. 명시한 필드가 preset 값을 덮어씁니다. |
| `kind` | preset이 없는 경우 | `anthropic`, `responses`, `cursor`, `openai_chat`, `gemini`, `antigravity`, `antigravity_cli` 중 하나. `openai_chat`은 텍스트 전용 Anthropic Messages → OpenAI Chat Completions 어댑터이며 `auth = "api_key"`와 `api_key_env`가 필수이고 다른 인증 모드는 받지 않습니다. 도구 변환은 아직 지원하지 않아 거부합니다. `openai_chat`, `gemini`, `antigravity`, `antigravity_cli` 네 가지는 아래 preset 표에 항목이 없습니다. 내장 `[providers.gemini]`, `[providers.antigravity]`, `[providers.antigravity-cli]` 테이블은 preset이 아니라 별도의 레거시 방식입니다. 순서가 있는 upstream에서는 이 네 가지에 `kind`를 명시해야 합니다. CLI 테이블 이름은 하이픈인 `antigravity-cli`이고, `kind` 값은 밑줄인 `antigravity_cli`입니다. |
| `base_url` | preset이 없는 경우 | 업스트림 base URL. `kind = "cursor"`에서는 로그인/토큰 갱신 엔드포인트에만 사용됩니다. 추론은 고정 에이전트 호스트인 `https://agentn.global.api5.cursor.sh`를 사용하며, `SHUNT_CURSOR_AGENT_BASE_URL`로만 재정의할 수 있습니다. |
| `auth` | 아니요 | auth mode 문자열 또는 mode별 맵. 기본값은 preset의 auth이며, preset도 없으면 `passthrough`입니다. |
| `effort`, `classifier_model`, `count_tokens`, `websocket`, `tool_search`, `request_compression`, `retry` | 아니요 | 레거시 provider에 설명된 것과 같은 업스트림별 설정. preset은 `count_tokens`를 덮어쓰지 않습니다. Cursor 업스트림에서도 `retry`는 정규화되지만 Cursor 스트리밍 턴에는 적용되지 않습니다. |

사용 가능한 preset은 다음과 같습니다.

| Preset | Kind | Base URL | 기본 auth |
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
| `opencode` | `anthropic` | `https://opencode.ai/zen` | `api_key`, env `OPENCODE_API_KEY`, 헤더 `x_api_key` |
| `cheaperinference` | `anthropic` | `https://api.cheaperinference.com` | `api_key`, env `CHEAPER_INFERENCE_API_KEY` |
| `chatgpt-plan` | `responses` | `https://api.openai.com/v1` | `chatgpt_plan_oauth` |

`auth = "claude_oauth"` 같은 문자열은 `auth = { mode = "claude_oauth" }`의 축약형입니다. `api_key` 맵은 `env`(preset이 제공하지 않으면 필수)와 `header`를 받습니다. `header`를 생략하면 기본값(`bearer`, 또는 `opencode` preset의 `x_api_key`)이 그대로 사용됩니다. `claude_oauth`, `chatgpt_oauth`, `kimi_oauth`, `xai_oauth`, `antigravity_oauth` 맵은 `account = "name"` 또는 `accounts = [...]`로 범위를 좁힐 수 있지만 둘을 함께 쓸 수는 없습니다. `accounts`에는 스토어 항목 이름 문자열과 전체 계정 테이블을 넣을 수 있습니다. 명시적인 `accounts = []`는 거부되며, 두 범위 필드를 모두 생략하면 전체 스토어를 스캔합니다. ChatGPT 스토어가 비어 있으면 `chatgpt_oauth`는 기존 `~/.codex/auth.json` fallback을 유지합니다. Antigravity 스토어가 비어 있고 아무것도 설정되지 않았다면 `antigravity_oauth`는 `~/.shunt/antigravity-auth.json`으로 fallback하고, xAI 스토어가 비어 있고 아무것도 설정되지 않았다면 `xai_oauth`는 `~/.shunt/xai-auth.json`으로 fallback합니다. `passthrough`, `cursor_oauth` 맵에는 `mode`만 사용할 수 있으며, mode별로 알 수 없는 키는 오류입니다.

구성 파일에서 `[[upstreams]]`와 `[providers.*]`를 함께 선언하지 마세요. 파일 계층에 두 선언 형식이 모두 있으면 시작에 실패합니다. 환경 변수는 어느 형식에서든 정규화된 업스트림/provider 이름을 기준으로 `SHUNT_PROVIDERS__<name>__<field>`를 사용해 개별 필드를 재정의할 수 있습니다. 순서가 있는 `[[upstreams]]` 배열 자체는 하나의 환경 변수로 합성하려 하지 말고 구성 파일에 선언하세요. 레거시 `[providers.<name>]`는 계속 지원되며 이름순의 암시적 업스트림으로 정규화됩니다. 이 형식은 페일오버 순서를 선언하지 않으므로 모델 맵은 항목이 없거나 하나만 있어야 합니다. 모델 맵에 여러 항목을 추가하기 전에 `[[upstreams]]`로 전환하세요.

### 페일오버 동작

여러 항목이 있는 모델 맵에서는 선언한 업스트림 순서에서 맵에 포함된 이름만 남겨 체인을 만듭니다. 업스트림 상태가 `429`, `401`, `403`, `404`, 임의의 `5xx`이거나 업스트림 응답 헤더를 받기 전에 실패하면 다음 항목으로 진행합니다. auth 설정 오류나 어댑터 자체의 검증·헤더 생성 오류처럼 업스트림 시도를 나타내지 않는 게이트웨이 로컬 오류는 즉시 반환하여 잘못된 설정이 페일오버에 가려지지 않게 합니다. `2xx` 헤더를 반환한 뒤에는 스트리밍 본문이 나중에 실패하더라도 페일오버하지 않습니다. Responses 어댑터의 스트리밍 경로는 업스트림 바이트를 받기 전에 응답을 커밋합니다. `Anthropic`/`Responses` 요소만 있고 WebSocket 트랜스포트가 없는 체인은 커밋된 스트림 안에서 페일오버를 수행하며(헤더 전 트랜스포트 실패와 전진 상태는 합성 시작이 나가기 전에 다음 업스트림을 시도), 전진할 수 없는 라우트(종단 비 2xx, Anthropic 종류 승자의 SSE가 아닌 성공 본문)는 실패를 하나의 터미널 SSE `error` 이벤트로 표시합니다. 승자의 터미널 프레임이 릴레이된 뒤의 스트리밍 본문 실패는 대신 스트림을 조용히 끝냅니다 — 턴이 이미 완료됐고, 덧붙는 error 이벤트가 완료된 응답을 손상시키기 때문입니다. TTFB 타임아웃은 절대 전진하지 않습니다. 설정된 타임아웃은 답이며 터미널 `504 timeout_error` 이벤트로 표시됩니다. 이 커밋된 경로의 응답에는 `content-type`과 `x-gateway-model`이 실리고, `[models.router]` 항목이 라우팅했거나 `[models.subagents]` 오버레이가 전환한 요청이라면 라우터 헤더 두 개(`x-gateway-routed-model`/`x-gateway-route-source`)도 함께 실립니다 — 첫 시도 전에 정해지는 값이라 어느 업스트림이 이기는지에 의존하지 않습니다. 승자에 따라 달라지는 `x-gateway-upstream`과 `x-gateway-upstream-model`은 생략됩니다 — 헤더가 커밋과 함께 나갈 때 승자를 아직 모르기 때문입니다 — 그리고 업스트림 응답 헤더(요청 id, `anthropic-ratelimit-*` 할당량 메타데이터 포함)는 Anthropic 종류 승자라도 클라이언트에 도달하지 않습니다. `x-gateway-model`은 유지되며(클라이언트가 요청한 id를 가리킴), 요청 메트릭은 시도마다 분류된 상태로 기록되고 스트림 귀속은 스트림이 승자를 알게 되는 시점부터 승자를 따릅니다.

체인을 모두 시도하면 `429` → `401`/`403` → `404` → 기타 `5xx` 우선순위로 가장 적합한 릴레이 실패를 반환합니다. 헤더 이전 실패는 최종 후보로 기억하지 않습니다. 기억한 릴레이 응답이 없으면 `all upstreams failed (N attempted)` 메시지의 `502 api_error`를 반환합니다.

Anthropic 프로토콜 업스트림은 요청이 아니라 계정을 거부할 때도 다음 항목으로 진행합니다(`kimi_oauth` 풀은 이러한 거부를 그대로 전달합니다). shunt는 `400` 또는 `402`의 본문을 읽어, `400`의 메시지가 `You have reached your specified API usage limits` 또는 `You have reached your specified workspace API usage limits`로 시작하는 경우, `400` 또는 `402`의 메시지가 `Your credit balance is too low to access the Anthropic API`로 시작하는 경우, 그리고 `error.type`이 `billing_error`인 모든 `402`에서 진행합니다. 그 외의 `400`과 `402`는 종단으로 남아 클라이언트에 그대로 전달됩니다. 거부한 `passthrough`가 아닌 업스트림은 `You will regain access on … UTC`에 적힌 시각까지, 메시지에 시각이 없으면 1시간 동안 새 요청에서 건너뜁니다. `passthrough` 업스트림은 건너뛰지 않습니다. 체인의 모든 업스트림이 건너뛰기 대상이면 설정한 순서대로 체인을 시도합니다. 건너뛰기 상태는 메모리에만 있으므로 재시작하면 지워집니다. Claude OAuth 풀에서는 거부가 해당 계정을 같은 기간 동안 쿨다운하고 요청은 다음 계정으로 넘어갑니다. 체인이 거부 응답으로 소진되면, 더 높은 우선순위의 실패가 기억되어 있지 않은 한 클라이언트는 그 업스트림의 상태와 본문을 그대로 받습니다. 다만 응답 헤더가 이미 `200`으로 나간 커밋된 스트리밍 체인에서는 대신 그 업스트림의 오류 엔벨로프를 종료 SSE `error` 이벤트로 받습니다.

`passthrough` 업스트림에서는 클라이언트 자신의 `authorization` / `x-api-key`가 페일오버 시도에서 전달되는 것은 **기본(primary)** 라우트 자체가 `passthrough`이고 해당 시도의 대상 origin이 그 기본 라우트와 일치하는 경우에 한합니다. 이때 자격 증명은 기본 라우트에 origin 전용인 클라이언트 자신의 업스트림 자격 증명이므로, **다른** origin으로의 `passthrough` 페일오버 시도는 이를 제거하고 페일클로즈(fail closed)하여 호스트 전용 토큰을 다른 출처로 재전송하지 않습니다. 동일 origin 폴백(예: 한 호스트의 passthrough 항목 2개)은 계속 자격 증명을 유지합니다. 기본 라우트가 대신 자체 자격 증명을 주입하는 경우, 클라이언트 헤더는 업스트림 자격 증명이 아니라 게이트웨이/클라이언트 시크릿이므로 모든 `passthrough` 폴백은 origin과 무관하게 이를 제거합니다. `api_key`/OAuth 업스트림은 위치와 무관하게 자체 서버 측 자격 증명을 주입합니다.

origin과 무관하게, 유지된 각 슬롯은 그 슬롯이 실제로 담고 있는 값으로도 검사됩니다. `authorization`과 `x-api-key`는 각각 그 슬롯 자신의 값이 shunt 자체가 발급한 JWT와 **모양이 같거나** — `aud` 클레임이 `"shunt"`이거나, `iss` 클레임이 이 게이트웨이의 아이덴티티이거나, `shunt_token_use` 클레임이 `"gateway-session"`(shunt만 발급하는 전용 마커)인 세 세그먼트 구조 — 설정된 `[server.auth]` 클라이언트 토큰과 일치할 때에만 제거됩니다. JWT 검사는 의도적으로 "지금 이 토큰이 인증되는가"가 아니라 "모양이 같은가"로 판단합니다: 만료된 토큰, 다른 `public_url`을 쓰는 형제 인스턴스가 발급한 토큰, `jwt_secret` 로테이션 이후 더 이상 검증되지 않는 토큰도 여전히 shunt 자신의 크리덴셜이므로 여전히 제거됩니다. 이 마커는 모양 검사에 추가된 분기일 뿐 필수 조건이 아닙니다: 마커가 존재하기 전에 발급된 토큰도 `aud`/`iss`로 여전히 일치하며, `verify` 자체도 마커를 요구하지 않으므로 이전 버전의 shunt가 발급한 토큰은 TTL 내에 있는 한 계속 인증됩니다. `apiKeyHelper`는 두 슬롯을 같은 값으로 채우므로 어느 크리덴셜이든 한쪽 또는 양쪽 슬롯에 들어올 수 있습니다. 다른 슬롯이 게이트웨이 JWT나 정적 클라이언트 토큰을 담고 있어도, 진짜 업스트림 크리덴셜을 담은 슬롯은 그대로 전달됩니다. 게이트 크리덴셜을 담은 슬롯만 제거됩니다. `[server.auth] header`에는 `authorization` 자신을 포함해 어떤 헤더 이름이든 지정할 수 있으며, 그렇게 설정하면 클라이언트는 접두사 없는 `Authorization: <token>` 형태로 인증합니다. 따라서 이 슬롯은 `Bearer` 페이로드뿐 아니라 값 전체로도 검사되며, 그런 토큰은 업스트림으로 전달되지 않습니다. 이 설정에는 한 가지 유의점이 있습니다: 추론 요청에서 shunt는 라우팅 전에 설정된 헤더를 조건 없이 제거하므로, 그 슬롯은 업스트림으로 아무것도 싣지 않습니다 — 게이트 토큰뿐 아니라 호출자 자신의 크리덴셜도 함께 사라집니다. `header`를 기본값인 전용 `x-shunt-token`으로 두면 이 충돌을 피할 수 있습니다.

프록시한 성공 응답과 최종 실패에는 모두 `x-gateway-upstream`(선택한 업스트림 이름), `x-gateway-model`(클라이언트가 요청한 id), `x-gateway-upstream-model`(매핑된 백엔드 id)이 포함됩니다 — 커밋된 스트리밍 체인 경로는 예외로, 응답에는 `content-type`과 `x-gateway-model`, 그리고 라우터가 라우팅했거나 오버레이가 전환한 요청이라면 아래의 라우터 헤더 두 개가 실리고 승자에 따라 달라지는 `x-gateway-upstream`과 `x-gateway-upstream-model`은 생략되며 업스트림 응답 헤더는 클라이언트에 도달하지 않습니다. [`[models.router]`](#modelsrouter-선택) 항목이 라우팅한 응답에는 `x-gateway-routed-model`(라우터가 고른 타깃)과 `x-gateway-route-source`(그것을 고른 이유)가 추가로 붙습니다. [스테이지 라우터](/ko/guides/stage-router/)뿐 아니라 모든 라우터 `type`에 붙습니다. [`[models.subagents]`](#modelssubagents-선택) 오버레이가 전환한 위임 턴에도 같은 헤더 두 개가 붙으며, 이때 `x-gateway-route-source`는 `subagent_type` 또는 `subagent`이고, `llm_classifier` 형태에서는 [classifier 자신의 소스](/ko/guides/llm-classifier/#클라이언트가-보는-것)입니다. 둘 다 붙지 않는 경우는 라우터도 오버레이도 그 턴을 결정하지 않았을 때뿐입니다. `count_tokens`는 체인의 첫 항목만 사용하고 페일오버하지 않으며, 이 헤더 두 개는 붙이지 않습니다. `[server.codex_endpoint]`는 `[[server.codex_endpoint.routes]]` 항목이 없는 모든 모델에 대해 설정된 업스트림 하나에 고정되며, 어느 쪽이든 이 체인에 참여하지 않습니다.

### 기존 설정 마이그레이션

기존 설정은 **변경할 필요가 없습니다**. 레거시 provider의 라우팅과 이름순 선택 동작은 유지됩니다. 업그레이드 시 다음 세 가지 추가 또는 의도된 동작 변경이 적용됩니다.

1. 같은 물리적 OAuth 계정으로 해석되는 레거시 provider는 이제 quota window, health, cooldown, refresh lock, in-flight admission 상태를 공유합니다. 풀 영속화 키 스키마의 버전이 올라가며, 버전 2 쿼터 캐시는 사용률과 status freshness를 분리한 버전 3으로 한 번 migration합니다.
2. 모든 프록시 응답에 위의 `x-gateway-*` metadata 헤더 세 개가 추가됩니다.
3. Anthropic Messages 경로(`/v1/messages`)에서 Claude 또는 Codex OAuth 풀의 크기와 관계없이 모든 시도가 응답 헤더 전에 실패하면, 이제 풀별 메시지인 `all Claude OAuth accounts failed before receiving an upstream response` 또는 `all Codex OAuth accounts failed before receiving an upstream response` 대신 `all upstreams failed (N attempted)`를 반환합니다. 별도의 `[server.codex_endpoint]` 인바운드 경로는 영향을 받지 않으며 Codex 전용 메시지를 유지합니다.

순서 있는 페일오버를 사용하려면 각 `[providers.<name>]` 테이블을 같은 이름의 `[[upstreams]]` 항목으로 바꾸고, `api_key_env`, `api_key_header`, OAuth `accounts`를 `auth` 맵 안으로 옮긴 뒤, 선호 순서대로 항목을 배치하고 모델의 `upstream_model` 맵에 참여할 이름을 각각 추가하세요.

`kimi` preset은 `MOONSHOT_API_KEY`를 읽습니다. `api_key_env = "KIMI_API_KEY"`를 명시한 이전 예제는 레거시 형식에서 계속 동작하며, 업스트림에서도 `auth = { mode = "api_key", env = "KIMI_API_KEY" }`로 기존 이름을 유지할 수 있습니다. preset 기본값에 의존하는 사용자만 `MOONSHOT_API_KEY`를 export해야 합니다.

## `[providers.<name>]` (레거시)

각 프로바이더는 원하는 이름의 테이블입니다. 내장(`anthropic`, `openai`, `codex`, `xai`, `grok`, `cursor`, `gemini`, `antigravity`, `antigravity-cli`)은 부분 오버라이드할 수 있습니다 — 구성 맵은 깊은 병합됩니다.

| 키 | 값 | 의미 |
| :-- | :-- | :-- |
| `kind` | `anthropic` \| `responses` \| `cursor` \| `openai_chat` \| `gemini` \| `antigravity` \| `antigravity_cli` | 업스트림 프로토콜 / 어댑터. `anthropic` = Messages API(패스스루, 선택적으로 키 재설정); `responses` = Anthropic Messages를 OpenAI Responses API로 변환(Responses API에는 `stop` 파라미터가 없으므로 `stop_sequences`는 조용히 버려지지 않고 변환 과정에서 게이트웨이 측으로 흉내 냅니다); `cursor` = 네이티브 Cursor ConnectRPC/protobuf AgentService 어댑터; `openai_chat` = 텍스트 전용 Anthropic Messages → OpenAI Chat Completions 변환. `auth = "api_key"`와 `api_key_env`가 필수이며 다른 인증 모드는 받지 않습니다. 도구 변환은 아직 지원하지 않아 거부합니다. `gemini` = Anthropic Messages를 Google Code Assist 백엔드의 Gemini `generateContent`/`streamGenerateContent`로 변환; `antigravity` = Google Antigravity 백엔드에 HTTP로 접속하며, `gemini`와 동일한 Code Assist 프로토콜을 사용하되 Antigravity 구독 토큰으로 인증하고 프로젝트 디스커버리에서 `ideType: ANTIGRAVITY`로 자신을 식별; `antigravity_cli` = **더 이상 사용되지 않음** — 업스트림 없이 로컬 Antigravity CLI 바이너리(`agy`)를 서브프로세스로 실행. `agy`가 자체 도구 호출을 처리하며 `tool_use` 블록을 반환할 수 없기 때문에, 실제로 도구 호출을 요구하는 요청 — 비어 있지 않은 `tools` 배열 또는 `any`나 `tool` 값의 `tool_choice` — 은 텍스트로 조용히 응답하지 않고 `400 invalid_request_error`로 거부됩니다. `tool_choice: none`(`tools`와 함께 있어도), 도구가 없는 `tool_choice: auto`, 빈 `tools: []`는 도구 호출을 요구하지 않으므로 모두 허용됩니다. |
| `base_url` | URL | 업스트림 base; shunt가 엔드포인트 경로를 붙입니다. `kind = "cursor"`에서는 로그인/토큰 갱신 엔드포인트에만 사용되며 에이전트/추론 호스트를 선택하지 않습니다. |
| `auth` | `passthrough` \| `api_key` \| `chatgpt_oauth` \| `claude_oauth` \| `kimi_oauth` \| `xai_oauth` \| `chatgpt_plan_oauth` \| `cursor_oauth` \| `google_oauth` \| `antigravity_oauth` \| `none` | `passthrough`는 클라이언트 본인의 credential을 전달; `api_key`는 `api_key_env`의 키를 주입; `chatgpt_oauth`는 `~/.codex/auth.json`을 재사용; `claude_oauth`는 명시적 Anthropic 계정에서 선택; `kimi_oauth`는 명시적 Kimi Code 계정(`shunt login kimi`)에서 선택하며 `kind = "anthropic"`과 `kimi.com` `base_url`에서만 유효; `xai_oauth`는 `~/.shunt/accounts/xai/`의 이름 있는 로그인을 풀로 묶고(`shunt login xai --name`), 그 밖에는 `shunt login xai`의 `~/.shunt/xai-auth.json`을 재사용(HTTPS를 통한 x.ai/grok.com 호스트에만 전송); `chatgpt_plan_oauth`는 `~/.shunt/accounts/chatgpt-plan/`의 이름 있는 ChatGPT 플랜 계정(`shunt login chatgpt-plan --name`)을 풀로 묶으며 `kind = "responses"`와 `api.openai.com` `base_url`에서만 유효([ChatGPT 플랜 가이드](/ko/guides/chatgpt-plan/) 참고); `cursor_oauth`는 `~/.shunt/cursor-auth.json`을 재사용(`shunt login cursor`); `google_oauth`는 gemini CLI 로그인의 `~/.gemini/oauth_creds.json`을 재사용하며 `kind = "gemini"`에서만 유효; `antigravity_oauth`는 `shunt login antigravity`의 `~/.shunt/antigravity-auth.json`을 재사용하며 `kind = "antigravity"`에서만 유효하고, `google_oauth`와 **호환되지 않습니다** — Antigravity는 Gemini CLI 토큰에 없는 두 스코프(`cclog`, `experimentsandconfigs`)를 요청합니다; `none`은 인증할 업스트림이 없는 어댑터(`kind = "antigravity_cli"`)를 위해 크리덴셜을 전혀 보내지 않습니다. |
| `api_key_env` | env 변수 이름 | `auth = "api_key"`일 때 키를 읽어오는 곳. 이 값 자신도 `${VAR}` / `${file:...}`로 쓸 수 있음([Secret 참조](#secret-참조) 참고). |
| `api_key_header` | `bearer`(기본) \| `x_api_key` | 주입된 키가 전송되는 헤더. |
| `accounts` | 계정 테이블 배열 | OAuth 계정 풀. `auth = "claude_oauth"`, `"chatgpt_oauth"`, `"kimi_oauth"`, `"xai_oauth"`, `"chatgpt_plan_oauth"`, 또는 `"antigravity_oauth"`일 때만 유효; 아래 참고. |
| `effort` | `low` … `max` | 선택적 기본 추론 노력(`responses` 프로바이더). `kind = "antigravity"`에도 적용되며, 접미사가 없는 `gemini-*` `upstream_model`에 카탈로그의 effort 접미사로 붙습니다. |
| `count_tokens` | `tiktoken`(기본) \| `estimate` | `responses` 및 `cursor` provider: 로컬 tiktoken 카운트 대 `501 not_supported` fallback([상세](/ko/guides/effort-and-context/#토큰-카운팅-count_tokens)). |
| `classifier_model` | 모델 id | `anthropic` provider 전용. Claude Code 자동 모드 권한 분류기 요청이 사용할 업스트림 모델이며, 대상은 요청 모양만으로 식별합니다 — 나머지 요청은 모두 클라이언트가 요청한 모델을 그대로 씁니다. **이 provider 안에서의** 리맵이지 다른 provider로 가는 라우트가 아닙니다 — 이 키는 `anthropic` 업스트림에서만 받습니다. 기본값은 설정 안 함. [Anthropic → 자동 모드 분류기](/ko/providers/anthropic/#자동-모드-분류기) 참고. |
| `tool_search` | 미설정("auto", 기본) \| `true` \| `false` | gpt-5.4+ 모델이면서 계열이 xAI/Grok이 아닐 때 Claude Code의 도구 검색에 네이티브 클라이언트 실행 `tool_search` 프로토콜을 사용합니다. 미설정 시에는 이미 검증된 호스트 — ChatGPT/Codex 백엔드와 `api.openai.com` — 에서만 기본으로 네이티브를 사용하고, LiteLLM·vLLM·OpenRouter·자체 호스팅 프록시 등 그 외 모든 OpenAI 호환 엔드포인트는 텍스트 shim을 유지합니다. 검증된 커스텀 엔드포인트를 네이티브에 옵트인하려면 `true`로, shim을 항상 강제하려면 `false`로 설정하세요. [Codex → 도구 검색](/ko/guides/codex/#네이티브-프로토콜)을 참고하세요. |

이름만 있는 항목은 `shunt login claude --name <name> --mode <mode>`(`<mode>`는 `oauth`, `import`, `setup-token` 중 하나)로 만든 `~/.shunt/accounts/claude/<name>.json`을 읽습니다. 대화형 CLI는 이 세 mode를 묻고 갱신 가능한 OAuth를 권장합니다. `--long-lived`는 `--mode setup-token`의 deprecated alias입니다. `SHUNT_CLAUDE_ACCOUNTS_DIR`로 스토어 디렉터리를 재정의할 수 있습니다. `[[providers.<name>.accounts]]`에 명시적으로 나열된 계정 목록이 비어 있으면 스토어 디렉터리의 유효한 계정 파일을 모두 스캔합니다. 갱신 가능한 OAuth/import 파일은 provider가 refresh token을 회전할 때 제자리에서 갱신되므로 파일마다 활성 owner가 하나만 있어야 합니다. 실행 중인 여러 shunt 프로세스에서 파일을 공유하거나 독립적으로 복사하지 마세요. 프로세스마다 별도로 프로비저닝하거나, 적절한 경우 정적 setup token을 사용하세요.

### `[providers.<name>.retry]`

지원되는 단일 크리덴셜 호출에서 **일시적인** 업스트림 실패에 대한 유한 재시도입니다. 대상은 `passthrough`/`api_key` Anthropic 경로와 단일 크리덴셜 Responses 경로(`api_key`, 풀 계정이 없는 `chatgpt_oauth` provider, 그리고 xAI 풀이 비어 있을 때만 해당하는 `xai_oauth` provider — 이때는 레거시 `~/.shunt/xai-auth.json`을 읽으며, xAI 풀이 비어 있지 않으면 풀 규칙에 따라 로테이션합니다)입니다. 연결 수준의 트랜스포트 오류(연결 reset/refused, 타임아웃)가 발생하면 요청을 다시 보냅니다(클라이언트에 응답 바이트가 하나라도 전달되기 전에, 전체 요청 본문으로). 이 요청들은 멱등하지 않은 생성 POST이고 업스트림이 이미 과금되는 생성을 수락했을 수 있으므로, 일시적인 응답 상태는 재시도하지 않습니다. 현재 Cursor 어댑터의 스트리밍 턴은 이 재시도 계층에 감싸여 있지 않으므로, 정규화된 `retry` 테이블은 효과가 없고 응답 전 연결 실패는 그대로 표면화됩니다. 지원되는 어떤 경로도 `4xx` 응답을 재시도하지 않으며, 응답 본문 스트리밍이 시작된 뒤에는 재시도를 시작하지 않습니다.

백오프는 무작위(full) 지터를 적용한 지수 방식이며 `max_backoff_ms`가 상한입니다. 서버가 보낸 `Retry-After`가 우선합니다(delta-seconds 형식과 HTTP-date 형식을 모두 따릅니다). 소수 delta-seconds도 받아들여 다음 정수 초로 올림하며, 형식이 잘못되었거나 지나치게 긴 값은 무시합니다. 요청한 대기 시간이 `max_backoff_ms`보다 길면 예산을 넘겨 대기하지 않고 응답을 즉시 표면화합니다. 이 설정과 관계없이 **`count_tokens`에는 재시도를 적용하지 않습니다**. `claude_oauth` / `chatgpt_oauth` / `kimi_oauth` / `xai_oauth` 계정 풀은 자체 계정 로테이션 페일오버를 수행하며 이 테이블의 영향을 받지 않습니다.

```toml
[providers.openai.retry]
max_retries = 2          # 기본값; 0이면 재시도를 완전히 비활성화
initial_backoff_ms = 500 # 기본값
max_backoff_ms = 8000    # 기본값; 따르는 Retry-After의 상한이기도 함
multiplier = 2.0         # 기본값; 지수 증가 계수(>= 1.0)
```

| 키 | 값 | 의미 |
| :-- | :-- | :-- |
| `max_retries` | 정수(기본 `2`, 최대 `10`) | 첫 시도 이후의 추가 시도 횟수. `0`은 재시도를 비활성화합니다. |
| `initial_backoff_ms` | 밀리초(기본 `500`, `max_retries > 0`이면 `> 0`이어야 함) | 첫 재시도 전의 백오프 상한(지터가 `[0, 이 값]` 범위 내에서 적용됨)이며, 시도마다 `multiplier`배로 커집니다. |
| `max_backoff_ms` | 밀리초(기본 `8000`, `max_retries > 0`이면 `> 0`이어야 함) | 개별 백오프와 따르는 `Retry-After`의 상한. |
| `multiplier` | 1.0 이상의 유한한 수(기본 `2.0`) | 시도마다 백오프에 적용하는 지수 증가 계수. |

## `[[routes]]`

레거시 exact-match 라우팅 항목 — 일치하는 `[models.upstream_model]` 항목 다음에 확인됩니다:

> **레거시:** 정확한 모델 id에는 `[[models]]` 항목과 `[models.upstream_model]`을 사용하는 편을 권장합니다. 하나의 원본에서 id를 라우팅하는 동시에 노출할 수 있습니다. `[[routes]]`는 계속 지원되지만 더 이상 권장되는 exact routing 형식은 아닙니다.

| 키 | 필수 | 의미 |
| :-- | :-- | :-- |
| `model` | ✅ | Claude Code가 보내는 정확한 `model` id |
| `provider` | ✅ | 설정된 업스트림 이름 |
| `upstream_model` | — | 업스트림으로 전달되는 모델 id를 다시 씀 |
| `effort` | — | 라우트별 추론 노력 오버라이드. `antigravity` 라우트에서는 접미사가 없는 `gemini-*` `upstream_model`에 붙일 effort 접미사를 고정합니다. |

## `[[route_prefixes]]`

프리픽스로 일치하는 라우팅 항목 — 정확한 라우트 이후에 확인됩니다:

| 키 | 필수 | 의미 |
| :-- | :-- | :-- |
| `prefix` | ✅ | 모델 id 프리픽스, 예: `gpt-` |
| `provider` | ✅ | 설정된 업스트림 이름 |

## `[[models]]`

[모델 디스커버리](/ko/guides/model-discovery/)를 위해 `GET /v1/models`가 반환하는 항목. id는 반드시 `claude` 또는 `anthropic`으로 시작해야 하며, 그렇지 않으면 Claude Code가 무시합니다.

최상위 `auto_include_builtin_models` 키의 기본값은 `true`입니다. 활성화하면 shunt는 관리자가 선별한 `[[models]]` 항목을 먼저 반환한 뒤, 스스로 발견한 모델을 추가합니다. id가 정확히 같은 항목은 선별된 항목을 우선하여 중복을 제거합니다. `[[models]]` 목록만 노출하려면 `false`로 설정하세요 — 아래의 업스트림 호출도 함께 비활성화됩니다.

발견된 모델은 shunt가 실제 업스트림 목록을 가져올 수 있으면 거기서 옵니다. `server.default_provider`가 Anthropic 종류일 때 해당 업스트림에 `GET /v1/models`를 호출하며, 그 인증 방식에 맞는 크리덴셜을 사용합니다. `auth = "passthrough"`에서는 호출자가 전달한 크리덴셜을 사용하므로 호출자마다 해당 크리덴셜로 사용할 수 있는 목록을 보게 됩니다. 단, 어떤 슬롯에 실제 업스트림 크리덴셜이 아니라 shunt 자체의 `[server.gateway]` JWT나 설정된 `[server.auth]` 클라이언트 토큰이 담겨 있다면 그 슬롯은 전달되지 않습니다. `authorization`과 `x-api-key`는 각각 독립적으로 필터링되므로 다른 슬롯에 담긴 진짜 크리덴셜은 그대로 전달되며, 두 슬롯 모두 전달할 크리덴셜이 남지 않았을 때만 디스커버리가 내장 스냅샷으로 폴백합니다. `api_key`에서는 설정된 키를 사용합니다. `claude_oauth`에서는 추론 경로와 동일한 유효 계정 집합에서 가장 먼저 해석되는 비활성화되지 않은 계정을 사용합니다. 이 집합에는 계정 저장소에서 검색된 계정이 포함되며 `account_scope` 순서를 따릅니다. 디스커버리는 풀 선택, 쿨다운, 할당량 기록을 수행하지 않습니다. 따라서 게이트웨이 소유 크리덴셜을 사용하는 이 두 방식에서는 모든 호출자가 해당 크리덴셜 범위의 카탈로그를 공유합니다. shunt는 캐시하지 않습니다. `server.default_provider`가 Anthropic 종류가 아니거나, 크리덴셜이 없거나, 호출이 실패·타임아웃(2초 상한)하면 내장 Claude 카탈로그 스냅샷으로 폴백합니다. 어느 쪽이든 이 id들은 전용 `[[routes]]` 항목이 필요하지 않습니다. 일반 라우팅 규칙으로 해석되며, `[[routes]]`나 `[[route_prefixes]]` 어느 것에도 매칭되지 않을 때 `server.default_provider`로 폴백합니다.

선별한 항목에 `[models.upstream_model]`을 추가하면 하나의 선언으로 id를 노출하고, 라우팅하고, 업스트림 id로 변환할 수 있습니다. 정확한 id를 라우팅할 때는 `[[routes]]` 대신 이 형식을 권장합니다. 순서가 있는 `[[upstreams]]`를 사용하면 맵에 하나 이상의 `upstream = "backend-id"` 쌍을 넣을 수 있으며, `[[upstreams]]` 선언 순서에 따라 페일오버 체인이 됩니다. 레거시 `[providers.*]`에는 선언된 순서가 없으므로 정확히 한 쌍만 허용됩니다. 해당 id에 대해서는 맵이 `[[routes]]`, `[[route_prefixes]]`, `server.default_provider`보다 우선하며 각 업스트림의 기본 `effort`가 해당 체인 항목에 적용됩니다. 빈 맵, 비어 있거나 공백으로만 이루어진 업스트림 이름 또는 백엔드 id, 알 수 없는 업스트림, 같은 id의 `[[routes]]` 항목, `[1m]` 또는 `[1M]`으로 끝나는 맵 보유 id, 한쪽이라도 맵을 보유한 중복 `[[models]]` id는 시작 오류입니다. 클라이언트가 매칭 전에 context-window hint를 제거하므로 맵 보유 id에 이 suffix를 포함하면 해당 항목에 도달할 수 없습니다. 맵이 없는 항목끼리의 중복은 기존 동작을 유지하지만, 그중 하나가 `[models.router]` 테이블을 가진 경우는 예외입니다 — 아래를 참고하세요.

```toml
[[models]]
id = "claude-opus-4-8"
display_name = "Claude Opus 4.8"

[models.upstream_model]
codex = "gpt-5.2"
```

| 키 | 필수 | 의미 |
| :-- | :-- | :-- |
| `id` | ✅ | Claude Code에 노출되는 모델 id |
| `display_name` | — | `/model` 선택기에 표시되는 레이블 |
| `upstream_model` | — | 설정된 업스트림 이름에서 백엔드 모델 id로 이어지는 맵. 순서 있는 `[[upstreams]]`는 여러 항목의 페일오버 체인을 허용하고, 레거시 provider는 한 항목만 허용 |

### `[models.router]` (선택)

광고하는 id 하나에 대한 요청 단위 라우팅입니다. 목적지를 하나만 지정하는 대신
`[models.router]` 테이블을 두고, 그 `type` 키가 라우팅 알고리즘을 고르면 알고리즘이
목적지를 고릅니다. 이 테이블과 [`[models.subagents]`](#modelssubagents-선택) 오버레이가 모두 없으면
`[[models]]` 항목은 이전과 똑같이 동작합니다. 어떤 타입을 고를지는
[라우팅 개요](/ko/guides/routing/)를 보세요.

shunt가 보통 쓰는 `kind`나 `mode`가 아니라 `type`을 쓰는 것은 **shunt 자체 명명 규칙에
대한 의도적인 예외**이며, 레퍼런스에서 이 점을 밝히는 곳은 여기 한 곳뿐입니다. 라우팅
알고리즘은 [NVIDIA-NeMo/Switchyard](https://github.com/NVIDIA-NeMo/Switchyard)에서
가져왔고, 키 이름을 그대로 두면 업스트림 스키마 문서와 `type` 값을 다시 옮겨 적지 않고
그대로 쓸 수 있습니다.

어떤 라우터가 지정하는 타깃이든 모두 평범한 공개 model id이며, 일반 사다리를 따라 한 홉으로
해석됩니다. 클라이언트에 보고되는 id는 여전히 요청한 id입니다.

| `type` | 선택 기준 | 요청 본문 읽기 |
| :-- | :-- | :-- |
| `stage_router` | 최근 tool-result 메타데이터로 턴마다 | 읽음 — `tool_use.name`과 `tool_result.is_error`만 |
| `auto` | 같은 라우터를 업스트림 프리셋으로 | 위와 같음 |
| `random` | 가중치 추첨, 기본은 세션 고정 | 읽지 않음 |
| `noop` | 고르지 않음 — 빈 메시지로 응답 | 읽지 않음 |
| `prefill_router` | 가장 최근 사용자 턴을 읽는 학습형 분류기(`prefill-router` 빌드 필요) | 읽음 — 사용자 턴의 텍스트 |
| `llm_classifier` | LLM 판정 모델의 판정. 언제 물을지는 `classify_trigger`가 정합니다. `mode = "escalation"`에서는 완성된 약한 턴에 대한 판정 모델의 판단 | 읽음 — 패키지 프롬프트나 직접 쓴 프롬프트로 트랜스크립트를 읽습니다 |
| `composite` | LLM 판정 모델이 스테이지 라우터의 fall-open 티어를 정합니다 | 읽음 — 판정 모델은 트랜스크립트를, 신호는 tool-result 메타데이터를 |
| `advisor` | 실행 모델 하나가 모든 턴을 제공하고, 더 강한 리뷰어가 그 마무리 턴을 승인하거나 돌려보냅니다 | 읽음 — 리뷰어를 위해 트랜스크립트를 |

`llm_classifier`의 [`mode = "escalation"`](#mode--escalation)과
[`type = "advisor"`](#type--advisor)는 판정이 나올 때까지 턴을 붙잡아 두므로, 클라이언트가
스트리밍을 요청한 응답을 shunt가 버퍼링하는 유일한 라우트입니다 —
[보류된 턴](#보류된-턴-escalation과-advisor)을 보세요. `prefill_router`는 기본으로 꺼져 있는
`prefill-router` 카고 피처를 켜고 빌드한 바이너리에서만 쓸 수 있습니다 —
[아래](#type--prefill_router)를 보세요.

한 항목에 `[models.router]`와 `[models.upstream_model]`을 함께 선언할 수 없습니다.

#### `type = "stage_router"`

콘텐츠 인지 티어 선택입니다. 항목이 **둘**(강한 티어와 효율 티어)을 지정하고, 요청의 최근
tool-result 이력이 턴마다 둘 중 하나를 고르게 합니다. 신호와 히스테리시스가 어떻게
동작하는지는 [스테이지 라우터 가이드](/ko/guides/stage-router/)를 참고하세요.

```toml
[[models]]
id = "claude-auto"
display_name = "Auto (stage router)"

[models.router]
type = "stage_router"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `stage_router` |
| `capable_target` | ✅ 필수 | 어려운 추론·조사·오류 복구를 맡는 모델 id |
| `efficient_target` | ✅ 필수 | 계획이 정해진 뒤 정형 작업을 맡는 모델 id |
| `picker` | `efficient_first` | 신호가 불확실할 때 사용할 티어. `efficient_first` 또는 `capable_first` |
| `confidence_threshold` | `0.5` | 신호에 따라 결정하기 위한 최소 스코어러 확신도, `(0.0, 1.0]` 범위 |
| `recent_turn_window` | `3` | 스코어러에 전달하는 어시스턴트 툴 결과 턴 수. 최소 `1` |
| `min_dwell_turns` | `3` | 하향 전환이 가능해지기까지 티어를 유지하는 턴 수. 티어를 고른 턴부터 세므로 `0`과 `1`은 모두 하한 없음을 뜻합니다 |
| `deescalate_threshold` | `0.75` | 티어를 *내릴* 때 필요한 확신도. 기본값이 `confidence_threshold` 기본값보다 높아 내려가는 쪽이 더 어렵지만, 두 값은 각각 독립적으로 범위 검사되므로 `confidence_threshold`보다 낮은 값도 허용되며, 로드 시점에 경고가 남습니다 |
| `session_ttl_seconds` | `3600` | 조용한 세션의 고정 티어가 유지되는 시간 |
| `capable_hold_turns` | `0` | 신호로 상향 전환한 뒤 강한 티어를 유지하는 턴 수. 그 턴들은 라우트 소스 `capable_hold`로 보고되며, 유지는 증거가 아니어서 고정된 티어를 어느 방향으로도 옮기지 못합니다. 기본값 `0`은 고정 동작을 기존 그대로 두며, 업스트림 기본값은 `2`입니다 |
| `cache_aware` | `false` | 프롬프트 캐시를 잃는 비용이 너무 큰 이동이면 세션을 현재 티어에 둡니다. 그런 턴은 라우트 소스 `cache_stay`로 보고됩니다. [이동의 캐시 비용 확인](/ko/guides/stage-router/#이동의-캐시-비용-확인) 참고 |
| `max_cache_penalty` | `2.5` | 그 확인의 한도. 이동이 머무르는 것보다 비싸고, 캐시를 잃지 않았을 때 옮겨 갈 모델이 청구할 금액의 이 배수보다도 비싸면 막습니다. `1` 이상의 유한한 수여야 하며, `cache_aware = true` 없이 설정하면 시작 오류입니다 |

`cache_aware`와 `max_cache_penalty`는 `type = "stage_router"`에서만 받습니다. `composite`나
`auto` 항목에 둘 중 하나라도 쓰면 시작 오류입니다.

#### `[models.router.tool_semantics]` (선택)

라우터 하나에 대해 shunt 내장 Claude Code 툴 어휘를 넓히는 네 개의 목록입니다. 내장
테이블을 대체하는 것이 아니라 그 **뒤에** 적용되므로, 내장 테이블이 분류하지 않고 남겨 둔
이름 — `Bash`, `Skill`, `mcp__*` 서버 툴 — 에만 닿습니다. 내장 테이블이 이미 observe,
mutate, plan으로 분류한 이름(`Read`, `Edit`, `TodoWrite` 등)을 지정하면 **시작 오류**입니다.
공백이 섞인 이름(`" Read "`, `"some tool"`)도 마찬가지입니다. 이름은 정확히 일치해야 하므로
앞뒤에 공백이 붙은 이름은 런타임에 아무것도 매칭하지 못합니다.

```toml
[models.router.tool_semantics]
observe = ["mcp__jbcontext__code_search"]
mutate = []
plan = []
new = []
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `observe` | `[]` | 아무것도 바꾸지 않고 읽기만 하는 툴 이름 |
| `mutate` | `[]` | 상태를 바꾸는 툴 이름. 파일 전체 쓰기로 채점됩니다 |
| `plan` | `[]` | 계획하거나 위임하는 툴 이름 |
| `new` | `[]` | 스코어러가 새로 도입된 툴로 세는 이름 |

넷 중 하나라도 고치면 다음 로드에서 그 라우터의 기존 세션 고정이 사라집니다. 문턱값을
고칠 때와 같습니다.

#### `[models.router.handoff_notes]` (선택)

신호가 티어를 옮긴 턴에 한해, **업스트림으로 보내는** 요청에 시스템 블록 하나를 덧붙여
새로 들어온 모델에게 왜 넘겨받았는지 알려 줍니다.

```toml
[models.router.handoff_notes]
escalation_note = "the previous model was stalling; pick up the diagnosis"
deescalation_note = "routine work resumes"
only_on_wrong_signal_escalation = true
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `escalation_note` | — | 신호가 턴을 강한 티어로 올릴 때 덧붙입니다 |
| `deescalation_note` | — | 스코어러가 작업을 효율 티어로 되돌릴 때 덧붙입니다 |
| `only_on_wrong_signal_escalation` | `true` | `escalation_note`를 신호가 주도한 상향 전환(라우트 소스 `override`, `dimensions`)으로 한정합니다. `false`로 두면 스코어러가 내린 모든 상향 전환에 덧붙입니다 |

노트는 `system` 배열의 **맨 뒤**에 새 블록으로 들어갑니다. Claude Code의 attribution
블록은 건드리지 않습니다. 빈 노트는 시작 오류입니다. 어떤 턴에 노트가 붙는지, 그리고
전환할 때마다 왜 프롬프트 캐시 미스를 치르는지는
[스테이지 라우터 가이드](/ko/guides/stage-router/#들어오는-모델에게-이유-알려주기)에 있습니다.

#### `[models.router.classifier]` (선택)

신호만으로 판정할 수 없는 턴을 위한 LLM **판정 모델**입니다. 이 테이블을 두면 해당 항목은
판정 호출을 하는 레인으로 옮겨 갑니다. 스코어러가 결론을 내지 못한 턴 — 원래라면 라우트
소스 `fall_open`으로 보고될 턴 — 가운데 고정(pin)이 잡고 있지 않은 세션의 턴에서 shunt는
판정 모델에게 묻고 그 판정으로 라우팅합니다. `type = "stage_router"`에서만 받습니다.

```toml
[models.router.classifier]
target = "claude-haiku-4-5"
base_threshold = 0.5
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `target` | ✅ 필수 | 판정 모델의 공개 model id. 물어보기만 하고 클라이언트에게는 제공하지 않습니다 |
| `base_threshold` | `0.5` | 지원되는 작업을 효율 티어에 두는 `p_solve` 하한. `(0.0, 1.0]` 범위 |
| `classify_trigger` | `every_request` | 언제 판정 모델을 부를 수 있는지. `every_request`는 결론이 나지 않은 어떤 턴에서도 부를 수 있고 도구 연속 턴도 포함합니다. `user_turn`은 가장 최근 메시지가 사람의 사용자 턴일 때만 — `role: user`이면서 `tool_result`가 아닌 블록을 하나 이상 실은 경우 — 부릅니다. 그래서 도구 연속 턴은 판정 호출을 새로 치르는 대신 세션 핀을 타고 갑니다. `new_session`은 여기서 `every_request`와 똑같이 동작합니다. 업스트림도 그렇게 말합니다 — 이 라우터는 이미 shunt 자신의 세션 핀에 결정을 들고 있기 때문입니다 |

판정 타깃은 티어 타깃과 똑같이 한 홉 규칙을 지키며, **passthrough** 라우트로 해석되면
안 됩니다 — 판정 호출에서는 호출자의 자격 증명이 제거되므로 그런 타깃은 시작 오류입니다.
`auth = "none"`은 허용됩니다. 판정이 내려진 턴은 라우트 소스 `llm-classifier`로
(`cache_aware`가 그 이동을 막았다면 `cache_stay`로) 보고되고,
판정 실패는 종류를 가리지 않고 `fall_open`으로 해결됩니다. 판정 모델의 자격 증명, 입장
심사, 실패가 어떻게 동작하는지는
[스테이지 라우터 가이드](/ko/guides/stage-router/#판정-모델-폴백)에 있습니다.

#### 호출당 한도

여섯 개 키가 한 항목이 만드는 모든 내부 호출에 한도를 겁니다. 이 키들은 그 호출을 만드는
테이블에 놓입니다 — `classifier`를 단 `stage_router`, `llm_classifier`, `composite`,
`advisor` 등 driven 타입의 `[models.router]`, 그리고 classifier 형태의
[`[models.subagents]`](#modelssubagents-선택) 오버레이(자기 몫을 따로 가집니다)입니다.
한도를 넘기면 업스트림 호출을 취소합니다. 각 값은 최소 `1`이어야 하며, `0`은 해당 키를
알려 주는 시작 오류입니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `judge_timeout_ms` | `30000` | 스트리밍하지 않는 판정 호출의 종단 간 기한. 헤더*와* 본문을 모두 덮으므로 `200`을 보낸 뒤 멈춰 버린 응답도 여기서 끊깁니다 |
| `judge_max_response_bytes` | `65536` | 수집하는 판정 응답의 최대 크기. 이를 넘기면 `fall_open`으로 해결됩니다 |
| `gated_max_bytes` | `8388608` | 보관하는 턴의 최대 크기. SSE 프레임 바이트 또는 JSON 본문 |
| `gated_idle_ms` | `60000` | 보관하는 턴에서 완성된 콘텐츠 프레임 사이의 최대 간격. SSE 킵얼라이브(`event: ping` 프레임과 `:` 주석 프레임)는 이 타이머를 되돌리지 않으며, 청크 경계에서 나뉜 프레임은 분류 전에 다시 합쳐집니다 |
| `gated_max_duration_ms` | `600000` | 보관하는 턴의 벽시계 상한. 헤더와 본문을 모두 덮습니다 |
| `max_judge_calls` | `8` | 한 세션이 만들 수 있는 판정 호출 수. 호출을 보내는 시점에 세며 되돌려 주지 않습니다. 위임된 에이전트 id마다 자기 예산이 있고, 에이전트 id가 없는 위임 턴들은 세션마다 별도의 예산 하나를 함께 씁니다. 판정 호출을 하지 않는 턴은 거부되지 않습니다. 보류된 턴 자체는 판정 호출이 아니므로 세지 않습니다 |

`gated_*` 세 키는 [`escalation`](#mode--escalation)이나 [`advisor`](#type--advisor)
항목의 **보류된** 턴, 즉 판정이 나올 때까지 shunt가 붙잡아 두는 턴에 한도를 겁니다. 다른
항목에는 보류된 턴이 없으므로 이 키들이 거는 한도도 없습니다.

바이트 한도와 유휴 한도는 어댑터가 비스트리밍 응답을 직접 조립하는 자리, 즉 shunt가
응답을 수집하기 전에도 적용됩니다. 바이트 한도가 세는 대상은 그 어댑터가 받는 것을
따릅니다. Anthropic, Gemini, HTTP로 받는 Responses는 도착한 본문 그대로, Codex
WebSocket은 이벤트마다 타입과 페이로드의 compact JSON, Antigravity는 줄 종결자를 포함한
CLI의 stdout, Cursor는 보관하는 텍스트와 도구 호출 필드를 셉니다. 유휴 간격은 WebSocket
이벤트 사이(첫 이벤트 전 대기 포함)와, 내용을 담은 Antigravity 출력 줄 사이에서 잽니다.
도구 단계만으로는 타이머가 되돌려지지 않습니다. OpenAI Responses 대상에서는 요청을 보낸
순간부터 간격을 재므로, 응답 헤더나 WebSocket 핸드셰이크(풀링된 연결이면 생존 확인)와 첫 이벤트를
기다리는 시간도 간격에 들어갑니다. shunt가 로컬에서 토큰을 세는 시간(최대 1초)은 응답을 읽는
동안 함께 흐르므로, 간격이 지난 뒤 도착한 응답은 그대로 잘립니다. 오류 응답의 본문도 같은 간격
안에서 읽습니다. `chatgpt_oauth` 계정 풀의 계정이 모두 실패한 뒤 전달하는 오류 본문은
마지막 계정이 실패한 시점부터 새로 잰 간격 안에서 읽습니다. OpenAI Responses 대상에서는 오류
본문 읽기가 5초가 지나면 멈춥니다. 그때까지 한 바이트도 오지 않은 본문은 간격이 더 길어도 멈춘 응답으로 보고 잘라 내고,
도착하기 시작했지만 끝나지 않은 본문은 그 상태 코드를 알리는 메시지로 바꿔 상태 코드와 함께
전달합니다. 요청을 다시 보내면 간격도 다시 잽니다. 이런 호출 도중 Antigravity 모델 카탈로그
캐시가 비어 있어 가져오는 요청도 같은 한도로 읽습니다. 한도에 걸린 카탈로그는 카탈로그
없이 shunt가 추정했을 모델 id로 대체되고, 다음 클라이언트 턴이 카탈로그를 다시 가져옵니다.

#### `type = "llm_classifier"`

LLM **판정 모델**이 턴 전체를 결정합니다. 항목에는 판정 모델과 그것이 고를 수 있는 목적지,
그리고 세 가지 판정 형태 중 하나를 정하는 `mode`를 적습니다. 여기서는 `capability`와
`custom`을 설명하며, `escalation`은 [별도 절](#mode--escalation)에서 다룹니다. `mode`는
**필수**입니다. 업스트림 스키마는 `capability`를 기본값으로 두지만 여기서는 그렇지 않습니다.
[LLM 분류기 가이드](/ko/guides/llm-classifier/)를 보세요.

**`mode = "capability"`** — 패키지 판정 모델이 작업의 해결 확률을 돌려줍니다. 그 값이
`base_threshold` 이상이면 턴은 `weak_target`에, 미만이면 `strong_target`에 갑니다.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `llm_classifier` |
| `mode` | ✅ 필수 | `capability` |
| `classifier_target` | ✅ 필수 | 판정 모델의 공개 model id 또는 [결정 모델](#decision_modelsname-선택) 이름. 물어보기만 하고 제공하지 않습니다 |
| `strong_target` | ✅ 필수 | 판정 모델이 자신 없어 하는 작업이 갈 model id |
| `weak_target` | ✅ 필수 | 판정 모델이 풀 수 있다고 본 작업이 갈 model id |
| `base_threshold` | ✅ 채팅 모델 판정 모델이면 필수 | 그래도 `weak_target`으로 보내는 해결 확률의 하한. `(0.0, 1.0]` 범위. 결정 모델 판정 모델과 함께 쓰면 거부합니다 |
| `threshold_step` | `0.0` | 유한하고 0 이상. 불확실한 판정에는 한 번, 지원되지 않는 판정에는 두 번, 매칭되지 않은 판정에는 `unmatched_steps`번(기본값 한 번) 더해집니다. `base_threshold + 2 × threshold_step`이 `1.0` 이하여야 합니다 |
| `unmatched_steps` | `1` | 매칭되지 않은 판정에 `threshold_step`을 더하는 횟수. `0`, `1`, `2` 중 하나. `threshold_step`이 `0`이면 효과가 없습니다 |
| `prompt` | 패키지 프롬프트 | 패키지 capability 프롬프트를 대체합니다. 스키마는 구조화 출력 설정으로 따로 보내므로 프롬프트에 `{{RESPONSE_SCHEMA}}`가 들어가면 안 되고, 공백만으로 이루어져도 안 됩니다 |
| `decision` | — | 결정 모델 판정 모델 전용 [`decision` 테이블](#decision-테이블) |

[결정 모델](#decision_modelsname-선택) 판정 모델에서는 `base_threshold`, `threshold_step`,
`unmatched_steps`, `prompt`, `max_output_tokens`를 거부합니다.

**`mode = "custom"`** — 프롬프트와 JSON 스키마를 직접 주고, JSON Pointer가 판정에서
**모델 그룹 이름**을 집어냅니다. 그 그룹의 첫 모델이 턴을 처리합니다. `any`와 `judge`는
예약된 필수 그룹이고, 나머지 이름은 전부 여러분의 것입니다. 한 항목이 둘보다 많은 모델
가운데서 고를 수 있는 이유가 이것입니다.

```toml
[models.router]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
prompt = "이 턴의 타깃을 정확히 하나 고르세요. 응답 스키마에 맞는 JSON만 반환하세요."
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `llm_classifier` |
| `mode` | ✅ 필수 | `custom` |
| `models.any` | ✅ 필수 | 고를 수 있는 모든 목적지. 다른 답변 그룹의 타깃은 전부 여기에도 있어야 하며(`judge`는 예외), 빠진 것이 있으면 시작 오류입니다 |
| `models.judge` | ✅ 필수 | 순서 있는 판정 후보 하나 이상. 물어보기만 하고 제공하지 않습니다 |
| `models.<이름>` | — | 직접 이름 붙인 그룹. 판정이 그 이름을 대면 그룹의 첫 모델이 뽑힙니다 |
| `default_target` | ✅ 필수 | 쓸 만한 판정이 나오지 않았을 때 쓰는 그룹. `judge`를 제외한 설정된 그룹이어야 하고 비어 있으면 안 됩니다 |
| `prompt` | ✅ 필수 | 판정 모델의 시스템 프롬프트. 공백만으로 이루어지면 안 되고 `{{RESPONSE_SCHEMA}}`가 들어가도 안 됩니다 — 스키마는 따로 보냅니다 |
| `response_schema` | ✅ 필수 | 안쪽 JSON 스키마를 담은 TOML 문자열. JSON 객체로 파싱되어야 하며, 제공자 래퍼는 shunt가 붙입니다 |
| `policy` | ✅ 필수 | `{ type = "target_selector", selector = "…" }` 형태. `selector`는 `/target` 같은 판정 안쪽을 가리키는 JSON Pointer입니다 |

두 모드가 함께 쓰는 키와, 여섯 개 [호출당 한도](#호출당-한도)는 다음과 같습니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `classify_trigger` | `every_request` | 판정 모델을 언제 부를지. `every_request`는 도구 연속 턴까지 포함해 모든 턴을 판정합니다. `user_turn`은 새 사람 턴마다 판정하고 그 사이의 도구 호출 동안 그 타깃을 유지합니다. `new_session`은 한 번만 판정하고 세션 내내 그 타깃을 다시 씁니다 |
| `message_hash_fallback` | `false` | 세션 id를 보내지 않는 클라이언트를 위해 첫 사용자 메시지로 유지 키를 잡습니다. `classify_trigger = "new_session"`이 필요하며, 다른 트리거에서 켜면 시작 오류입니다 |
| `recent_turn_window` | 설정 없음 | 설정하면 판정 모델이 추가로 보는 최근 턴 수. 최소 `1`. 결정 모델 판정 모델에는 항상 창이 있으며, 설정하지 않으면 `10`입니다 |
| `judge_max_images` | 설정 없음(한도 없음) | 최신 사용자 메시지의 이미지 가운데 판정 모델이 볼 수 있는 개수. `0`이면 텍스트와 이미지별 자리 표시자를 보냅니다. 양수 한도는 이미지를 잘라 내지 않습니다. 판정할 턴이 한도를 넘으면 판정 호출 없이 기본 타깃으로 가고 결과는 `input_rejected`입니다. classifier 형태의 [`[models.subagents]`](#modelssubagents-선택)에서도 쓸 수 있고, `escalation`과 `composite`에서는 쓸 수 없습니다. [판정 모델이 보는 이미지](/ko/guides/llm-classifier/#판정-모델이-보는-이미지) 참고 |
| `max_output_tokens` | `4096` | 판정 응답의 완성 토큰 상한. 최소 `1` |

판정 호출이 어떤 식으로든 실패하거나, `max_judge_calls`가 거부하거나, 판정할 턴이
`judge_max_images`를 넘으면, 턴은 알고리즘의 기본값 —
`capability` 모드는 `strong_target`, `custom` 모드는 `default_target` 그룹의 첫 모델 — 으로
가고 라우트 소스는 `classifier_fail_open`입니다. `count_tokens` 프로브는 판정 모델을 부르지
않습니다. 유지 상태와 예산, 프로브가 어떻게 동작하는지는
[LLM 분류기 가이드](/ko/guides/llm-classifier/#판정-모델이-도는-시점)에 있습니다.

[결정 모델](#decision_modelsname-선택)을 제외한 모든 타깃과 판정 모델은 스테이지 라우터와 같은
한 홉 규칙을 지키는 평범한 공개 model id이고, 채팅 모델 판정 모델은 **passthrough** 라우트로
해석되면 안 됩니다.
[위](#modelsrouterclassifier-선택)에서 말한 이유 그대로입니다.

#### `mode = "escalation"`

`llm_classifier`의 세 번째 모드는 각 세션을 `weak_target`에서 시작하고, 턴마다 붙잡아 둔
뒤 판정 모델이 **완성된** 턴을 판정하게 합니다. 같은 종류의 실패에 대한 새 증거를 대는
상향 전환 판정이 `confirmations`번 연속되면 세션이 고정(latch)되고, 그 턴과 이후의 모든 턴은 `strong_target`이 제공합니다. 복귀 정책을 두면 세션이 다시 돌아갈 수 있습니다.
[에스컬레이션 가이드](/ko/guides/escalation/)를 보세요.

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

# [models.router.escalation.deescalation]   # 선택적 복귀 정책
# strong_min_calls = 4
# strong_max_calls = 12
# confirmations = 2
# weak_cooldown_calls = 2
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `llm_classifier` |
| `mode` | ✅ 필수 | `escalation` |
| `classifier_target` | ✅ 필수 | 궤적 판정 모델의 공개 model id. 물어보기만 하고 제공하지 않습니다 |
| `strong_target` | ✅ 필수 | 세션이 고정된 뒤 제공하는 model id |
| `weak_target` | ✅ 필수 | 고정 전에 제공하는 model id. `classifier_target`과 같은 id여도 됩니다 |
| `prompt` | 패키지 프롬프트 | 패키지 궤적 판정 프롬프트를 대체합니다 |
| `max_output_tokens` | `4096` | 판정 응답의 완성 토큰 상한. 최소 `1` |
| `escalation.confirmations` | `2` | 고정에 필요한 연속 상향 전환 판정 수. 각 판정은 같은 종류의 실패에 대한 새 증거를 대야 합니다. 최소 `1`. `1`보다 크면 세션 id가 필요합니다. 없으면 매 턴이 0에서 시작해 세션이 끝내 고정되지 않습니다 |
| `escalation.recent_turn_window` | `28` | 판정 모델에게 보여 주는 최근 메시지 수. 최소 `1` |
| `escalation.window_message_chars` | `500` | 그 창 안의 메시지당 문자 수 상한. 최소 `50` |
| `escalation.deescalation` | — | 복귀 정책. 생략하면 고정된 세션은 `strong_target`에 머뭅니다 |
| `escalation.deescalation.strong_min_calls` | ✅ 필수 | 몇 번째 강한 턴부터 붙잡아 판정할지. 세션을 고정시킨 턴이 첫 번째입니다. 최소 `1`. 고정시킨 턴은 실시간으로 제공하므로 `1`은 `2`와 똑같이 동작합니다 |
| `escalation.deescalation.strong_max_calls` | — | 절대 한도. 강한 턴이 이만큼 쌓이면 다음 턴은 판정 없이 `weak_target`에서 시작합니다. `strong_min_calls` 이상이어야 합니다. 생략하면 한도가 없습니다 |
| `escalation.deescalation.confirmations` | ✅ 필수 | 복귀에 필요한 연속 복귀 판정 수. 최소 `1` |
| `escalation.deescalation.weak_cooldown_calls` | `0` | `strong_max_calls`로 강제 복귀한 뒤 판정 호출 없이 제공하는 약한 턴의 수 |

`[models.router.escalation]` 테이블은 선택입니다. 생략하면 세 기본값을 쓰며, 이는
업스트림이 벤치마크한 설정입니다. 여섯 개 [호출당 한도](#호출당-한도)는
`[models.router]`에 놓습니다. classifier 형태의
[`[models.subagents]`](#modelssubagents-선택) 오버레이는 여전히 `mode = "custom"`만
받습니다.

복귀 정책에는 세션 id가 필요합니다. 이 정책의 판정 호출은 약한 턴의 판정 호출과 같은
`max_judge_calls`를 쓰므로, 정책을 추가할 때 이 한도를 올리세요.
[약한 타깃으로 복귀](/ko/guides/escalation/#약한-타깃으로-복귀)를 보세요.

`classifier_target`과 달리 `weak_target`은 **passthrough** 라우트여도 됩니다. 보류된 턴의
라우트 소스와 실패 처리는 [보류된 턴](#보류된-턴-escalation과-advisor)을 보세요.

#### `type = "composite"`

판정 모델이 스테이지 라우터의 fall-open 티어를 정하고, 신호 채점에는 손대지 않습니다.
stage 테이블은 **`picker`를 받지 않습니다** — 그 티어는 classifier가 공급하기 때문입니다.
그래서 여기에 `picker`를 적으면 시작 오류입니다.
[컴포지트 가이드](/ko/guides/composite/)를 보세요.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `composite` |
| `classifier.target` | ✅ 필수 | 티어 판정 모델의 공개 model id 또는 [결정 모델](#decision_modelsname-선택) 이름. 물어보기만 하고 제공하지 않습니다 |
| `classifier.base_threshold` | ✅ 채팅 모델 판정 모델이면 필수 | 그래도 효율 티어로 보내는 `p_solve` 하한. `(0.0, 1.0]` 범위. 결정 모델 판정 모델과 함께 쓰면 거부합니다 |
| `classifier.classify_trigger` | ✅ 필수 | `user_turn`은 사람이 말할 때마다 티어를 다시 고르고, `new_session`은 한 번 골라 유지합니다. `every_request`는 여기서 **거부됩니다** — 도구 단계마다 판정을 부르는 비용이야말로 이 타입이 피하려는 것이기 때문입니다 |
| `classifier.message_hash_fallback` | `false` | 세션 id를 보내지 않는 클라이언트를 위해 첫 사용자 메시지를 해시해 티어를 유지합니다 |
| `classifier.decision` | — | 결정 모델 판정 모델 전용 [`decision` 테이블](#decision-테이블) |
| `stage.capable_target` | ✅ 필수 | 강한 티어 |
| `stage.efficient_target` | ✅ 필수 | 효율 티어 |
| `stage.confidence_threshold` | ✅ 필수 | 결정적인 신호에 필요한 보강 정도. `(0.0, 1.0]` 범위 |
| `stage.recent_turn_window` | `3` | 신호를 계산할 때 보는 최근 tool result 수. 최소 `1` |
| `stage.capable_hold_turns` | `0` | 신호가 티어를 바꾼 뒤 그 티어를 유지하는 턴 수. 양방향으로 적용되며, 위로 바뀐 뒤에는 라우트 소스 `capable_hold`, 아래로 바뀐 뒤에는 `efficient_hold`로 보고됩니다. `classify_trigger = "user_turn"`에서는 새 사용자 턴이 유지를 해제합니다. shunt 기본값은 `0`, 업스트림은 `2`입니다 |
| `stage.tool_semantics` | — | [`[models.router.tool_semantics]`](#modelsroutertool_semantics-선택)과 같은 네 목록이며 규칙도 같습니다. `bash`, `exec`처럼 libsy에 내장된 이름도 거부합니다 |

여섯 개 [호출당 한도](#호출당-한도)는 두 하위 테이블이 아니라 `[models.router]`에
놓습니다. classifier가 닿지 못한 턴은 `stage.efficient_target`으로 fall-open하며, 이는
본문 없는 표면이 보고하는 값이기도 합니다.

#### `type = "advisor"`

**실행 모델**(executor) 하나가 클라이언트가 보는 모든 턴을 제공합니다. 더 강한
**어드바이저**(advisor)가 실행 모델의 마무리 턴을 클라이언트가 보기 전에 리뷰하고, 붙잡아
둔 턴을 승인하거나 실행 모델을 다시 작업으로 돌려보냅니다. 어드바이저는 턴을 제공하지
않습니다. [advisor 게이트 가이드](/ko/guides/advisor/)를 보세요.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `advisor` |
| `executor_target` | ✅ 필수 | 클라이언트가 보는 모든 턴을 제공합니다 |
| `advisor_target` | ✅ 필수 | 보류된 턴을 리뷰합니다. 제공하지 않습니다 |
| `gate_trigger` | `no_tool_call` | 리뷰를 일으키는 조건. `no_tool_call`(실행 모델이 도구 호출 없이 끝낸 첫 턴) 또는 `pattern` |
| `gate_trigger_pattern` | 미설정 | `pattern` 트리거의 정규식. 앵커 없이 검색합니다. `pattern`에서는 비어 있지 않은 값이 필수이고, `no_tool_call`에서 설정하면 시작 오류입니다 |
| `max_reviews` | `1` | 세션당 허용되는 리뷰 수. 최소 `1`. `x-claude-code-session-id`가 없는 요청은 그 자체로 하나의 세션으로 세므로, 세션이 없는 호출자끼리 예산을 공유하지 않습니다 |
| `gate_stall_turns` | `0` | 대화에 이만큼의 어시스턴트 턴이 쌓이면 작업 중간 점검으로 한 턴을 리뷰합니다. `0`은 끔 |
| `gate_min_tool_results` | `0` | `no_tool_call` 턴을 리뷰할 수 있기 전에 대화에 있어야 하는 tool result 수 |
| `advisor_max_tokens` | `2048` | 리뷰 한 번의 출력 토큰 상한. 최소 `1` |
| `advisor_temperature` | 미설정 | 리뷰의 샘플링 온도. 설정하지 않으면 리뷰 요청에서 뺍니다 |
| `transcript_max_chars` | `200000` | 어드바이저에게 보내는 트랜스크립트의 상한. 더 길면 가운데를 잘라 냅니다. 최소 `256` |
| `fail_open` | `true` | 리뷰가 실패하면 붙잡아 둔 턴을 제공합니다. `false`면 대신 요청을 `502`로 실패시킵니다 — 세션이 `max_judge_calls`를 다 써서 리뷰를 아예 보내지 않은 경우도 마찬가지입니다. 실패한 리뷰는 여전히 그 결과(예: `upstream_error`, `timeout`)로 집계되고, `max_judge_calls`가 거부한 리뷰는 `budget_exhausted`로 집계됩니다 |
| `reviewer_system_prompt` | 패키지 프롬프트 | APPROVE/REDO 리뷰어 프롬프트를 대체합니다 |
| `redo_feedback_prefix` | 패키지 프롬프트 | 실행 모델에게 돌려보내는 REDO 계획 앞에 붙는 문구를 대체합니다 |

여섯 개 [호출당 한도](#호출당-한도)는 `[models.router]`에 놓습니다.

`advisor_target`과 달리 `executor_target`은 **passthrough** 라우트여도 됩니다. 세션에 리뷰
예산이 남아 있는 동안에는 실행 모델의 모든 턴을 붙잡아 둡니다 —
[보류된 턴](#보류된-턴-escalation과-advisor)을 보세요.

#### 보류된 턴: escalation과 advisor

**보류된**(gated) 턴 — 고정 전 escalation의 약한 턴, 복귀 정책이 판정하는 강한 턴, 또는
리뷰 예산이 남은 세션의 advisor 실행 모델 턴 — 은 먼저 만들어 붙잡아 두었다가 판정이 나온 뒤에만 제공하며, 응답
헤더는 재생이 시작될 때에야 확정됩니다. 다른 모든 턴은 이전과 똑같이 스트리밍됩니다.
호출자의 모드를 어떻게 유지하는지, 무엇이 완성된 턴인지, 붙잡아 두는 데 드는 비용은
[라우팅 개요](/ko/guides/routing/#보류된-턴)에 있습니다.

`x-gateway-route-source` — 그리고 `shunt.router.decisions`의 `source` 레이블 — 가 무슨
일이 있었는지 알려 줍니다.

| 소스 | 항목 | 의미 | 전달 |
| :-- | :-- | :-- | :-- |
| `escalation_weak` | escalation | 판정 모델이 약한 턴을 통과시켰습니다. 거절했거나, 상향 전환 연속 횟수가 아직 `confirmations`보다 작습니다. 강제 복귀 뒤 판정하지 않는 구간의 턴도 포함합니다 | 재생 |
| `escalation_latch` | escalation | 세션이 이 턴이나 그 이전에 고정되어 강한 타깃이 턴을 제공했습니다 | 실시간 |
| `escalation_strong` | escalation | 복귀 정책이 있을 때, 강한 턴을 붙잡아 판정했습니다. 판정이 무엇이든 그 턴을 제공합니다 | 재생 |
| `escalation_fallback` | escalation | 약한 턴이 실패했거나, 종료 표시 전에 끊겼거나, 업스트림이 컨텍스트 윈도에 비해 너무 길다며 거부해 강한 타깃이 턴을 제공했습니다. 복귀 정책이 있으면, 붙잡아 둔 강한 턴이 완성되기 전에 끊겨 약한 타깃이 제공한 턴도 포함합니다. 판정 모델은 부르지 않았습니다 | 실시간 |
| `classifier_fail_open` | escalation | 약한 턴이든 강한 턴이든, 붙잡아 둔 턴이 완성된 뒤 판정이 실패해 그 턴을 제공했습니다 | 재생 |
| `advisor_approve` | advisor | 실행 모델 턴을 리뷰해 승인했습니다 | 재생 |
| `advisor_pass` | advisor | 실행 모델 턴을 리뷰 없이 제공했습니다. 게이트에 걸리지 않았거나(예: 도구 호출로 끝나는 턴), 리뷰를 예약할 수 없었습니다 | 재생 |
| `advisor_fail_open` | advisor | 완성된 실행 모델 턴 뒤에 리뷰가 실패해 그 턴을 제공했습니다 | 재생 |
| `advisor_redo` | advisor | 리뷰어가 REDO라고 했습니다. 버린 턴은 보내지 않았고, 이것은 실행 모델의 재실행입니다 | 실시간 |
| `advisor_exhausted` | advisor | 세션의 `max_reviews`를 다 썼거나 리뷰 모델 호출이 세 번 실패해서(실패한 호출은 `max_reviews`를 돌려받습니다) 실행 모델이 버퍼링 없이 스트리밍합니다 | 실시간 |
| `gated_error` | 둘 다 | 보류된 턴을 제공할 수 없었습니다 — 아래를 보세요 | 오류 |

**무언가 실패하면:**

| 실패한 것 | `escalation` | `advisor` |
| :-- | :-- | :-- |
| 보류된 턴이 `gated_*` 한도를 넘거나 종료 표시 전에 끝남 | 헤더를 보내기 전에 버리고, 강한 타깃이 턴을 실시간으로 제공합니다(`escalation_fallback`). 붙잡아 둔 강한 턴이면 약한 타깃이 제공하며, 그 턴은 횟수에 넣지 않고 다음 턴은 `strong_target`에서 시작합니다 | 헤더를 보내기 전에 버리고, 요청은 Anthropic 오류 형태의 게이트웨이 소유 `502`로 실패합니다(`gated_error`). REDO도 페일오버 시도도 아닙니다 — 업스트림은 이미 `2xx`로 답했습니다 |
| 보류된 호출의 업스트림이 컨텍스트 윈도에 비해 너무 길다며 턴을 거부함: `error.message`에 — 메시지에 해당 문구가 없으면 JSON이든 아니든 원본 본문 전체에 — `prompt is too long`, `maximum number of tokens`, `context window`, `context length` 중 하나가 들어 있는 `400` | 강한 타깃이 턴을 실시간으로 제공합니다(`escalation_fallback`). 붙잡아 둔 강한 턴이면 그대로 전달합니다(`gated_error`) | 클라이언트가 컨텍스트를 압축할 수 있도록 그대로 전달합니다(`gated_error`) |
| 보류된 호출의 업스트림이 그 밖의 오류 상태로 답함 | 실시간 턴과 마찬가지로 업스트림의 `retry-after`와 함께 클라이언트에 그대로 전달합니다(`gated_error`). `chatgpt_oauth` 계정 풀의 계정이 모두 소진된 경우도 마찬가지입니다 | 그대로 전달합니다(`gated_error`) |
| 완성된 턴 뒤에 판정이나 리뷰가 실패함 — 타임아웃, 너무 크거나 파싱할 수 없는 응답, 업스트림 오류, `max_judge_calls` 소진 | 붙잡아 둔 턴을 제공합니다(`classifier_fail_open`). 강한 턴이면 횟수에도 넣고, 연속된 복귀 판정은 처음부터 다시 셉니다. 판정할 차례가 되었지만 시작할 때 이미 `max_judge_calls`를 다 쓴 강한 턴은 붙잡지 않고 실시간으로 스트리밍하며(`escalation_latch`), `budget_exhausted`로 집계합니다 | `fail_open = true`면 실행 모델 턴을 제공하고(`advisor_fail_open`), `fail_open = false`면 요청이 게이트웨이 소유 `502`로 실패합니다(`gated_error`). `max_judge_calls`가 리뷰를 거부한 경우도 마찬가지입니다. 실패한 리뷰는 여전히 그 결과(예: `upstream_error`, `timeout`)로 집계되고, `max_judge_calls`가 거부했다면 `budget_exhausted`로 집계됩니다 |

#### `type = "auto"`

업스트림의 스테이지 라우터 프리셋입니다. `picker = "efficient_first"`와
`confidence_threshold = 0.5`를 쓰고 나머지 스테이지 키는 모두 shunt 기본값입니다. `type`
외에는 두 타깃만 받으므로, 다른 스테이지 키를 지정하려면 `type = "stage_router"`를 쓰세요.
여기에는 `[models.router.classifier]`와 호출당 한도 키도 포함됩니다 — 프리셋에는 판정
모델이 없으므로 `auto` 항목에 classifier 테이블을 두면 시작 오류입니다.

```toml
[[models]]
id = "claude-quick"

[models.router]
type = "auto"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `auto` |
| `capable_target` | ✅ 필수 | `stage_router`와 같습니다 |
| `efficient_target` | ✅ 필수 | `stage_router`와 같습니다 |

#### `type = "random"`

타깃 둘 이상에 가중치를 둬 트래픽을 나눕니다. 카나리 배포용입니다. 기본값에서는 Claude
Code 세션 하나가 같은 갈래에 머무릅니다.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `random` |
| `targets` | ✅ 필수 | 트래픽을 나눌 model id 목록 |
| `weights` | 균등 | 타깃마다 0 이상의 가중치 하나. `0`은 그 타깃을 비활성화합니다. 각 가중치는 유한해야 하며 합계도 유한해야 합니다 — 합이 무한대로 넘치는 목록은 로드 시 거부됩니다 |
| `seed` | `0` | `session` 친화도에서는 해시 솔트, `request` 친화도에서는 추첨 시드 |
| `affinity` | `session` | `session`은 한 세션을 한 갈래에 묶고, `request`는 요청마다 추첨합니다 |

`affinity = "session"`에서 갈래는 `sha256(seed ‖ model ‖ 세션 id)`를 가중치 범위로
환산한 값이며, `x-claude-code-session-id`가 없는 요청은 가중치 추첨을 새로 합니다. 세션
친화도는 접근 제어가 아니라 고정(stickiness)입니다. 요청 본문이 없는 표면은 가중치가 양수인
첫 번째 타깃을 보고합니다. [라우팅 개요](/ko/guides/routing/#random)를 보세요.

#### `type = "noop"`

업스트림을 전혀 호출하지 않고 응답합니다. 호출자가 쓴 모드 그대로 비어 있는 종료
어시스턴트 메시지를 만들어 줍니다. `stream: true`에는 올바른 SSE 시퀀스(`message_start`,
`stop_reason: "end_turn"`을 담은 `message_delta`, `message_stop`)를, 그렇지 않으면 Message
JSON 객체 하나를 보냅니다. `count_tokens`는 `input_tokens: 0`으로 답합니다. 이 라우트도
다른 라우트와 똑같이 인증을 거치므로 인증 구멍이 아닙니다 — 토큰을 전혀 쓰지 않고 인바운드
경로 전체를 확인하는 클라이언트 연결 점검용입니다.

```toml
[[models]]
id = "claude-noop"

[models.router]
type = "noop"
```

받는 키는 `type` 하나뿐입니다.

#### `type = "prefill_router"`

학습형 라우터입니다. 업스트림의 분류기가 가장 최근의 텍스트 사용자 턴을 채점해 항목의
타깃 중 하나를 고르며, 업스트림 판정 모델을 호출하는 대신 이 프로세스 안에서 모델을
돌립니다.

**이 타입만은 빌드를 가립니다.** `prefill_router`는 `prefill-router` 카고 피처를 켰을
때만 컴파일에 들어가고, 이 피처는 **기본으로 꺼져 있으며** 릴리스 워크플로가 켜는 일도
없습니다. 그래서 릴리스 바이너리에도 Homebrew 설치본에도 들어 있지 않습니다. 소스에서
빌드하세요.

```sh
cargo build --release --features prefill-router          # 대시보드가 필요하면 ,ui 를 붙입니다
```

아래 설정은 어느 빌드에서나 파싱됩니다. 다른 것은
로드입니다. 피처가 없는 바이너리에서는 로드가 실패하므로, 설정한 알고리즘 없이 게이트웨이가
떠 버리는 대신 `shunt check`가 이를 보고합니다. 이 피처 오류는 해당 테이블에 대한 다른 모든
지적보다 먼저 보고되므로, 키 단위 규칙(빈 타깃, 비어 있는 `checkpoint`, 0 이하의
`max_length`·`batch_size`)은 피처를 켠 빌드가 보고하는 것입니다.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | `prefill_router` |
| `targets` | ✅ 필수 | 고를 대상 model id 목록. 체크포인트의 헤드 순서대로 적습니다 |
| `checkpoint` | ✅ 필수 | 텐서만 담긴 라우터 체크포인트 경로. 상대 경로는 프로세스의 작업 디렉터리를 기준으로 해석됩니다 |
| `device` | 자동 감지 | 라우터를 돌릴 torch 디바이스 — `cpu`, `cuda`, `cuda:0` |
| `cache_dir` | — | 인코더와 토크나이저를 위한 Hugging Face 캐시 디렉터리 |
| `max_length` | `2048` | 인코더 입력의 최대 토큰 길이. 그보다 긴 입력은 잘립니다. `0`보다 커야 하며, 지정하지 않으면 업스트림 기본값을 그대로 씁니다 |
| `batch_size` | `32` | 인코더 forward 한 번에 넣는 프롬프트 최대 개수. `0`보다 커야 하며, 지정하지 않으면 업스트림 기본값을 그대로 씁니다 |

**운영자가 직접 준비해야 하는 것.** 이 피처는 PyO3로 Python을 임베드하므로 빌드가
libpython을 링크하고, 실행 중인 게이트웨이는 임베드한 인터프리터에서 `torch`,
`transformers`, `numpy`, `accelerate`를 import할 수 있어야 합니다. 빌드할 때
`PYO3_PYTHON`을 그 인터프리터(3.10 이상, 공유 libpython 포함)로 지정하세요. 지정하지 않으면
PyO3가 `PATH`에서 처음 찾은 `python3`를 씁니다. 라우터 체크포인트도 필요합니다. Switchyard
v0.5.0은 체크포인트도, 익스포터도, 인코더 애셋도 제공하지 않으므로 호환되는 체크포인트를
구하거나 학습시키는 일은 운영자의 몫입니다. 둘 중 하나라도 없으면 게이트웨이는 기동을
거부하고, 핫 리로드에서 같은 문제를 만나면 리로드를 거부해 돌아가던 설정을 그대로 둡니다.

```text
models entry <id> router type = "prefill_router" failed to load: <upstream error>
```

리로드는 라우터를 다시 만들고 세션별 친화도는 라우터 안에 있으므로, 리로드하면 각 세션이
어느 타깃에 있었는지 잊습니다.

**입장 심사가 먼저입니다.** 라우터는 `[server.auth]`와 gateway policy의 `availableModels`가 요청을
통과시킨 뒤에만 구동됩니다. 인바운드 인증은 라우터가 고를 하나의 타깃이 아니라 엔트리가 이름 붙인
모든 타깃을 기준으로 하므로, 타깃 중 하나라도 크리덴셜을 주입하면 호출자는 인증해야 합니다.
반면 managed-model 정책은 요청된 id만 확인하므로, `availableModels`에는 이 id를 적을 뿐 내부
타깃을 적지 않습니다. 따라서 두 관문 중 하나라도 거절한 호출자는 추론을 실행시키지 못하고,
그가 보낸 세션 id에 친화도가 기록되지도 않습니다.

앞 문장의 조건을 그대로 읽어야 합니다. 타깃이 *전부* 패스스루인 엔트리는 envelope 어디에도
크리덴셜을 주입하지 않으므로, 인바운드 인증은 요구할 것이 없어 익명 호출자까지 그대로
통과시키고, 그 호출자가 라우터를 구동합니다. 구동 자체를 보호하려면 크리덴셜을 주입하는
타깃을 두십시오. 전부 패스스루인 엔트리는 `[server.auth]`로도 gateway 로그인으로도
보호되지 않습니다.

**턴을 어떻게 결정하는가.** 알고리즘에 넘기는 것은 `user`와 `assistant` 역할, 그리고
`text`와 `tool_result` 블록뿐입니다. 알고리즘은 가장 최근의 텍스트 사용자 턴을 채점하고,
블록이 전부 `tool_result`인 메시지는 새 사람의 턴이 아니라 툴 연속으로 봅니다. 세션 식별은
`x-claude-code-session-id`에서, 위임된 자식이면 `x-claude-code-agent-id`도 함께 읽습니다.
그래서 연속 요청은 추론을 다시 돌리지 않고 그 턴의 결정을 재사용합니다. 둘 다 보내지 않는
호출자는 업스트림 규칙대로 첫 사용자 메시지의 해시로 돌아갑니다. 추론은 블로킹 워커에서
항목당 한 번에 하나씩 실행됩니다. `count_tokens` 프로브도 같은 방식으로 결정되며, 연속
요청일 때는 추론이 아니라 친화도 적중입니다.

`x-gateway-route-source`와 `shunt.router.decisions{algorithm="prefill_router"}`의 `source`
라벨은 셋 중 무엇이 일어났는지 알려 줍니다.

| 소스 | 의미 |
| :-- | :-- |
| `prefill` | 라우터가 턴을 결정함 — 추론이거나 세션 친화도 적중 |
| `prefill_fail_open` | 라우팅 호출이 실패해 기본 타깃으로 보냄. 업스트림 규칙대로 `targets`의 첫 항목입니다 |
| `prefill_default` | 요청 본문이 없는 표면 — `/v1/models` 디스커버리, `GET /routes`, 모델 해석 — 은 채점할 턴이 없으므로 첫 번째 타깃을 보고합니다 |

`GET /routes`는 해당 항목을 `algorithm: "prefill_router"`와 타깃 목록으로 보여 줍니다.
`shunt.stage_router.*` 메트릭은 시그널 전용 라우터의 것으로 남고 prefill 행은 생기지
않습니다.

#### 검증

타깃이 그 자체로 라우터인 경우, 빈 타깃, `(0.0, 1.0]`을 벗어난 문턱값,
`recent_turn_window`가 `0`인 경우, 라우터 **id**가 `[1m]` 또는 `[1M]`으로 끝나는 경우, 어느 한쪽이
라우터 테이블을 가진 중복 `[[models]]` id, 이 빌드가 구현하지 않은 `type`, 같은 항목이
`[models.upstream_model]`도 선언한 경우는 시작 오류입니다. `prefill_router` 항목에서는 빈 `targets`,
같은 타깃을 두 번 적은 경우, 빈 `checkpoint`, `0`인 `max_length`나 `batch_size`도 시작
오류입니다. 이 검사들은 피처를 **켠** 빌드가 보고하는 것입니다. 피처가 없는 빌드는 그 검사에
닿기 전에 빠진 cargo 피처를 알리며 항목을 거부하기 때문입니다. 중복 타깃은 다른 모든 타깃
비교와 마찬가지로 끝의 `[1m]`/`[1M]` 힌트를 제거한 뒤 비교합니다. 맵이 없는 두 항목은 원래 같은
id를 공유할 수 있지만, 라우터는 디스커버리 메타데이터가 아니라 라우팅 정책을 지정하므로
중복되면 하나의 id에 두 정책이 남습니다. 타깃 id는 라우팅이 매칭하는 방식과 동일하게 끝의
`[1m]` 또는 `[1M]` 힌트를 제거한 뒤 비교합니다. 그래서 자기 라우터를 가진 항목으로 해석되는
타깃은 두 `type`이 무엇이든 거부되며, 이것이 해석을 한 홉으로 묶어 둡니다.
[`[models.router.classifier]`](#modelsrouterclassifier-선택) 타깃도 같은 한 홉 규칙을
따르며 검사가 두 가지 더 붙습니다. `classifier.base_threshold`는
`confidence_threshold`와 똑같이 범위를 검사하고, 판정 타깃은 passthrough 라우트로
해석되면 안 됩니다 — 실효 체인에 passthrough 업스트림이 들어 있는 타깃은 판정 호출에서
호출자의 자격 증명이 제거된 뒤 실행할 것이 남지 않으므로 시작 오류입니다.
`auth = "none"`은 허용됩니다. 자격 증명을 요구하지 않는 엔드포인트와 자격 증명이 사라진
엔드포인트는 다릅니다. [호출당 한도](#호출당-한도) 여섯 개 중
하나라도 `0`이면 해당 키를 알려 주는 시작 오류입니다. 다음
네 가지는 로드를 실패시키지 않고 경고만 냅니다. 각각 운영자가 의도했을 법한 설정이기
때문입니다 — 명시적 라우트와 매칭되지 않는 타깃(매칭되지 않는 다른 id와 마찬가지로
`server.default_provider`로 해석되며, 이제 모든 라우터 `type`에 적용됩니다), 같은 id로
해석되는 `capable_target`과 `efficient_target`(두 티어를 의도적으로 한 모델로 합친 경우),
`confidence_threshold`보다 낮은 `deescalate_threshold`(비용을 우선하는 배포가 원할 수 있는,
내려가는 쪽을 더 쉽게 만든 설정), 그리고 라우터 자신의 id를 지정한 `[[routes]]` 항목(해당
id의 목적지는 라우터가 정하므로 조회되지 않습니다). id가 그저 그 접두사로 시작할 뿐인
`[[route_prefixes]]` 항목은 경고하지 **않습니다** — 그 접두사에 해당하는 다른 id는 여전히
처리하기 때문입니다. 각 경고는 로드할 때마다 한 번씩 나오며, 핫 리로드도 로드이므로 설정을
고치지 않으면 리로드할 때마다 다시 나옵니다.

### `[models.subagents]` (선택)

어떤 `[[models]]` 항목에도 붙일 수 있는 **위임된 작업** 전용 오버레이입니다 —
`[models.upstream_model]` 맵을 가진 항목, `[models.router]` 테이블을 가진 항목, 맵이 없어
`[[routes]]`로 해석되는 id 모두입니다. 그 id를 요청하는 `Task` 서브에이전트, 훅 에이전트,
워크플로 서브에이전트는 오버레이의 타깃으로 우회되며, 부모 세션 자신의 턴은 이 테이블을
전혀 보지 않습니다. [서브에이전트 라우팅 가이드](/ko/guides/subagents/)를 보세요.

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

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `type` | ✅ 필수 | 위의 고정 형태인 `passthrough`, 또는 판정 모델이 자식의 타깃을 고르는 [`llm_classifier`](#subagents-type--llm_classifier) |
| `target` | ✅ 필수(`passthrough`) | `by_type`이 해당 에이전트 타입에 아무것도 지정하지 않았을 때 위임 턴이 가는 model id — 에이전트 타입 헤더가 전송되지 않으면 모든 위임 턴이 여기로 갑니다 |
| `by_type` | `{}` | 에이전트 타입 → model id. `x-claude-code-agent-type`의 값 그대로를 키로 씁니다 |

**무엇이 위임된 작업인가.** `x-claude-code-request-class`가 `subagent` 또는 `workflow`인
요청, 그리고 그 헤더가 없을 때는 비어 있지 않은 `x-claude-code-agent-id`를 실은
요청입니다. `main`, `compaction`, `auxiliary`는 오버레이를 타지 않으며, `by_type`을 쓰려면
클라이언트가 `CLAUDE_CODE_GATEWAY_HINT_HEADERS=1`을 설정해야 합니다 —
[무엇이 위임된 작업인가](/ko/guides/subagents/#무엇이-위임된-작업인가)를 보세요.

**`by_type` 키는** 대소문자까지 포함해 정확히 매칭되며, 매칭 대상은
[서브에이전트 라우팅 가이드](/ko/guides/subagents/#passthrough-형태)에 나열된
`x-claude-code-agent-type`의 리터럴 값입니다. 비어 있거나 공백이 섞인 키는 시작
오류입니다. 절대 매칭될 수 없기 때문입니다.

**타깃은** 라우터 타깃과 동일한 한 홉 규칙을 따르는 평범한 공개 model id입니다. `target`과
모든 `by_type` 값은 끝의 `[1m]`/`[1M]` 힌트를 제거한 뒤 자기 `[models.router]`나
`[models.subagents]` 테이블을 가진 항목으로 해석되어서는 안 되며, 라우터 타깃도 이 오버레이를
가진 항목으로 해석될 수 없습니다. 빈 타깃, `[1m]` 또는 `[1M]`으로 끝나는 오버레이 보유 id,
어느 한쪽이 이 테이블을 가진 중복 `[[models]]` id는 시작 오류입니다. 명시적 라우트와
매칭되지 않는 타깃은 라우터 타깃과 마찬가지로 로드 시점에 경고만 내고, 여전히
`server.default_provider`로 해석됩니다.

**상태 없음.** 타깃은 오직 설정과 요청 헤더만의 함수입니다 — 세션 핀도, 저장소도, 판정자
호출도 없습니다. 우회된 턴은 `by_type`이 맞으면 `subagent_type`, `target` 폴백이면
`subagent`를 `x-gateway-route-source`로 보고하고, `algorithm = "subagents"`로 집계됩니다.
요청이 없는 표면은 오버레이의 우회된 타깃을 결코 해석하지 않으며, 오버레이는 `GET /routes`의
`routers` 배열에 실리는 일이 없습니다.

#### subagents `type = "llm_classifier"`

오버레이의 두 번째 형태입니다. 고정된 타깃 대신, 판정 모델이 위임된 작업을 읽고 그 일을
맡을 그룹의 이름을 댑니다. 여기에는 `mode = "custom"`만 있고 — `mode = "capability"`는
시작 오류입니다 — 키는 [위](#type--llm_classifier)에서 설명한 `custom` 모드의 것입니다.
[서브에이전트 라우팅 가이드](/ko/guides/subagents/#llm_classifier-형태)를 보세요.

```toml
[models.subagents]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
classify_trigger = "new_session"
max_output_tokens = 64
prompt = """
위임된 작업에 맞는 타깃을 정확히 하나 고르세요.

- 코드 리뷰, 비평, 감사, 정확성 분석에는 "capable"을 고르세요.
- 구현, 조사, 설명, 그 밖의 위임 작업에는 "efficient"를 고르세요.

응답 스키마에 맞는 JSON만 반환하세요.
"""
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

`[models.router]` 형태와 다른 규칙이 셋 있습니다.

- **`classify_trigger`의 기본값이 `new_session`이고**, `user_turn`은 거부됩니다.
- **`message_hash_fallback`은 `false`여야 합니다.** 분류는 (세션, 에이전트)로 키를
  잡습니다.
- **부모는 분류되지 않습니다.** 위임된 작업이 아닌 턴은 이 테이블이 없는 것처럼 항목을
  해석하고 판정 호출도 하지 않습니다.

여섯 개 [호출당 한도](#호출당-한도)는 호출을 만드는 주체인 이 테이블에 놓습니다. 판정
모델은 다른 곳과 같은 규칙을 지킵니다 — 한 홉, 그리고 passthrough 라우트 금지입니다.

## `[decision_models.<name>]` (선택)

**결정 모델**은 라우터의 질문에, 정해진 선택지마다 확률을 매겨 답합니다. 판정만 하며, 턴에
답하지 않고 `/v1/models`에도 나오지 않습니다. [`composite`](#type--composite) 라우터의 판정
모델과 [`mode = "capability"`인 `llm_classifier`](#type--llm_classifier)의 판정 모델만 이 이름을
쓸 수 있습니다. 다른 곳에 쓰면 설정 로드가 실패합니다. 어떻게 라우팅하고 무엇을 받는지는
[LLM 분류기 가이드](/ko/guides/llm-classifier/#결정-모델을-판정-모델로-쓰기)에서
설명합니다.

```toml
[decision_models.decide]
endpoint = "https://openrouter.ai/api/v1/decisions"
api_key_env = "DECISION_API_KEY"
model = "inception/mercury-decide:free"
```

| 키 | 필수 | 의미 |
| :-- | :-- | :-- |
| `endpoint` | ✅ | 서비스의 결정 라우트 전체 URL. `https`, 또는 루프백 호스트의 `http`이며 userinfo가 없어야 합니다 |
| `api_key_env` | ✅ | 서비스 키를 담은 환경 변수. 호출할 때마다 읽어 `Authorization: Bearer`로 보냅니다. 이름에 `=`가 들어가면 안 됩니다 |
| `model` | ✅ | 서비스에 보내는 모델 이름 |

판정 모델 키에는 `<name>`을 `[1m]` 힌트를 붙이거나 붙이지 않고 적습니다. 이름 자체는 비어 있거나
`[1m]`으로 끝나면 안 되고, provider 이름, `[[models]]` id, `[[routes]]` model과 같으면 안 됩니다.
서비스는 System One 형식을 사용해야 합니다. 루프백 `http` 엔드포인트 호출은 호스트 프록시를
거치지 않으며, 어떤 호출도 리다이렉트를 따라가지 않습니다.

[입장 심사](/ko/guides/routing/#판정-호출)에서 결정 모델은 게이트웨이 자격 증명을 쓰는 판정 모델로
칩니다.

### `decision` 테이블

`capability` 분류기에서는 `[models.router.decision]`, 컴포지트 라우터에서는
`[models.router.classifier.decision]`입니다. 생략할 수 있습니다. 채팅 모델 판정 모델 옆에 두면
비어 있어도 설정 로드가 실패합니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `cutoff` | `capability`는 `0.6`, `composite`는 `0.92` | `0`부터 `1`까지. 비교 대상 확률이 이 값을 초과하면 턴은 capable입니다 |
| `instructions` | 패키지 지침 | 기본 지침을 대체합니다 |
| `choices` | `capable`과 `efficient` | `{ id, description }` 배열. 비어 있으면 안 되고 id가 중복되면 안 됩니다 |
| `apply_cutoff_to` | `capable` | 확률을 `cutoff`와 비교할 선택지. 선택지에 있는 이름이어야 합니다 |

기본 질문은 작업을 강한 모델로 시작할지 효율 모델로 시작할지 묻습니다. 작업 전체의 성공률을
먼저, 총비용 절감을 그다음으로 둡니다. `capable` id가 없는 `choices`를 직접 쓰려면
`apply_cutoff_to`가 필요합니다.

```toml
# 컴포지트 라우터에서는 [models.router.classifier.decision]을 씁니다.
[models.router.decision]
cutoff = 0.7
instructions = "Pick the kind of model this task needs."
apply_cutoff_to = "hard"
choices = [
  { id = "hard", description = "The task needs the more capable model." },
  { id = "routine", description = "The efficient model can complete the task." },
]
```

[호출당 한도](#호출당-한도) 가운데 `judge_timeout_ms`, `judge_max_response_bytes`,
`max_judge_calls`가 결정 호출에 적용됩니다.

## `[store]` (선택)

풀 쿼터, 게이트웨이 refresh token, 지출 한도와 감사 기록을 위한 선택적 트랜잭션 저장소로, SQLite 또는 PostgreSQL을 사용합니다. 이 테이블이 없으면 아무것도 바뀌지 않습니다. 세 하위 시스템은 기존과 똑같이 JSON `state_path` 스냅샷과 복원 경로를 유지합니다. 이 테이블을 설정하면 저장소가 스냅샷을 대체하고, 기존 스냅샷은 한 번만 가져옵니다. 전체 동작은 [`docs/store.md`](https://github.com/pleaseai/shunt/blob/main/docs/store.md)(영문)에 있습니다. 기존 스냅샷을 저장소로 옮기는 절차는 [저장소로 마이그레이션](/ko/guides/store-migration/)을 참고하세요. `[store]`는 재시작 전용입니다. 설정 reload 중에 바꾸면 경고를 로그로 남기고, 재시작한 뒤에 적용됩니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `backend` | — (필수) | `"sqlite"` 또는 `"postgres"`. `"postgres"`는 `store-postgres` Cargo feature로 빌드해야 합니다. 사전 빌드된 릴리스 바이너리에는 포함되어 있고, `cargo build`와 `cargo install`에는 포함되지 않습니다(`--features store-postgres`로 빌드). feature가 없으면 설정 로드가 실패하며 오류에 feature 이름이 나옵니다 |
| `url` | — (필수) | SQLite: 파일 경로(적은 그대로 사용) 또는 `sqlite:` / `sqlite://` URL(경로를 퍼센트 디코딩하므로 `sqlite:///data/my%20store.db`는 `/data/my store.db`를 엽니다)이며, SQLite `file:` URI, URL 쿼리 옵션(`?...`), 인메모리 데이터베이스는 설정 로드 시 거부됩니다. PostgreSQL: `postgres://` URL. Redacting secret — 진단 출력에서 `[redacted]`로 표시됩니다([Secret 참조](#secret-참조) 참고) |
| `max_connections` | `4` | PostgreSQL 풀 크기이며 `1` 이상이어야 합니다. 항상 연결 하나만 쓰는 SQLite에서는 거부됩니다 |
| `password_env` | 미설정 | PostgreSQL 전용: 비밀번호를 담은 환경 변수 이름. URL에 비밀번호가 없을 때만 사용합니다(userinfo 또는 `?password=`). 필요한데 변수가 없거나 비어 있으면 시작이 실패합니다 |
| `allow_insecure_remote_tls` | `false` | `localhost`, 루프백 IP, unix 소켓이 아닌 PostgreSQL 호스트를 `sslmode=verify-full` 없이 허용합니다. 경고를 로그로 남깁니다 |
| `hold_stale_seconds` | `30` | heartbeat가 없는 채로 이 시간(초)이 지나면 인스턴스 hold가 stale이 되어 다음 프로세스가 가져갈 수 있습니다. `3` 이상이어야 하며, 보유 프로세스는 `hold_stale_seconds / 3`초마다 hold를 갱신합니다 |

**TLS 규칙.** 루프백이 아닌 PostgreSQL 호스트는 `allow_insecure_remote_tls = true`가 아니면 URL에 `sslmode=verify-full`이 있어야 하며, 없으면 설정 로드(와 `shunt check`)가 실패합니다. 이 규칙은 sqlx가 URL에서 파싱한 호스트와 `sslmode`를 기준으로 판정하므로 `?host=`나 `?hostaddr=`로 우회할 수 없습니다. TLS 클라이언트는 운영체제 저장소가 아니라 내장된 Mozilla 루트 인증서 집합으로 검증합니다. 사설 CA를 쓰려면 URL에 `sslrootcert=/path/ca.pem`을 추가하세요.

**SQLite 파일.** 파일이 없으면 부팅할 때 `0600` 권한으로 만들고(`-wal`, `-shm` 보조 파일도 같은 권한을 물려받습니다), 이미 있는 파일의 권한은 그대로 둡니다. shunt는 WAL 모드로 연결 하나를 엽니다.

**내구성.** 지출 한도와 게이트웨이 refresh token은 admin API 호출이나 token 응답이 반환되기 전에 동기적으로 기록합니다. 풀 쿼터는 write-behind 방식으로 15초마다, 그리고 정상 종료 시 한 번 더 기록하므로 비정상 종료 시 마지막 최대 15초의 쿼터를 잃을 수 있습니다. 쿼터는 업스트림 응답에서 다시 도출됩니다.

**한 번만 가져오기.** 첫 부팅에서 풀, 게이트웨이(`[server.gateway]` 설정 시), 지출(`[server.spend]` 설정 시) 스냅샷을 각 `state_path`(게이트웨이와 지출은 기본 경로 적용)에서 하위 시스템당 하나의 트랜잭션으로 저장소에 복사하고, 복사했다는 기록을 함께 남깁니다. 기록이 있는 하위 시스템은 이후 데이터를 지웠더라도 다시 가져오지 않으며, 나중에 생긴 스냅샷도 무시합니다. shunt는 스냅샷을 수정하지 않고, 가져온 스냅샷 옆에 `<state_path>.imported` 사이드카 파일을 만듭니다. 형식이 잘못되었거나 버전이 맞지 않는 스냅샷은 부팅을 실패시키며, 오류에 하위 시스템과 파일이 나오고 해당 하위 시스템은 아무것도 가져오지 않습니다. 저장소를 붙인 동안 `state_path`는 가져오기 원본으로만 쓰입니다.

**되돌리기.** 가져오기는 동기화가 아니라 복사입니다. 나중에 `[store]`를 제거하면 가져온 시점의 스냅샷에서 시작하므로, 그 뒤 저장소에서 폐기한 세션이 되살아나거나 변경한 지출 한도가 되돌아갈 수 있습니다. 가져온 스냅샷과 같은 파일을 읽는 저장소 없는 부팅은 이를 알리는 경고를 로그로 남기며, 그 부팅이 파일을 다시 쓰면 경고는 멈춥니다.

**저장소당 프로세스 하나.** 저장소에는 인스턴스 hold가 있습니다. 이미 hold가 살아 있는 저장소에 두 번째 `shunt run`을 실행하면 보유 프로세스(`{HOSTNAME}:{pid}`)와 마지막 갱신 후 경과 시간을 알리며 비정상 종료합니다. PostgreSQL에서는 열린 채 남은 트랜잭션(대개 클라이언트가 사라진 백엔드)이 hold 행을 잡고 있어 5초 안에 그 행의 잠금을 얻지 못한 두 번째 프로세스가 대신 lock timeout 오류로 종료합니다. `hold_stale_seconds` 동안 갱신되지 않은 hold는 가져가며 그 사실을 로그로 남기므로, 크래시 후에는 최대 그 시간 동안 재시작이 거부될 수 있습니다. 실행 중인 프로세스가 hold를 빼앗긴 것을 알게 되면 이후 저장소 쓰기를 거부하지만 프록시 요청은 계속 처리합니다. 정상 종료 시 hold를 반납합니다.

**저장소 쓰기가 실패할 때.** 프록시 경로는 저장소를 기다리지 않습니다. 쓰지 못한 admin 지출 한도 변경은 기존과 같은 Anthropic 형식의 `500`을 반환하고 아무것도 바뀌지 않습니다. 게이트웨이 `/oauth/token` 엔드포인트에서 token 발급(device grant)이나 refresh token 교체를 기록하지 못하면 `Cache-Control: no-store`와 함께 `503` `{"error":"temporarily_unavailable"}`를 반환하고 교체를 롤백하므로 클라이언트가 재시도하면 정상 동작합니다. grant가 이미 소비된 뒤 device-grant 발급이 실패하면 해당 사용자는 로그인을 다시 시작해야 합니다. 이미 교체된 token의 재사용(replay)은 기존처럼 `401` `invalid_grant`를 반환하고 해당 family는 폐기된 상태로 유지됩니다. 저장소가 이 폐기를 기록하지 못하면 다음 저장소 쓰기 성공 또는 다음 15초 flush에서 기록되며, 그 전에 프로세스가 크래시하면 유실됩니다. 실패한 쓰기마다 `shunt.store.write_failures` 카운터(`subsystem` = `pool`, `spend`, `gateway`)가 증가합니다.

**`shunt check`.** `[store]`가 있으면 [`shunt check`](/ko/reference/cli/#shunt-check)가 저장소를 읽기 전용으로 열어 스키마 버전을 보고합니다. 마이그레이션을 실행하거나, 데이터베이스를 수정하거나, 없는 SQLite 파일을 만들지 않습니다(WAL 모드 데이터베이스를 검사하는 동안 SQLite가 `-wal` / `-shm` 보조 파일을 만들거나 지울 수 있습니다).

**보안.** 저장소에는 refresh token의 해시(SHA-256, 원본 token은 저장하지 않음)와 각 token이 발급된 대상의 ID, 지출 감사 기록이 들어 있으므로 데이터베이스 접근과 백업을 제한하세요.

```toml
# SQLite (항상 사용 가능)
[store]
backend = "sqlite"
url = "/var/lib/shunt/shunt.db"

# PostgreSQL (store-postgres feature 필요)
# [store]
# backend = "postgres"
# url = "postgres://shunt@db.example.com:5432/shunt?sslmode=verify-full"
# password_env = "SHUNT_STORE_PASSWORD"
# max_connections = 4
```

## `[sentry]` (선택)

자체 Sentry 프로젝트로의 옵트인 오류 리포팅. `dsn`을 설정하지 않으면 꺼짐이며, `[otel]`과 독립적입니다. 게이트웨이 자체 진단을 보고합니다 — 치명적인 게이트웨이 시작/서빙 오류, 패닉, `error` 레벨 로그 이벤트(`warn`/`info`는 브레드크럼, 메시지만 포함) — 여기에 더해 `dsn`이 설정되어 있으면 업스트림 제공자가 실패 응답을 반환할 때마다 무조건 오류/경고 이벤트를 보냅니다: 5xx 응답은 `error`, 429/529(레이트 리밋/과부하)는 `warning`이며, 각각 `model`, `provider`, `upstream_status`만 태그로 붙습니다. 요청/응답 본문, 헤더, 자격증명은 절대 전송되지 않습니다. 메트릭과 트레이싱은 각각 별도의 추가 옵트인입니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `dsn` | — | Sentry 프로젝트 DSN. 비우면 비활성화, 잘못된 DSN은 시작 오류. Redacting secret — 진단 출력에서 `[redacted]`로 표시됨([Secret 참조](#secret-참조) 참고). |
| `environment` | — | 보고되는 이벤트에 붙는 선택적 environment 태그 |
| `metrics` | `false` | 사용량 메트릭도 전송 — OpenTelemetry 가이드에 설명된 gateway 메트릭 계열(집계값만) |
| `traces_sample_rate` | `0.0` | 성능 트레이스도 전송: 요청별 스팬이 Sentry 트랜잭션이 되며, `[0.0, 1.0]` 범위의 이 비율로 head 샘플링. `0.0`이면 스팬을 전혀 보내지 않음, 범위 밖은 시작 오류. |
| `include_session_id` | `false` | Sentry로 보내는 요청 스팬에 클라이언트 세션 id를 첨부 |

## `[otel]` (선택)

트레이스·메트릭·로그를 자체 컬렉터로 내보내는 옵트인 OpenTelemetry(OTLP/HTTP) 익스포트([상세](/ko/guides/opentelemetry/)). `endpoint`를 설정하지 않으면 꺼짐이며, Sentry와 독립적입니다.

| 키 | 기본값 | 의미 |
| :-- | :-- | :-- |
| `endpoint` | — | OTLP/HTTP base URL(예: `http://localhost:4318`); shunt가 `/v1/{traces,metrics,logs}`를 덧붙임. 비우면 비활성화, `http(s)`가 아닌 URL은 시작 오류. |
| `service_name` | `shunt` | `service.name` 리소스 속성(`OTEL_SERVICE_NAME`보다 우선) |
| `environment` | — | 선택: `deployment.environment.name` |
| `sample_ratio` | `1.0` | `[0.0, 1.0]` 범위의 head-based 트레이스 샘플링; 범위 밖이면 시작 오류 |
| `traces` | `true` | 요청별 `proxy_request` 스팬 내보내기 |
| `metrics` | `true` | OpenTelemetry 가이드에 설명된 gateway 메트릭 계열 내보내기 |
| `logs` | `true` | `tracing` 로그 이벤트 내보내기(stderr 로그는 영향 없음) |
| `include_session_id` | `false` | 요청 스팬에 클라이언트 세션 id 첨부 |

## `[otel.headers]` (선택)

모든 OTLP 요청에 붙는 추가 헤더(예: 호스팅 컬렉터 토큰). 표준 `OTEL_EXPORTER_OTLP_HEADERS` 아래로 병합됩니다. 각 헤더 값은 redacting secret 타입으로 진단 출력에서 `[redacted]`로 표시됩니다([Secret 참조](#secret-참조) 참고).

| 키 | 의미 |
| :-- | :-- |
| 임의 | 헤더 이름 → 값, 예: `authorization = "Bearer <token>"` |

## 라우팅 우선순위

위임된 턴에서는 일치하는 `[models.subagents]` 오버레이 → 일치하는 `[models.router]` 항목 → 일치하는 `[models.upstream_model]` 항목 → 정확한 `[[routes]]` 일치 → `[[route_prefixes]]` 프리픽스 일치 → `server.default_provider`.

오버레이가 가장 앞에 오며, 위임된 작업에만 적용됩니다. 오버레이가 붙은 id로 온 `Task` 자식
요청은 그 항목의 라우터나 맵을 참조하기 전에 오버레이의 타깃으로 전환되고, 부모 자신의 턴과
`compaction`·`auxiliary` 턴은 그 테이블이 없는 것처럼 항목을 해석합니다. 아래 사다리는 그런
턴과 오버레이가 없는 모든 id가 해석해 내려가는 경로입니다.

라우터가 그다음에 오는 이유는 `[[models]]` 항목 자체에서 일치하기 때문입니다. 라우터가
붙은 id로 온 요청은 라우터가 응답하며, 라우터는 티어를 고른 뒤 **그 타깃**을 나머지 사다리로
해석합니다. 따라서 `[[routes]]` 항목이 지정해야 하는 것은 라우터 id가 아니라 타깃입니다.
라우터 id를 지정한 정확 일치 항목은 조회되지 않으며 로드 시점에 경고가 남습니다.
`[[route_prefixes]]` 항목은 영향을 받지 않습니다. 라우터는 그 접두사에서 자신의 id 하나만
가져갈 뿐입니다.
