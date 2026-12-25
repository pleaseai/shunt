---
title: 配置参考
description: 每一个 shunt.toml 键 —— server、providers、routes、models。
---

关于文件位置、优先级以及带注释的示例,见 [配置](/zh-cn/guides/configuration/)。完整模板:[`shunt.toml.example`](https://github.com/pleaseai/shunt/blob/main/shunt.toml.example)。

## Secret 引用

配置文件中的字符串值可以写成 `${VAR}` 或 `${file:/绝对/路径}` 而不是字面量。`${VAR}` 会替换为环境变量 `VAR` 的值,可以嵌入更长的字符串中,例如 `"Bearer ${TOKEN}"`(若变量未定义,配置加载会失败)。`${file:/绝对/路径}` 会替换为该文件的内容(已 trim),路径必须是绝对路径,且引用必须是该字段的整个值 —— 不能嵌入更长的字符串中(若文件不可读、路径是相对路径,或引用嵌入在更长的字符串中,配置加载会失败)。`$${` 会转义为字面量 `${`。解析不是递归的 —— 解析出的值不会被再次扫描。此替换仅适用于配置文件,`SHUNT_*` 环境变量覆盖会按原样使用。它会在每次配置加载时重新执行,包括启动、`shunt check` 以及[热重载](https://github.com/pleaseai/shunt/blob/main/docs/config-reload.md)(SIGHUP 与文件监视),因此以 `${file:}` 引用的 secret 可以通过重写所引用的文件并触发一次重载来轮换,无需重启 shunt。但轮换后的值是否生效取决于该字段自身的重载行为:`[sentry]` 和 `[otel]` 只在启动时初始化一次,因此轮换这两个部分中的 secret 只会更新配置,需要重启才能生效。

`[sentry] dsn`、`[otel.headers]` 的值、`[server.gateway.telemetry] forward_to[].headers` 的值、`[server.gateway.session] jwt_secret`、`[server.auth.exchange] signing_secret`,以及 `[[server.admin.write_keys]]`、`[[server.admin.read_keys]]` 每一项的 `key` —— 这七个字段路径被标记为 redacting secret 类型,在诊断输出中显示为 `[redacted]`。前五个字段中写入字面量值的行为与之前完全相同;若其持有字面量值,shunt 会在每次加载配置时(启动时以及每次热重载时)记录一次仅列出相关字段路径(绝不包含值)的建议性警告,提示改用 `${VAR}` / `${file:...}`。两个管理员 key 数组是例外:在其中写入字面量会导致**配置加载失败**,而不是仅发出警告。

现有的 `tokens_env`、`jwt_secret_env`、`client_secret_env`、`api_key_env`、`users_env`、`token_env`、`tokens_file` 字段不受此变更影响,仍然指向一个环境变量(对 `tokens_file` 而言是文件路径)(`jwt_secret_env` 已单独被 [`session.jwt_secret`](#servergatewaysession可选) 取代,已弃用)。

## `[server]`

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `bind` | `127.0.0.1:3001` | shunt 监听的地址 |
| `default_provider` | `anthropic` | 面向任何无匹配路由的模型的提供方 |
| `shutdown_timeout_seconds` | `30` | 第一次 SIGTERM/SIGINT 后，活动 HTTP/SSE/WebSocket 工作排空并取消其余工作的秒数。必须为 `1`–`3600`；更改后需要重启 |
| `max_concurrent_requests` | `1024` | 入站并发请求上限，请求会一直计数到响应正文结束。超出上限的请求不会排队，而是立即以 `503` 和 `Retry-After: 1` 拒绝。`0` 表示禁用限制，`/` 和 `/health` 不受限制。更改此键后需要重启 |
| `sse_keepalive_seconds` | `30` | 注入 SSE `ping` 前的闲置秒数;`0` 禁用([详情](/zh-cn/guides/shared-gateway/#sse-keepalive-ping)) |

## HTTP 调优表

`[server.access_control]` 提供 `allow_cidrs = []`、`deny_cidrs = []` 和 `trust_forwarded_for = false`。deny 规则优先，并且也适用于 `/` 和 `/health`。非空 allow 列表会启用默认拒绝，但这两个健康检查路径只免除 allow 检查。仅在可信代理会覆盖客户端提供的转发头时才信任这些头。更改后需要重启。

此 `trust_forwarded_for` 设置与 `[server.gateway] trust_forwarded_for` 相互独立。access-control 设置决定 CIDR 允许/拒绝规则以及令牌交换失败限制（`[server.rate_limits.exchange_failure]`）所用的客户端地址，gateway 设置仅影响设备流速率限制器，对令牌交换没有影响。如果两个表面都在可信反向代理后运行，请同时启用这两个设置。只设置其中一个时，另一个表面仍会使用套接字对端地址。

`[server.limits]` 的 `max_request_bytes` 适用于 Anthropic Messages 和入站 Codex Responses 请求正文，默认为 `33554432`（32 MiB），超出时返回 `413`。其他网关、管理、遥测和分析路由仍使用各端点自身的正文限制。`max_request_header_bytes` 和 `max_url_length` 默认未设置，分别返回 `431` 和 `414`。头部大小是所有已解析头部名称长度与值长度之和。正文限制可热重载，头部和 URL 限制需要重启。

`[server.timeouts] upstream_ttfb_ms` 默认为 `120000`，设为 `0` 可禁用。它只限制等待推理上游 HTTP 响应头的时间，因此不会对响应正文和长时间 SSE 流施加总时限。尚未提交 SSE 响应的请求返回 `504 timeout_error`；已提交的流式请求会将超时显示为一条终端 SSE `error` 事件，携带相同的信封——超时永远不会推进链路。覆盖 Anthropic Messages、OpenAI Responses HTTP（包括 WebSocket 回退）、Gemini HTTP 和入站 Codex Responses 透传；不覆盖 Codex WebSocket、Cursor、Antigravity 或辅助 HTTP 请求。

`[server.rate_limits.device_authorization]` 默认为 `max = 30`、`window_seconds = 600`，`[server.rate_limits.device_verify]` 默认为 `max = 10`、`window_seconds = 600`。两个 per-IP 限制彼此独立；未配置 `[server.gateway]` 时不生效。更改后需要重启。

`POST /v1/oauth/token` 有两个可选的表，各自按字段与默认值合并（只设置 `max` 会保留默认窗口）。`max` 和 `window_seconds` 必须大于零，因此无法关闭限制。`[server.rate_limits.exchange]`（默认 `max = 60`、`window_seconds = 600`）限制每个已验证身份的成功交换次数。身份是匹配的 `[[server.auth.jwt]]` 条目提取出的值（identity claim），按条目分别计数：同一 issuer 的两个条目分别计数，同一地址的两个身份也分别计数。`[server.rate_limits.exchange_failure]`（默认 `max = 10`、`window_seconds = 600`）限制每个客户端地址的失败尝试：错误的 `Content-Type`、无法读取、过大或格式错误的请求体、字段类型错误或缺少 `assertion`、不支持的 `grant_type`，以及没有任何选择加入的条目能验证的 assertion（`400` 和 `401`）都计为失败。成功的交换、因无法获取 key set 而返回的 `503`、以及身份限制触发的 `429` 不计数。地址超过限制后，其请求会在读取请求体或验证任何 assertion 之前被拒绝，即使 assertion 有效也一样。无论是否配置 `[server.gateway]`，只要配置了 `[server.auth.exchange]`，这两个表就会生效。

超过任一限制时，端点返回 `429` 和 `{"error":"slow_down","error_description":"Too many requests. Wait before retrying."}`，`Retry-After` 为该键的窗口重置前的整数秒数，并带有 `Cache-Control: no-store`。两个限制的响应体相同，只有 `Retry-After` 可能不同。客户端地址是 TCP 对端；当 `[server.access_control] trust_forwarded_for` 为 `true` 时，取第一个 `X-Forwarded-For` 值，其次是 `X-Real-IP`（`[server.gateway] trust_forwarded_for` 不影响它；转发的 `ip:port` 按其 IP 作键）。失败在应答时计数，因此同一地址在达到限制时已在处理中的请求仍会完成，之后的请求被拒绝。计数器只保存在内存中，重启后丢失，每个限制器最多跟踪 4,096 个键并清理空闲键。容量已满时，新身份会被 `429` 拒绝；新地址仍可交换有效的 assertion，但其失败会以 `429` 应答且不被跟踪。被拒绝的键没有自己的窗口，因此因容量而拒绝时，`Retry-After` 为整个窗口长度。限制器在启动时创建，因此更改数值需要重启。错误表见[端点](/zh-cn/reference/endpoints/)。

## `[server.auth]`(可选)

存在此表即启用入站客户端 token 认证([详情](/zh-cn/guides/shared-gateway/)):

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `header` | `x-shunt-token` | 携带客户端 token 的头部 |
| `tokens_env` | `SHUNT_CLIENT_TOKENS` | 保存逗号分隔的 `name:token` 对的环境变量 |
| `jwt_header` | 未设置 | 入站 Codex 端点(及 Codex 形状的模型发现)额外从中读取 IdP JWT 的头部,对应 Codex `gateway_oauth` 的 `delivery.kind = "header"` |
| `jwt_cookie` | 未设置 | 入站 Codex 端点(及 Codex 形状的模型发现)额外从中读取 IdP JWT 的 cookie,对应 `delivery.kind = "cookie"` |

指定的环境变量必须包含至少一个凭据,例如 `SHUNT_CLIENT_TOKENS="alice:<token>,bob:<token>"`。若此表存在但该变量未设置、为空或格式错误,启动会安全失败(fail closed)。被门控的路由(映射的 `/v1/messages` 推理和 `GET /v1/models` 发现)接受 token 出现在配置的头部、`Authorization: Bearer` 或 `x-api-key` 中 —— 当多个槽位携带有效 token 时,专用头部优先。

`tokens_env` 自身的值也和其他配置文件字符串一样,可以写成 `${VAR}` / `${file:...}`(见 [Secret 引用](#secret-引用))——它仍然指向 shunt 用来读取 token 的环境变量。

未配置入站认证时(既没有此表,也没有 `[server.gateway]` 登录),注入凭据的路由会以 `403 permission_error` 拒绝跨源请求。若存在 `Sec-Fetch-Site`,则以它为准:仅 `same-origin` 和 `none` 会放行。因此,即使反向代理改写了 `Host`,同源浏览器请求仍可通过,跨源保护也不会放宽。若 `Sec-Fetch-Site` 缺失,shunt 会回退到比较 `Origin` 与 `Host`;此类代理必须保留 `Sec-Fetch-Site`。浏览器只向 HTTPS 或回环地址发送该标头,因此通过普通 `http://` 发往其他地址上 shunt 的请求始终使用这一比较。在这种部署中,如果代理改写了 `Host`,即使是同源请求也会被 `403` 拒绝;请将代理配置为转发原始 `Host`。未配置此表时,入站 Codex 路由也会以 OpenAI 格式的 `403 forbidden` 拒绝同类请求。不发送 `Origin` 的非浏览器客户端不受影响。配置了入站认证时不执行此检查;从其他源调用 shunt 的浏览器应用需要配置 `[server.auth]`。无论如何配置,shunt 在将请求转发到上游之前都会删除 `Origin`、`Referer` 和 `Sec-Fetch-*`。

### `[[server.auth.jwt]]`(可选)

一个表数组,增加第二种入站凭据:由外部 identity provider 签发的 JWT,shunt 用发行方的密钥集**验证**它。这条路径上 shunt 不签发自己的 token —— 没有登录流程、没有会话存储、没有签名 secret —— 除非你让某个条目选择加入[工作负载 token 交换](#serverauthexchange可选)。客户端的配置方式与静态 token 完全相同(base URL 加 bearer),因此不同于 `[server.gateway]` 登录,它不会让 Claude Code 进入 gateway provider 模式,也不会失去该模式禁用的客户端功能。参见[行为规范](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md)。

```toml
[server.auth]
tokens_env = "SHUNT_CLIENT_TOKENS"   # 配置了 JWT issuer 后即为可选

[[server.auth.jwt]]
issuer = "https://accounts.google.com"
audience = ["<专供 shunt 使用的 client id>"]
email_domains = ["example.com"]

# 工作负载身份:GitHub Actions 的 OIDC token 不带 email
[[server.auth.jwt]]
issuer = "https://token.actions.githubusercontent.com"
audience = ["https://shunt.example.com"]
require = { repository_owner_id = "1234567", repository_id = ["7654321"] }
identity_claim = "repository"
```

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `issuer` | 必填 | `iss` 精确匹配。必须使用 HTTPS,仅 `localhost` 和 `127.0.0.1` 允许 HTTP;可以带路径 |
| `audience` | 必填 | 接受的 `aud` 值,字符串或数组 |
| `email_domains` | `[]` | 不区分大小写的域名,与最后一个 `@` 之后的部分**精确**匹配,不是后缀匹配 |
| `allowed_emails` | `[]` | 不区分大小写的完整邮箱地址 |
| `require` | `{}` | 声明名 → 字符串或字符串数组的表。列出的每个声明都必须是顶层 JSON **字符串**,并与其某个值精确相等(区分大小写);不同声明之间为 AND。用于不带 `email` 的工作负载 issuer |
| `subject_prefix` | `[]` | 字符串或数组。设置后,`sub` 必须以其中之一开头(区分大小写)。前缀应止于分隔符,例如 `repo:pleaseai/`(`repo:pleaseai` 也会匹配 `pleaseai-evil`)。GitHub 的 `sub` 格式因仓库创建时间和管理员自定义而异,应优先对 ID 声明使用 `require` |
| `identity_claim` | `email` | 其字符串值(非空,不超过 256 字节)成为调用方身份的声明。条目没有 `email_domains`/`allowed_emails` 时必填。应选择 `repository` 这类长度受限的声明,而不是 `sub`。身份不带 issuer 前缀,与静态客户端名称或其他条目的身份值相同时,在用量和 spend 中会被视为同一调用方,因此应避免 `actor` 这类单纯的用户名声明 |
| `algorithms` | `["RS256"]` | 接受的签名算法,仅限非对称算法 |
| `authorized_parties` | `audience` | `azp` claim 存在时接受的值 |
| `clock_skew_seconds` | `0` | 应用于 `exp` 和 `nbf` 的容差 |
| `max_token_age_seconds` | `3600` | `exp - iat` 超过该值时拒绝 |
| `jwks_url` | discovery | 为不提供 discovery 文档的 issuer 显式指定 JWKS 端点 |
| `exchange` | `false` | 让该条目选择加入[工作负载 token 交换](#serverauthexchange可选)。需要 `[server.auth.exchange]` |

每个条目都需要 `issuer`、`audience`,以及至少一条授权规则:`email_domains`/`allowed_emails` 值、指定了 `aud`、`iss` 以外声明的 `require` 表(这两者只是重复 shunt 已经做过的检查)或 `subject_prefix`。仅有 `audience` 不构成授权规则 —— 对某些 issuer 来说,调用方可以自行选择 audience(任何 GitHub 仓库都可以签发带有任意 `aud` 的 token)。没有邮箱规则的条目还必须设置 `identity_claim`。所有已配置的组(邮箱规则、`require`、`subject_prefix`)都必须通过。条目有邮箱规则、身份声明为 `email`,或 `require` 指定了 `email` 时,会强制 `email_verified = true`;其他条目不会读取 `email`。如果 `algorithms` 含有对称算法或未知值,或者 `issuer` 与 `[server.gateway]` 的 `public_url` 相同,启动同样会 fail closed:两个验证器读取同一个 bearer 槽位,issuer 相同会让 token 的归属取决于求值顺序。

只要存在至少一个条目,`tokens_env` 就可以解析为空 —— 完全通过 IdP 认证的部署没有静态 token 需要设置。既没有可解析的 token 列表也没有条目时,`[server.auth]` 仍然启动失败。

JWT 通过 `Authorization: Bearer` 接受,这正是 Claude Code 已经发送 `ANTHROPIC_AUTH_TOKEN` 的槽位。仅在入站 Codex 端点和 Codex 形状的模型发现上,还可通过下文可选的 `jwt_header` 和 `jwt_cookie` 槽位接受;配置的 `header` 和 `x-api-key` 从不读取 JWT。在受控路由上先检查静态 token,该路由接受时再检查 gateway JWT,然后按 `iss` 检查 JWT 条目。验证会从 config 固定算法(token header 里的 `alg` 永远不参与选择)、要求 `kid`,并检查 `exp`/`nbf`、`aud`、`azp`、`exp - iat`、已配置的 `require`/`subject_prefix` 运算符,邮箱允许列表,以及(条目读取 `email` 时)`email_verified = true`。验证通过的身份声明(默认是邮箱)成为日志和用量归属中的调用方身份;超过 256 字节的值会被拒绝,而不是截断。受控路由就是 `[server.auth]` 已经保护的那些路由:注入凭据的 `/v1/messages` 和 `/v1/messages/count_tokens`、`GET /v1/models`、`GET /usage`、`GET /api/oauth/usage`(仅在非 loopback 监听时),以及入站 Codex 端点(HTTP、WebSocket 和 analytics)。

key set 按 issuer 在首次使用时惰性拉取,因此 IdP 不可达不会阻塞启动。缓存的 key set 最多信任 5 分钟,之后由下一个请求尝试重新拉取(受 60 秒重新拉取下限约束);拉取成功会整体替换 key set,因此 issuer 撤下的密钥大约 5 分钟内就不再参与验证。拉取失败时会继续使用已过期的 key set,以免 IdP 故障变成全面故障;discovery 本身失败时则改为尝试上次发现的 `jwks_uri`。只有条目的 `issuer` 和 `jwks_url` 都未变化时,config reload 才会保留已缓存的密钥。未知的 `kid` 在每个 key set 的 60 秒窗口内最多触发一次重新拉取。没有任何条目能验证的 token 返回 `401`;没有任何条目验证通过、且与 token 的 issuer 匹配的条目中存在既无缓存 key set 又拉取失败的条目时,返回 **`503`**,这样 IdP 故障就不会被报告成凭据错误。

shunt 不保存吊销状态,所以有效的 token 会一直可用到过期:限制这一范围的是 `max_token_age_seconds`,issuer 应当签发分钟级寿命的 token。从允许列表中移除域名或地址会在下一次请求时生效。

### `[server.auth.exchange]`(可选)

让工作负载把已验证的 JWT 换成 shunt 自己签名的短期 token,这样无法在整个运行期间持有新 IdP token 的客户端(例如 AWF sidecar 之后的 GitHub Agentic Workflows)也能持续调用网关。它新增 `POST /v1/oauth/token`,只是延长 shunt 已经信任的身份的有效期,不会授权直接使用同一 JWT 时不会被授权的调用方。默认不配置,此时该路由返回 `404`。参见[行为规范](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md)和 [GitHub Actions 指南](/zh-cn/guides/github-actions-oidc/#github-agentic-workflows-gh-aw)。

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

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `signing_secret` | 必填 | 至少 32 字节的 HS256 签名 secret。一个字符串,或用于轮换的数组:第一项签名,所有项都验证。`Secret` 类型字段,语法与 [`[server.gateway.session] jwt_secret`](#servergatewaysession可选) 相同 |
| `max_ttl_seconds` | `3600` | 签发 token 的有效期,也是端点报告的 `expires_in`。必须大于零。与 assertion 自身的有效期无关。请保持较短:它限定了 token 比其背后的身份多存活的时间。但用于 gh-aw 时请明显大于 300 秒:等于或低于该值时,AWF sidecar 每拿到 token 就会立即重新交换 |

端点只尝试 `exchange = true` 的 `[[server.auth.jwt]]` 条目,assertion 由该条目验证,方式与把同一 JWT 作为 `Authorization: Bearer` 发送时完全相同。启动和 `shunt check` 在以下情况失败:没有此表却设置了 `exchange = true`(消息指出该条目)、此表存在但没有条目选择加入、`signing_secret` 列表为空、secret 不足 32 字节(消息指出其索引)、`max_ttl_seconds = 0`、secret 与 `[server.gateway]` 会话签名 secret 相同(两类 token 不得共用 secret)、条目的 `issuer` 为 `urn:shunt:workload-exchange`(保留)。

路由仅在启动时存在此表才会注册,因此添加它需要重启;重载时移除该表会使路由返回 `404`。其余内容均可热重载。

签发的 token 只在 `Authorization: Bearer` 中被接受,适用于每个接受 `[[server.auth.jwt]]` JWT 的路由(`/v1/messages`、`count_tokens`、模型发现、`GET /usage`、`GET /api/oauth/usage` 以及入站 Codex 端点),并作为与直接使用 JWT 相同的身份、用量和 spend 主体处理。它不会从 `x-api-key`、`[server.auth]` 的 `header`、`jwt_header` 或 `jwt_cookie` 读取,也不能认证管理界面、spend Admin API 或遥测接收。两者同时出现时静态 token 优先。shunt 无论签发的 token 处于什么状态,都不会把它转发到上游。

签发的 token 绑定到验证 assertion 的那个条目:它携带该条目 `issuer`、`audience`、`algorithms`、`authorized_parties`、`email_domains`、`allowed_emails`、`require`、`subject_prefix` 和 `identity_claim` 的指纹(不含 `jwks_url`、`clock_skew_seconds`、`max_token_age_seconds`)。移除该条目、清除 `exchange = true`、修改其中任何一条规则,或去掉所有能验证它的签名 secret,都会让已签发的 token 在下一次热重载时被拒绝。如果它是唯一选择加入的条目,请在同一次修改中同时移除 `[server.auth.exchange]`:没有条目选择加入的表无法通过验证,重载会保留之前的配置。因此修改规则会使正在运行的 GitHub Agentic Workflows 中断,直到 AWF sidecar 下一次定时刷新。没有按 token 的撤销。该端点按已验证身份和失败的客户端地址限流(见上文 HTTP 调优表)。

### Codex gateway OAuth:`jwt_header` 与 `jwt_cookie`

Codex CLI 原生的 `gateway_oauth` 保留 `Authorization`,把身份提供商(IdP)的访问令牌放在 cookie 或自定义头部中传递。两个可选的 `[server.auth]` 键告诉 shunt 从哪里读取,令牌由与 bearer JWT 相同的 `[[server.auth.jwt]]` 条目验证。包含 Microsoft Entra ID 示例的完整配置见 [Codex CLI 连接指南](/zh-cn/guides/connect-codex-cli/)。

```toml
[server.auth]
jwt_cookie = "auth-openid"        # Codex: delivery = { kind = "cookie", name = "auth-openid" }
# jwt_header = "X-Gateway-Token"  # Codex: delivery = { kind = "header", name = "X-Gateway-Token", scheme = "Bearer" }
```

- **校验。** 启动时会拒绝:没有 `[[server.auth.jwt]]` 条目却设置了任一键、空值、无效的头部名称,以及等于 `authorization`、`x-api-key`、`cookie`、`x-shunt-token`、`x-shunt-admin-token`、`x-shunt-inbound-client`、shunt 在 Codex 端点上读取或改写的头部(`session-id`, `x-claude-code-session-id`, `content-type`, `content-length`, `content-encoding`, `transfer-encoding`, `host`, `origin`, `upgrade`, `connection`, `openai-beta`, `sec-websocket-*`)、Codex CLI 发送或 shunt 在该处合成的头部(`originator`, `x-codex-routing-hint`, `thread-id`, `x-client-request-id`, `x-codex-window-id`)、`[server.auth]` 的 `header` 或 `[server.admin]` 的 `header` 的头部名称。cookie 名称必须是 RFC 6265 的 token,且不能是管理仪表板的 `shunt_admin_session`。两个键都支持 hot-reload。
- **范围。** 只有入站 Codex 端点读取它们:Responses 路由(`/v1/responses`、`/backend-api/codex/responses`、`/responses` 上的 HTTP 与 WebSocket)、`/alpha/search`、analytics sink,以及 Codex 形状的模型发现响应(`GET /models`、`GET /backend-api/codex/models`,以及启用 `[server.codex_endpoint]` 且请求带 `client_version` 查询字段时的 `GET /v1/models`)。发现仍接受此前接受的所有凭据,并仍返回空的 Codex 目录 `{"models":[]}`。`/v1/messages`、`/usage` 和 Anthropic 形状的 `/v1/models`(无 `client_version` 或未启用 Codex 端点)仍只接受 `Authorization: Bearer` 中的 JWT。
- **槽位顺序。** 静态 token、`Authorization: Bearer` JWT、`jwt_header`(原始 JWT 或 `Bearer <jwt>`,scheme 大小写不限)、`jwt_cookie`。第一个验证成功的槽位生效,因此 `Authorization` 中的 ChatGPT token 会落到 cookie 上。只有扫描到某个槽位时才会检查它;配置的头部或 cookie 名称出现多次时,除非更早的槽位已经完成认证,否则请求被拒绝。凭据缺失或无效返回 `401`,issuer 的密钥无法获取返回 `503`,在此端点上两者都使用 OpenAI 错误格式。
- **Origin 规则。** 仅当请求没有 `Origin` 头部,或恰好有一个与请求的 scheme、`Host` 和有效端口都匹配的 `Origin` 时,才会使用 cookie。scheme 取第一个 `X-Forwarded-Proto` 值(`http` 或 `https`),没有时为 `http`,因为 shunt 本身以明文 HTTP 监听;位于终止 TLS 的代理之后时,请让代理发送 `X-Forwarded-Proto`。跨源(包括 scheme 不同)、`null`、无法解析或重复的 `Origin`,以及出现在没有 `Host` 或 `X-Forwarded-Proto` 无法识别的请求上的 `Origin`会禁用 cookie 槽位,头部槽位不受影响。浏览器会为网关域名附带它持有的 cookie,所以不要让 `jwt_cookie` 指向这类 cookie,例如 shunt 前面 SSO 代理的 cookie(Cloudflare Access 的 `CF_Authorization`)。
- **转发。** 配置的头部和所有 `cookie` 头部在发往上游之前都会被移除,账户池和被路由的提供商均如此。
- **WebSocket。** 握手时的凭据在每一轮都会重新验证,所以 IdP 令牌过期后,下一轮会以 `401` 错误帧失败,Codex 随后用刷新后的令牌重新连接。
- **大小。** Entra 访问令牌较大。若设置了 `[server.limits]` 的 `max_request_header_bytes`,它会计入该上限;反向代理通常把单个 cookie 限制在约 4 KB。任何一项成为问题时,请改用头部传递。

## `[server.admin]`(可选)

存在此表即启用管理 Web 界面,用于浏览器账户预配与账户池健康状况([详情](/zh-cn/guides/admin-remote-provisioning/))。此表不存在时,任何 `/admin*` 路由都不会注册。同一凭据也用于认证 [`[server.spend]`](#serverspend可选) 的 spend-limit API。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `header` | `x-shunt-admin-token` | API/curl 调用中携带管理员凭据的头部。在管理路由和 spend-limit 路由上,`x-api-key` 也同样被接受 |
| `tokens_env` | `SHUNT_ADMIN_TOKENS` | 保存逗号分隔的 `name:token` 对的环境变量。它们属于 **write** 层级 |
| `tokens_file` | _(未设置)_ | 保存 `name:token` 对的文件路径(每行一个,或逗号分隔),在 `tokens_env` 未设置或为空时使用。它同样属于 **write** 层级 |
| `session_ttl_secs` | `3600` | 登录后浏览器会话的生命周期,单位秒 |
| `pending_ttl_secs` | `600` | 允许完成一个已开始的预配流程的时间,单位秒 |
| `hide_observed` | `false` | 为 `true` 时,shunt 完全不读取主机上的 CLI/应用登录。`GET /admin/api/observed` 仍需管理员认证,但返回空列表,仪表盘的 **Accounts and usage** 表只列出托管的池账户。配置热重载时生效;已打开的仪表盘在刷新页面后跟随新值 |

管理员 token 既可以来自环境变量,也可以来自文件。指定的环境变量必须包含至少一个凭据,例如 `SHUNT_ADMIN_TOKENS="ops:<token>"`。或者把 `tokens_file` 设为一个路径(`~` 会被展开)并把这些对放进该文件 —— 这正是 `shunt dashboard setup` 写入 `~/.shunt/admin-token` 的文件,这样启动环境里就不必存放任何密钥。两者都设置时,非空的 `tokens_env` 优先。若此表存在但三个凭据来源(`tokens_env`/`tokens_file`、`write_keys`、`read_keys`)**全部**未设置、为空或格式错误,启动会安全失败(fail closed)。仅使用 key 数组、不设置 `tokens_env` 的部署可以正常启动。

管理员凭据与 `[server.auth]` 下配置的客户端 token 是相互独立的凭据;不要在两个界面上复用同一个凭据。管理员凭据只认证 `/admin*` 与 spend-limit 路由,绝不认证推理路由 —— 在那里 `x-api-key` 是调用方自己的 Anthropic 凭据槽位。此外,这些路由在某个槽位接受的值,会在发起上游请求前从同一槽位中剥离,因此管理员凭据不会被转发给 provider。

和 `[server.auth]` 的 `tokens_env` 一样,这个 `tokens_env` 与 `tokens_file` 的值也可以写成 `${VAR}` / `${file:...}`(见 [Secret 引用](#secret-引用))。

### `[[server.admin.write_keys]]` / `[[server.admin.read_keys]]`(可选)

两个 key 数组,每一项都是 `{ id, key }` 表。`id` 可以安全地写入日志,spend-limit 审计记录会以 `admin-key:<id>` 记录它;`tokens_env`/`tokens_file` 对则记录为 `admin-token:<name>`。

```toml
[[server.admin.write_keys]]
id = "terraform"
key = "${SHUNT_ADMIN_KEY_TERRAFORM}"

[[server.admin.read_keys]]
id = "reporting"
key = "${file:/run/secrets/shunt-reporting-key}"
```

| 数组 | 访问级别 | 含义 |
| :-- | :-- | :-- |
| `write_keys` | `write` | 完全访问权限。`write` 蕴含 `read`,与 `tokens_env`/`tokens_file` 同级 |
| `read_keys` | `read` | 可以通过管理界面与 spend-limit API 的所有 `GET`;所有修改操作都会以 `403 permission_error` 拒绝。它可以以只读会话登录仪表盘:`POST /admin/login` 会接受它,会话记录 `read` 级别,而通过该 Cookie 发出的所有修改操作仍然会被 `403` 拒绝 |

凭据的权限是它匹配到的所有集合中的**最大值**,因此扫描集合的顺序不会改变权限。每个 `id` 不得为空,每个 key 至少 32 个字符;id 与 key 值都必须在三个凭据集合(`tokens_env`/`tokens_file`、`write_keys`、`read_keys`)范围内唯一,发生冲突时只报告冲突的 id,不会记录 key 值。短于 32 个字符的旧 `tokens_env` token 早于该规则存在,因此只发出警告而不会失败。

每个 `key` 都是 redacting secret(见 [Secret 引用](#secret-引用)),也是唯一一个写成字面量会导致**配置加载失败**而非仅警告的字段。请用 `${VAR}`、`${file:/绝对/路径}` 或 `SHUNT_*` 环境变量覆盖来提供它。

## `[server.spend]`(可选)

存在此表即注册 `/v1/organizations/spend_limits` 下的 spend-limit Admin API,并对 `/v1/messages` 和[入站 Codex 端点](#servercodex_endpoint可选)启用支出计量与限制实施。它是**只含策略**的顶层小节,不持有任何 key 材料:这些路由使用 [`[server.admin]`](#serveradmin可选) 凭据认证,因此启用 spend limit 不需要 gateway 登录界面。只有 `[server.spend]` 而没有 `[server.admin]` 会导致配置校验失败。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `blocked_message` | 未设置 | 以破折号追加在 `429` 拒绝消息(`spend limit reached`、`spend limit unavailable`)之后 |
| `audit_retention_days` | `365` | 用于后续的审计记录保留清理 |
| `spend_retention_months` | `13` | counters 文件中保留的计量器计数的日历月数;仍未结束的窗口不会被清理 |
| `identity_retention_days` | `90` | 用于后续的身份保留清理 |
| `group_limit_mode` | `min` | `min` 或 `max`;用于后续的组限制解析 |
| `state_path` | `~/.shunt/gateway-spend.json` | 保存限制与审计记录的带版本 JSON 文件;`""` 表示仅内存。设置 [`[store]`](#store可选) 后,它只作为限制与审计记录的导入来源。无论是否设置 `[store]`,计量器的计数都保存在同级文件 `<stem>.counters.json`(默认 `~/.shunt/gateway-spend.counters.json`),每 10 秒及关闭时刷写 |

请通过配置的 `[server.admin] header` 或 `x-api-key` 发送管理员凭据;`read_keys` 凭据只能使用 `GET`。每次修改都会通过私有临时文件原子替换状态文件。无法解析 home 目录时,默认仅使用内存。限额执行与支出计量读取的是当前配置,因此重载时删除该表会立即停止它们,添加该表会立即启动它们。spend-limit Admin API 路由与持久化在启动时固定:增删该表不会注册或移除路由,修改状态路径也不会迁移存储;在重启之前,两种情况下重载都只会记录警告。

### `[server.spend.pricing]`(可选)

定义一次请求的成本。省略该表表示使用内置标价并以 multiplier 1 计算。计量器会用该表、按实际响应请求的上游模型为每个被计量的 `/v1/messages` 响应和每个已完成的入站 Codex 回合计价;无法定价的模型按每百万 token 输入 / 输出 / 缓存读取 / 缓存写入 `$5 / $25 / $0.50 / $6.25`(再乘以 `multiplier`)计费,对前 256 个不同的模型 id 各记录一次警告,之后只记录一次"不再报告更多 id"的警告。

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `multiplier` | `1` | 对解析出的所有费率生效,无论标价还是 override。用于表示折扣,最小 `0.000001`,最大 `1` |

每个 `[[server.spend.pricing.overrides]]` 行为某个 upstream 上的某个模型替换标价:

| 键 | 必填 | 含义 |
| :-- | :-- | :-- |
| `upstream` | 是 | 必须是已配置的 upstream 名称,或某个 [`[decision_models]`](#decision_modelsname可选) 条目的名称 |
| `model` | 是 | 客户端或 upstream 模型 id,匹配时不区分大小写 |
| `input`、`output`、`cache_read`、`cache_write` | 是 | 每百万 token 的 USD,各自最小 `0.001`,最大 `18,446,744,073` |

费率以每 token 的整数 femto-USD(1e-15 USD)存储。这两个下限的乘积恰好是每 token 1 femto-USD,即计量器能表示的最小非零费率,因此任何被接受的费率与 multiplier 组合的计价都不低于每 token 1 femto-USD。低于下限的值会被拒绝,因为当另一项也足够小时,乘积会向下取整为 `0`,看起来像有效折扣,实际却把请求计价为 0。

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

超出范围的 multiplier、缺失或超出范围的费率、空的 `upstream`、既不指向已配置 upstream、也不指向任何 `[decision_models]` 条目的 `upstream`,以及在同一个 upstream 上为同一模型配置的两行,都会导致启动时校验失败。两行冲突的判定依据是指向同一个模型,而非字符串相同:`claude-sonnet-4-6` 与 `claude-sonnet-4-6-20260217` 是同一个模型。若 `model` 既不是内置模型,也不是**在该行自己的 `upstream` 上**任何 `[[models]]`、`[[routes]]`、`[[route_prefixes]]` 条目能够请求的模型,则只记录警告。该检查按 upstream 进行,并涵盖前缀路由,且与路由不同,按大小写不敏感匹配前缀(但路由采用第一个匹配,因此被前面路由到别处、且以大小写完全一致的方式作为其前缀的条目所遮蔽的前缀不计入)——行与请求模型按大小写不敏感匹配,因此只要该模型的任一拼写能路由到该 upstream,该行就是可达的,而拼写由客户端决定:仅作为其他 upstream 的 `upstream_model` 映射的模型仍会告警,而由该行 upstream 上的 `[[route_prefixes]]` 条目提供的模型则不会。`[models.router]` 的 id 可在其 target 与 judge 解析到的 upstream 上请求(judge 调用同样按路由器 id 计价),而 `noop` 路由器自身不调用任何 upstream;同一条目上的 `[models.subagents]` 覆盖层的调用同样按父 id 计价,因此还会加入其 target 与 judge 解析到的 upstream。该 id 在其他 upstream 上的行会告警。指向 `server.default_provider` 的行不会告警,因为路由会把所有未被 route 或 prefix 认领的模型都发往该 provider。指向入站 Codex 端点 provider 的行,以及指向 `[[server.codex_endpoint.routes]]` 条目 provider 且写明该 route 的模型或 upstream 模型的行,同样不会告警。内置价目表没有 GPT/Codex 的价格,因此在添加 override 行之前,Codex 端点的模型按未知模型费率计费。

模型 id 在匹配前会被规范化:Claude Code 的 `[1m]` 上下文窗口提示、Bedrock 区域前缀与 `anthropic.` 命名空间、Bedrock 的 `-v<major>:<minor>` 版本后缀、日期快照后缀(`-20260217`、`@20251101`),以及 OpenRouter / Vercel AI Gateway 形式——后者会去掉 `anthropic/` 命名空间并把点号版本改为连字符,因此 `anthropic/claude-opus-4.8` 按 `claude-opus-4-8` 计价;而 `~anthropic/claude-sonnet-latest` 这类浮动别名未指定版本,仍无法计价。

费率按 upstream 逐一匹配,从最具体的开始:匹配 upstream 模型 id 的 override,其次是匹配客户端模型 id 的 override,再次是以其他 id(日期快照、Bedrock id)指向同一内置模型的 override,然后是 upstream 模型的内置标价(不使用客户端模型的标价,因此把内置客户端 id 重映射到非 Anthropic 的 upstream 模型时不会按 Anthropic 费率计费),最后是无 — 该请求无法计价。服务端网页搜索按请求计费(`$0.01`)而非按 token,因此只有 multiplier 生效。所有金额均为 USD **估算值**,由上报的 token 数按公开标价计算得出,不会与账单精确到分。

#### 为决策调用定价

[决策模型](#decision_modelsname可选)以它自己的名字定价:`upstream` 填这个名字,`model` 填该
条目的 `model`(路由器的 id 也能匹配)。

```toml
[[server.spend.pricing.overrides]]
upstream = "decide"
model = "inception/mercury-decide:free"
input = 0.10
output = 0.40
cache_read = 0.10
cache_write = 0.10
```

没有对应的行时,内置价格表中的 `model` 按其标价计费,其他则按上文的未知模型费率计费。
未报告 `usage` 的响应按其大小估算计费,通常会少计。费用记到被裁决回合的调用方名下,即使
该回合由 passthrough 路由处理也是如此。只对 `2xx` 响应计费。如果没有任何路由器询问该模型,
或 `model` 与两个 id 都不匹配,决策模型的行会记录一条警告。

### `[server.spend.enforcement]`(可选)

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `fail_closed_on_error` | `false` | 当某个主体的计量器不可信时(有计数记录恢复失败,直到其窗口结束):`false` 转发请求并记录警告;`true` 对设有上限的主体以 `429` `spend limit unavailable` 拒绝(无上限的主体照常转发) |

限制实施作用于 `POST /v1/messages`(不含 `count_tokens`)。主体(principal)是静态 `[server.auth]` 令牌名、已验证的 JWT 身份(`identity_claim`,默认为邮箱)或 gateway 登录邮箱,并与 `user` 限制的 `user_id` 逐字匹配;注入凭据但没有身份的请求共用 `shunt:anonymous`,仅由 passthrough 或 `type = "noop"` 路由组成的链既不实施也不计量。每个 UTC 周期(日、周一起始的周、月)的上限依次取该主体的 `user` 行、`organization` 行(按人的默认值,而非共享池),都没有则不限。`amount: null` 的 `user` 行表示显式不限。检查是不做预留的事前检查,因此处理中的请求可能超出上限。达到上限的主体会收到带 `retry-after` 与 `x-should-retry: false` 的 `429 billing_error`(`spend limit reached (<period>; resets YYYY-MM-DD 00:00 UTC)`),对有上限的主体,计量请求(仅由 passthrough 或 `noop` 路由组成的链不计量,保留上游头部)在任何状态码下的响应都会移除上游的 `anthropic-ratelimit-*` 头部,而该主体自己的 `anthropic-ratelimit-unified-*` 头部只在 `2xx` 响应和两种支出上限拒绝中写入,即超出上限的 `429`,以及带有 `anthropic-ratelimit-unified-overage-disabled-reason: fetch_error` 的 fail-closed `429 spend limit unavailable`(其他错误和 fail-open 转发都没有)。`/audit`、审计与身份保留清理以及 group scope 尚未实现。完整行为见 [Gateway spend limits](https://github.com/pleaseai/shunt/blob/main/docs/gateway-spend-limits.md)(英文)。

入站 Codex 端点(`[server.codex_endpoint]`)按同一组上限和计数器检查并计量,因此一个上限同时约束主体在两个界面上的支出。每个回合在调用任何上游之前检查,HTTP 和 Responses WebSocket 均如此;主体是静态令牌名、已验证的 JWT 身份(`identity_claim`,默认为邮箱),或没有 `[server.auth]` 时的 `shunt:anonymous`。超限的回合收到 `429`,`error.type` 与 `error.code` 均为 `usage_limit_reached`,并带有 `resets_at`(纪元秒,取已达上限中最晚重置的一个)、`retry-after`、`x-should-retry: false`,且当 `blocked_message` 为纯 ASCII 时通过 `x-codex-promo-message` 一并给出。`fail_closed_on_error` 会以相同的 type 拒绝有上限的主体,且不带 `resets_at` 和 `retry-after`。已完成的回合按 Responses 的 `usage` 计费:缓存输入 token 按 `cache_read` 费率,其余输入按 `input` 费率,推理计入输出。未报告用量就结束的回合,按估算输入的下限加上已送达的输出计费。面向客户端的行为见[入站 Codex 端点](/zh-cn/guides/inbound-codex-endpoint/#支出限制)。

## `[server.gateway]`(可选)

存在此表即启用 Claude Code managed `forceLoginMethod: "gateway"` 使用的 [OAuth device-flow gateway 登录](/zh-cn/guides/gateway-login/)。此表不存在时,shunt 不会注册 `/.well-known/oauth-authorization-server`、`/oauth/device_authorization`、`/oauth/token`、`/device` 或 `/managed/settings`。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `public_url` | 必需 | 对外可达的 HTTPS origin,用作 JWT issuer 和 OAuth endpoint 基址;仅 loopback 允许 `http` |
| `jwt_secret_env` | `SHUNT_GATEWAY_JWT_SECRET` | 保存至少 32 bytes 的 HS256 signing secret 的 env 变量。**已弃用**,单独使用时仍完全受支持 —— 已被 [`session.jwt_secret`](#servergatewaysession可选) 取代 |
| `users_env` | `SHUNT_GATEWAY_USERS` | 保存逗号分隔的 `email:secret` approval user 的 env 变量 |
| `token_ttl_seconds` | `3600` | access token 生命周期,以 `expires_in` 返回。**已弃用**,单独使用时仍完全受支持 —— 已被 [`session.ttl_hours`](#servergatewaysession可选) 取代,但它仍是表达小于一小时生命周期的唯一方式 |
| `trust_forwarded_for` | `false` | 将 `X-Forwarded-For`/`X-Real-IP` 信任为 `/device` rate-limit identity;只能在会替换 client 所提供值的 trusted proxy 后启用 |
| `state_path` | `~/.shunt/gateway-sessions.json` | 跨重启保存 refresh session 的文件;token 以 SHA-256 哈希保存,并以仅所有者可访问的权限(Unix 上为 `0600`)原子写入。设为 `""` 表示仅内存 session(解析不到 home 目录时同样如此)。设置 [`[store]`](#store可选) 后,它只作为导入来源 |

如果 URL 不是不带路径等内容的 HTTPS origin(仅 loopback 允许 `http`)、TTL 为 0、secret 缺失或少于 32 bytes,或者 user list 为空或格式错误,启动会 fail closed。secret 可以包含 `:`,只有第一个 colon 用于分隔 email 与 secret。`jwt_secret_env` 和 `users_env` 的值也和其他配置文件字符串一样,可以写成 `${VAR}` / `${file:...}`(见 [Secret 引用](#secret-引用))。env-backed secret 和 user 的变更会在 config reload 时生效;由于 route tree 在 boot 时固定,添加或移除此表需要 restart。

同时设置一个已弃用的键和其对应的 `[server.gateway.session]` 替代键会导致启动失败,按键分别判断:`jwt_secret_env` 与 `session.jwt_secret` 同时设置是错误;`token_ttl_seconds` 与 `session.ttl_hours` 同时设置也是错误。跨这两组混用(例如同时设置 `session.jwt_secret` 和 `token_ttl_seconds`)则没有问题。只要已弃用的键被显式设置——无论是在配置文件中,还是通过 `SHUNT_*` 环境变量 override——shunt 就会记录一次弃用警告;只有当该键本身完全未被设置、使用默认值时才会保持沉默 —— 不设置 `jwt_secret_env`、只依赖 `SHUNT_GATEWAY_JWT_SECRET` env 变量来保存 secret 的配置仍然不会触发警告,因为该变量保存的是 secret 的值,而不是已弃用的键本身被设置。当某一对中只设置了一侧时,`session.*`(若存在)优先,其次是已弃用的键,最后才是默认值。

颁发的 bearer 会在所选 provider 注入 server-side credential 时认证 `/v1/models`、`/v1/messages` 和 `/v1/messages/count_tokens`。passthrough provider 仍保持 open。如果还存在 `[server.auth]`,任一 credential 都能授权访问。refresh session 默认会在重启后保留:boot 时会恢复 `state_path`(token 以哈希形式保存),因此用户可继续静默刷新。该文件不得被多个并发的 shunt 进程共享。`state_path = ""` 时 session 仅存于内存:config reload 会保留它们,但重启 shunt 会使其失效,access JWT 过期后用户需要重新登录。Device grant 和 rate-limit counter 始终只存于内存,登录过程中重启只会丢失该次尝试。过期的 grant 和空闲的 rate-limit identity 会被顺带清理;device grant 和 rate-limit identity 各自上限为 4,096 条。已使用的 refresh-token tombstone 每个 family 最多保留 64 条、保留 30 天;闲置 30 天的 active refresh token 会过期。

### `[server.gateway.session]`(可选)

对应上游 Claude apps gateway 的 `session:` 块:

```toml
[server.gateway.session]
jwt_secret = "${SHUNT_GATEWAY_JWT_SECRET}"
ttl_hours = 1
```

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `jwt_secret` | 存在此表时必需 | HS256 signing secret,至少需要 32 bytes 的熵(例如 `openssl rand -base64 32`)。可以是单个字符串,也可以是用于轮换的 array —— index 0 用于签发新 token,所有条目都参与验证 |
| `ttl_hours` | `1` | access token 生命周期,以小时为单位 |

`jwt_secret` 是一个 `Secret` 类型的字段:它的值和其他配置文件字符串一样支持 `${VAR}` / `${file:/绝对/路径}`(见 [Secret 引用](#secret-引用)),并在诊断输出中被 redact。要在不使旧会话失效的情况下轮换,把新 secret 加到 array 开头,等待 `ttl_hours` 让未过期的 access token 到期,再删除旧的那一项:

```toml
[server.gateway.session]
jwt_secret = ["new-secret-value", "old-secret-value"]
```

### `[[server.gateway.policies]]`(可选)

存在 `[server.gateway]` 即会注册经过认证的 `GET /managed/settings`;有序且非空的 policy list 为其提供 managed document。每条 policy 都有可选的 `[server.gateway.policies.match]` 和必需的 open-schema `[server.gateway.policies.cli]` object。省略 `match`、使用 `match = {}` 或不设置 `emails` 都表示 catch-all。显式空 `emails` list 或空白 entry 会导致启动错误。

所有 catch-all policy 按顺序 merge,然后在其上 merge 第一个 email 精确匹配(不区分大小写)的 policy(`match.emails` 各项与登录用户的 email 都会先转为小写再比较)。object 递归 merge;array 通常替换,但 key 包含 `deny` 的 array 会做无重复 union。已知 key 会在启动和 hot reload 时验证:`availableModels` 必须是仅包含 string 的 array;`env` 必须是仅包含 string、number 或 boolean scalar value 的 table。未知 key 保持 open-schema,但所有 value 都必须可用 JSON 表示;非有限 float 会被拒绝。

没有 `policies` 时 endpoint 返回 `404`。已配置 policy 但没有匹配的 user-specific 或 catch-all settings 时,若 telemetry 已启用则返回带有仅 telemetry `settings.env` 的 `200`,否则返回带有 `settings: {}` 的 `200`。response 包含 `uuid`、`checksum` 和保存 checksum 的 quoted `ETag`;匹配的 `If-None-Match` 返回 `304`。

解析后的 `cli.availableModels` 会应用于 gateway JWT request 的 `/v1/messages` 和 `/v1/messages/count_tokens`。比较前会从 top-level `model` 移除一个末尾 Claude Code context-window hint（`[1m]` 或 `[1M]`）;若剩余 model 不在 list 中,则返回 `400 invalid_request_error`。static `[server.auth]` credential 无法标识 gateway policy user,因此不受此限制。

### `[server.gateway.desktop_bootstrap]`(可选)

提供 `GET /user/bootstrap`，即 Claude Desktop 的 [bootstrap 登录](/zh-cn/guides/connect-claude-desktop/#bootstrap-登录设备码)在设备码登录之后获取配置所用的端点。没有此表时该路由返回 `404`。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `template` | 必填 | 顶层为对象的 JSON 文件路径。在配置加载和 `shunt check` 时必须存在且可解析；每次请求都会读取，因此修改无需重启即可生效。相对路径以 shunt 的工作目录（而非配置文件所在目录）为基准解析 |

只能是文件路径，不支持 URL。响应就是模板本身，只有字符串值中的 `${user.email}`、`${user.sub}`、`${user.name}` 会替换为已登录用户的值（未知的 `${...}` 标记和对象键保持原样）。没有 `[[server.gateway.policies]]`、某条 policy 的 `match.emails` 列出该用户，或存在 catch-all policy 时，该用户有权获取；其他用户收到 `403`。

```toml
[server.gateway.desktop_bootstrap]
template = "/etc/shunt/claude-desktop-bootstrap.json"
```

### `[server.gateway.telemetry]`(可选)

`forward_to` 是 destination array,每项具有必需的 base OTLP/HTTP `url`、可选的 string `headers` map,以及每个 signal 的 opt-in boolean(`metrics` 默认 `true`,`logs`/`traces` 默认 `false`)。至少 opt-in 一个 signal 的 list 会向 managed `settings.env` 注入 6 个值:`CLAUDE_CODE_ENABLE_TELEMETRY=1`、每个 `OTEL_METRICS_EXPORTER`/`OTEL_LOGS_EXPORTER`/`OTEL_TRACES_EXPORTER` 在有 destination opt-in 该 signal 时为 `otlp`,否则为 `none`、`OTEL_EXPORTER_OTLP_ENDPOINT=public_url`、`OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`。若没有任何 signal 被 opt-in,则不注入任何值。发生冲突时 policy env value 优先。同一 list 也驱动 inbound ingest(M-C,#189):只要存在 `[server.gateway]` 就会注册的 `POST /v1/{metrics,logs,traces}` route 接收客户端 export 的 OTLP payload,并将其 verbatim relay 到所有 opt-in 该 signal 的 destination;没有任何 destination opt-in 的 signal 会被接收后丢弃。`logs`/`traces` 默认关闭,因为 Claude Code 的 log record 和 span 可能携带 command line、prompt 和文件路径。`headers` 的每个值都是 redacting secret 类型,在诊断输出中显示为 `[redacted]`(见 [Secret 引用](#secret-引用))。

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

默认情况下,`/device` 忽略 forwarding header 并按 socket peer 做 rate limit。只有在 shunt 仅能通过会删除 client 所提供 forwarding header 并设置自身值的 trusted reverse proxy 访问时,才设置 `trust_forwarded_for = true`。不要在直接暴露的 gateway 上启用。

## `[server.codex_endpoint]`(可选)

此表启用入站 OpenAI Responses passthrough,让 **Codex CLI** 可以把 `base_url` 指向 shunt,并在 ChatGPT/Codex OAuth 账户池之间做 load balancing([详情](/zh-cn/guides/inbound-codex-endpoint/))。没有此表时,该路由不会注册。

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `provider` | `codex` | 处理所有未被任何 route 的 `model` 匹配的入站请求的 `[providers.<name>]` 表名。必须使用 `auth = "chatgpt_oauth"` |
| `routes` | `[]` | 可选的按模型路由(见下文) |

在 `/backend-api/codex/responses`、`/responses` 和 `/v1/responses` 上分别注册 `POST` 与 `GET`(WebSocket 升级),均由指定 provider 的账户池处理。存在 `[server.auth]` 时,与其他服务端凭证路由一样要求有效的客户端 token。没有 `[server.auth]` 时,端点会注入操作者的 Codex 凭证,却对任何能访问的人**开放**,因此在 loopback 之外的环境务必加以保护。与 `/v1/messages` 不同,请求不会转换为 Anthropic Messages 或反向转换,而是原样 relay 到上游。

### `[[server.codex_endpoint.routes]]`(可选)

每个条目把某一个模型送往另一个 Responses 兼容的上游,而不是上面固定的 `provider`。

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `model` | *(必填)* | Codex 客户端在 Responses 请求体中发送的公开模型 id。**精确匹配**且**区分大小写** — 没有前缀匹配、不剥离 `[1m]`、也不限制字符集,因此 `MiniMax-M3`、`openai/gpt-5.6-sol`、`~openai/gpt-latest` 这类厂商 slug 都按原样路由 |
| `provider` | *(必填)* | 提供该模型的 provider。必须是 `kind = "responses"`,且不能使用不携带凭证的 auth 模式(`passthrough` 或 `none`) |
| `upstream_model` | `model` | 发送给上游的模型 id。与 `model` 不同时,shunt 只改写请求体顶层的 `model`,其余字段保持不变 |

指向未知 provider、非 `responses` provider,或使用不携带凭证的 auth 模式(`passthrough` 或 `none`)的 provider 的 route 会在校验时被拒绝;重复的 `model` 或空字段同样被拒绝。route 从实时配置快照读取,因此新增、修改、删除会在**重新加载**时生效;只有开关 `[server.codex_endpoint]` 表本身才需要重启。路由到非 ChatGPT provider 的请求从全新组装的头部允许列表开始:只从客户端取得 `content-type`(缺省为 `application/json`)和 `accept`;shunt 再加入解析出的凭据、通过 flavor 门控的 `OpenAI-Beta`、`xai_oauth` route 的整套 Grok CLI identity 头部,以及当 `api_key` route 的 host 恰好是 `api.openai.com` 且解析出了非空 conversation id 时重新生成的 `session-id`、`thread-id`、`x-client-request-id`、`x-codex-window-id`。调用方发送的凭据、Codex identity、session 和 `x-codex-*` 头部仍会被剥离。xAI 和其他第三方 OpenAI 兼容 host 都不会收到亲和头部,API 密钥路径也不会生成 `accept: text/event-stream`。请求使用 identity 编码的请求体和单个凭证,没有故障转移。对于 `xai_oauth` route,当 xAI 账户池非空时,该凭证是池选择顺序中第一个能加载登录的账户(遵循 provider 的 `account`/`accounts` 范围、`priority`、`disabled` 以及管理员的运行时暂停);当 xAI 账户池为空时,它是旧的 `~/.shunt/xai-auth.json`。无法加载登录的账户会被冷却并跳过,但在上游失败的请求不会改用其他账户重发。
同一可选功能还会注册 `GET /models` 和 `GET /backend-api/codex/models`,它们在常规模型发现认证门之后返回有效的 Codex 回退形状 `{"models":[]}`。在共用的 `GET /v1/models` 上,如果存在 `client_version` 查询,它优先于类 Anthropic 的头部并选择 Codex 空形状。没有 `client_version` 时,现有 Anthropic 发现响应保持不变。shunt 不会伪造不完整的 Codex `ModelInfo` 行。

## `[server.usage]`(可选)

存在此表会注册面向客户端的 `GET /usage`,返回共享账户池配额状态的**净化聚合**视图,使非管理员客户端无需管理界面也能预判限流([端点详情](/zh-cn/reference/endpoints/))。没有此表时,该路由不会注册。

此表目前没有键,仅凭存在即启用。它**要求 [`[server.auth]`](#serverauth可选) 或 [`[server.gateway]`](#servergateway可选)**:端点通过客户端 token 或网关登录识别调用方,因此配置 `[server.usage]` 却两者都没有时启动会失败(`UsageEndpointRequiresAuth`),不会在未认证的情况下提供池遥测。

`GET /usage` 使用与 `/v1/messages` 相同的客户端 token(配置的头部、`x-api-key` 或 `Authorization: Bearer`),或以 `Authorization: Bearer` 发送的[网关登录](/zh-cn/guides/gateway-login/)访问 token(即 `shunt gateway claude` 会话发送的值)进行认证,并返回每个窗口的剩余余量(报告该窗口的未禁用账户的 `mean(clamp(cap - utilization, 0, 1))`,其中 `cap` 是该账户在该窗口上解析得到的 `max_utilization*` 硬上限,没有适用上限时为 `1.0`,即在上限将账户排除之前整个池的总容量中仍可使用的比例 —— 九个耗尽账户加一个无上限的全新账户读作 `0.1`,而处于 50% 上限之下、使用率为 44% 的账户只计 `0.06`;已被上限排除在该窗口请求之外的账户计为零,`5h` 或 `7d` 上限也会将其排除在 Fable 请求之外 —— 这是池级聚合值,不预测下一个请求是否会被放行)、这些账户报告的最早重置时间,以及 `ok`/`degraded`/`exhausted`/`capped` 状态。它不会暴露账户名称、数量、优先级、`disabled`、阈值或账户级数值。只有在没有任何未禁用账户报告某个窗口时,该窗口才是 `null`。Codex 响应中的 `x-codex-*` 头部和可选的 `wham/usage` 轮询会填充 5 小时和共享每周窗口。Codex 本身没有 Fable 范围(`7d_oi`)的信号,但混合提供方池中的其他提供方可以提供聚合 Fable 值。正的 `usage_refresh_seconds` 只轮询 imported 且可刷新的 `chatgpt_oauth` 账户;轮询默认关闭,获取或解析失败会保留既有状态。

响应在 `pool` 下给出池级聚合,并在 `providers` 下以配置的提供方名称(即 `[providers.<name>]` 中的 `<name>` 或 `[[upstreams]]` 条目的 `name`,而非账户身份)为键,为每个参与池化的提供方给出同样经过净化的聚合。将模型对应到该键是客户端的职责:[`GET /routes`](/zh-cn/reference/endpoints/) 只覆盖 `[[routes]]` 中明确列出的模型,没有端点公开 `[[models]].upstream_model`、`[[route_prefixes]]` 或 `server.default_provider` 的映射,而 `GET /v1/models` 条目不包含提供方字段。在混合池中,`pool` 报告的是把所有提供方账户混在一起的平均值,因此路由到某一提供方的客户端应从 `providers.<name>` 读取该提供方自身的余量和状态。认证模式不参与池化的提供方会被省略;没有 Fable 范围信号的提供方,其 `fable` 窗口即使在 `pool` 报告了值时也是 `null`。完整形态见[端点参考](/zh-cn/reference/endpoints/)。

## `[server.pool]`(可选)

迁移时,没有 `observed_at_status` 的聚合 `status` 会捕获已保存的 `reset_5h`、`reset_7d`、`reset_7d_oi` 中最早的重置作为不可变期限。若该重置已经过去,则在同一次 import 中同时删除已过期的重置、无时间戳的聚合 `status` 及其合成时间戳。超过合理七天范围的未来重置会保守地限制在启动时间加七天;没有重置时则从启动时间开始七天上限。已有 v2 时间戳不会根据重置重新解释,但正常 import 仍会规范化孤立元数据、使已过去的信号失效、将未来时间钳制到启动时间,并在必要时为仍存活且无时间戳的聚合补上启动时间。后续 reset-only 或 usage 更新不会延长期限,重写为 v3 并第二次恢复后结果仍保持等价。

面向账户池的配额感知负载均衡调优 —— Claude(Anthropic)([详情](/zh-cn/guides/anthropic-multi-account/#调优选择serverpool)),以及自 issue #195 起的 Codex/ChatGPT([详情](/zh-cn/guides/codex-multi-account/))。此表不存在时,选择逻辑使用单一的内置 `0.98` 阈值,与该表出现之前的行为完全一致。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `hard_threshold` | `0.98` | 每个配额窗口的安全兜底;达到或超过它的账户在可用账户中始终排在最后 |
| `default_threshold` | 未设置 | 任何没有更具体取值的窗口的软默认阈值 |
| `default_threshold_5h` | 未设置 | 5 小时窗口的软默认值 |
| `default_threshold_7d` | 未设置 | 共享周(`7d`)窗口的软默认值 |
| `default_threshold_fable` | 未设置 | 仅 fable 的周(`7d_oi`)窗口的软默认值 |
| `default_max_utilization` | 未设置 | 没有更具体取值的任何窗口的硬上限默认值;达到或超过它的账户会被移出选择 |
| `default_max_utilization_5h` | 未设置 | 5 小时窗口的硬上限默认值 |
| `default_max_utilization_7d` | 未设置 | 共享周(`7d`)窗口的硬上限默认值 |
| `default_max_utilization_fable` | 未设置 | 仅 fable 的周(`7d_oi`)窗口的硬上限默认值;只作用于 Fable 模型请求 |
| `burn_rate_avoidance` | `false` | 同时避开按预测会在窗口重置之前耗尽其软阈值的账户 |
| `sort_by_reset` | `false` | 按配额重置时间最早排序(升序;未知重置排最后)可用账户,而不是按燃烧速率余量排序。可在不编辑 `shunt.toml` 的情况下,通过管理仪表盘或 `PATCH /admin/api/pool` 在运行时切换 —— 参见[账户池控制](/zh-cn/guides/pool-account-controls/)。它只影响故障转移顺序和无会话流量的顺序,从不放置或迁移会话绑定 |
| `assignment` | `spread` | 新会话绑定到哪个账户的方式([会话绑定](/zh-cn/guides/anthropic-multi-account/#会话绑定))。`spread` 按会话在健康账户上的 rendezvous 哈希放置,忽略 `priority`。`soonest_weekly_reset` 先按 `priority`,再按起决定作用的周重置最早排序(未知重置排最后)放置。取值区分大小写,其他取值是配置错误 |
| `usage_refresh_seconds` | 禁用(`0`/未设置) | Claude `GET /api/oauth/usage`、Codex `GET /wham/usage`、Antigravity `POST :retrieveUserQuotaSummary` 和池中 xAI(Grok)账户的 `GET /billing` 的轮询间隔(秒);低于 60 的正值会向上取到 60 秒下限 |
| `state_path` | 未设置 | 用于持久化池中按账户配额状态和会话绑定的文件;重启时从最后观测到的使用率热启动,而非从空池开始,并让每个会话留在原账户上。未设置则禁用持久化(默认)。设置 [`[store]`](#store可选) 后,配额和绑定保存在存储中,此文件只作为导入来源 |
| `ramp_initial_concurrency` | 禁用(`0`/未设置) | 风暴控制:对刚开始承接流量的账户身份的初始并发准入额度。`0` 或未设置则禁用准入门控 |
| `reprobe_seconds` | 只要该表存在就是 `900`;`0` 则禁用 | 对陈旧的近配额 Codex/ChatGPT 账户进行机会性重新探测的间隔(秒);低于 60 的正值会向上取到 60 秒下限。`0` 禁用重新探测;若 `[server.pool]` 本身不存在,无论该值为何都禁用重新探测(#135 之前的行为)。非 WebSocket 的 outbound Responses 选择和可选的 inbound Codex HTTP 端点会保留重新探测;WebSocket 启用时的 outbound 选择会禁用重新探测 |

对每个窗口 `X`,生效的软阈值按账户 `threshold_X` → 账户 `threshold` → `default_threshold_X` → `default_threshold` → `hard_threshold` 的顺序解析,并以 `hard_threshold` 为上限。所有阈值都是 `[0.0, 1.0]` 范围内的使用率。真正参与选择阈值与 burn-rate 的两个家族是 Anthropic 与 Codex/ChatGPT:Anthropic 使用 `anthropic-ratelimit-unified-*` 头部,Codex/ChatGPT 使用 `x-codex-*` 的 5 小时/周窗口(Codex 没有 Fable 专用 `7d_oi`)。`usage_refresh_seconds` 也会通过 Code Assist 的 `retrieveUserQuotaSummary` RPC 轮询 imported `antigravity_oauth` 账户。Antigravity summary 返回两个共享配额池:**Gemini Models** 和 **Claude + GPT Models**;若账号方案提供相应窗口,每个池都有 5 小时和每周窗口。这些值仅在仪表盘展示,不参与池选择。

硬上限与软阈值是两回事。对每个窗口 `X`,生效的硬上限按账户 `max_utilization_X` → 账户 `max_utilization` → `default_max_utilization_X` → `default_max_utilization` → 无上限 解析。它不受 `hard_threshold` 钳制,账户上限在没有 `[server.pool]` 时同样生效;通过存储扫描得到的账户(没有 `[[providers.X.accounts]]` 条目)只获得池默认值。每个上限都是 `[0.0, 1.0]` 范围内的使用率,其他取值会使启动和 `shunt check` 失败。`threshold_*` 与 `hard_threshold` 只对账户重新排序,而在某个起作用的窗口里已观测到的使用率达到或超过其上限的账户会被移出选择。5 小时与共享周上限作用于每个请求;Fable 上限只作用于 Fable 模型请求,且只有在该账户的 `7d_oi` 使用率已被观测到之后才起作用。没有观测到使用率的窗口从不剔除账户。被剔除的账户在使用率降到上限以下后会自动重新可选:途径是窗口重置或过期、更低的观测值,或配置重载时调高上限。上限只阻止新的路由,并不是精确的预算,也不会为已分派的请求预留用量,因此进行中或并发的请求可能超出上限,超出量取决于它们实际消耗的量。当上限使池中没有可选账户时,shunt 返回网关自身生成的 HTTP `429` `rate_limit_error`("all selectable accounts for provider '…' are at their max_utilization cap for this request"),在已知最早可用时间时附带 `retry-after`。与上游 `429` 一样,它会推进 [`[[upstreams]]`](#upstreams有序故障转移) 故障转移链,因此后面的上游(可能是按量付费)会处理该请求;只有都无法处理时客户端才会看到这个 `429`。但对于已提交到 Codex/ChatGPT 池(已发送 HTTP `200`)的流式请求,若后面的上游都无法处理,客户端收到的是流内的终止 SSE `error` 事件,而不是 HTTP `429`,也没有 `retry-after` 头。在入站 Codex 端点上,同一错误以 OpenAI 错误形态返回。上限对 Claude OAuth 池(5h、7d、`7d_oi`)和 Codex/ChatGPT 池(5 小时与周窗口;Fable 的键在那里不起作用)有效。Kimi OAuth 池在 Kimi 上游报告使用率头时同样适用上限;目前尚未观测到其报告,因此实际上保持不起作用,未观测到的窗口从不剔除账户。Antigravity 的配额不计入上限。管理仪表板把达到上限的账户显示为 "Capped",仅 Fable 上限则显示 "Capped (Fable)",并把已配置的各上限标注在账户的使用量条和池表格中,`GET /admin/api/pool` 按账户报告解析后的 `max_utilization_5h`、`max_utilization_7d`、`max_utilization_fable`(为比例,该窗口没有生效上限时为 `null`);当没有可用账户且至少有一个已启用(非 `disabled`)且未暂停的账户达到上限时,`GET /usage` 报告池状态 `capped`。示例:在账户上设置 `max_utilization_fable = 0.5`,可让 Fable 最多只用该账户 Fable 周桶的约 50%,而 Opus 仍可继续使用它。

账户级键 `max_utilization`、`max_utilization_5h`、`max_utilization_7d`、`max_utilization_fable` 在每个 `[[providers.X.accounts]]` 条目上设置,详见英文参考页的 [accounts 表](/reference/configuration/#providersnameaccounts)。

正的 `usage_refresh_seconds` 会启动后台轮询器,分别读取 Claude 的官方 usage API、Codex/ChatGPT 的非官方 `wham/usage`、Antigravity 的非公开 `retrieveUserQuotaSummary` RPC,以及为池中可刷新的 xAI 账户(存储中的登录,以及带 `credentials` 文件的内联条目)读取的 Grok CLI 代理非公开 `billing` 端点;未设置或为 `0` 时禁用(默认)。只轮询 imported(可刷新)账户;长期 `claude setup-token` 与 `token_env` 凭据会被跳过。Claude 会对账每个报告窗口的用量、重置时刻和用量观测时间,status 的新鲜度仍来自响应头。Codex 会对账用量与观测时间,重置元数据来自响应,status 元数据仍来自头部;未来的已存重置会保留,已经过去的重置会在写入新用量前清除,wham 的 `reset_at` 不会被当作实际重置元数据。Antigravity 会通过现有 daily-host resolver 规范化生产主机写法,并只把 Gemini / Claude+GPT 的 grouped windows 写入仪表盘 quota-bucket 字段,不会写入通用的选择 quota state。xAI 会以同样仅供显示的方式写入池中每个账户的积分总量和各产品用量(例如 "Grok Build");无论提供方把推理请求发往哪个主机,都始终请求 Grok CLI 代理。非公开 schema 采用 fail-soft 解析;轮询间隔在启动时固定,配置重载不会启动、停止或重新调整轮询器。

`state_path` 会把池的配额状态(所有 provider 账户的按窗口使用率与各窗口自身的重置时刻,使用率和 status 的独立观测时间及捕获的 status 重置边界)写入磁盘。它还会把会话绑定作为可选的 `bindings` 数组写入同一个版本 3 文件。每个条目包含 provider、会话的 SHA-256 十六进制哈希(从不保存原始 ID)、所绑定的账户,以及向下取整到小时的 `last_used`。上一个版本会读取该文件并忽略这个数组;恢复时会丢弃已过期的绑定,以及账户已不在配置中的绑定。既不设置它、也不配置会自行持久化同一状态的 `[store]` 时,重启会从空池开始:每个账户在重启后首个响应之前都显示为未观测,这会禁用 burn-rate 规避,并使 `GET /usage` 在流量重新填充池之前返回空值。该文件是尽力而为的缓存,而非权威来源,未配置 `[store]` 时,文件缺失、陈旧或损坏绝不会导致启动失败。配置了 `[store]` 时,首次启动会导入该文件一次:文件缺失时跳过,之后才出现的文件也不会再导入;而无法读取、不是有效 JSON 或版本不受支持的文件会使启动停止。配额无论如何都会从上游响应重新导出,因此只会导致冷启动;会话绑定不会被重新导出,丢失后现有会话会被重新放置,可能落到其他账户上。写入使用私有 temp 文件(Unix 上为 `0600`)并将其原子重命名覆盖目标,且仅在配额或会话绑定发生变化时按后台定时器进行。写入失败时会在下一个 tick 重试。冷却不会被持久化(重启即失效),恢复的窗口中重置已过期的会在恢复时的 import 阶段、首次选择或 snapshot 之前丢弃。使用率在自身观测时间上限和该窗口的重置之间较早者到达时过期;仅上限经过时该窗口的未来重置仍可保留。按窗口 status 在自身观测时间上限和观测时捕获的 status 重置边界之间较早者到达时过期,捕获边界也会随 status 清除。版本2文件通过明确的迁移路径重写为版本3;版本3的无重置 status 在仅重置更新后仍保持无重置。带时间戳的聚合 status 在自身观测时间的 7 天上限和观测时收到的 `anthropic-ratelimit-unified-reset` 之间较早者到达时过期。路径在启动时固定;配置重载不会启动、停止或改变持久化路径。

正的 `ramp_initial_concurrency` 会在每个账户池上启用**风暴控制(storm control)**:一次故障转移切换之后,在途的并发请求本会全部同时落到刚选中的账户上。开启该门控后,刚开始承接流量的身份(全新、刚从冷却回来,或空闲 60 秒)最多准入所配置数量的并发请求;每次成功响应把额度翻倍(slow start),一次达到故障转移条件的失败会重启该 ramp,被拒绝的请求则顺延到选择顺序中的下一个账户。无论门控如何,最后一个候选始终会被尝试,因此门控只能推迟、而绝不会失败一个未门控的池本会服务的请求。这也意味着,若池中所有账户都解析到同一个上游身份,则该池实际上不受门控:唯一的候选同时也是最后一个候选,因此该设置仅在存在两个及以上不同账户身份时才生效。

`reprobe_seconds` 是在带外 usage 轮询器不可用或等待下一次轮询时,为 Codex/ChatGPT 池准备的安全网:当某个 rotation 代表账户属于 Codex/ChatGPT 家族、处于近配额、不在冷却中,且四个观测值中最新的一个早于该间隔时,每个间隔内会被提升到选择顺序的最前面并预留。5h、共享 7d、Fable 7d_oi 三个窗口分别取使用量观测与 status 观测的较新时间,第四个值取独立的 aggregate status 观测时间。仅用量轮询只更新用量新鲜度,不会更新各窗口的 status 新鲜度。admission 或凭据解析失败会取消预留,首次实际 HTTP 发送开始时才提交探测时间并增加 `shunt.pool.reprobes`;这样下一次实际请求就会刷新该账户的配额,避免账户一直被排除到遥远的未来周重置为止。仅 Codex/ChatGPT 账户符合条件。Claude 与 Kimi 在遇到通用 429 拒绝时采用更慢的冷却恢复(`PauseSame`,最长 5 分钟),机会性探测在那里有拖慢真实请求的风险,Claude 账户改由上面的 `usage_refresh_seconds` 负责。配置的轮询器只为 imported 且可刷新的 `chatgpt_oauth` 账户提供提前恢复;没有轮询器或账户不符合条件时,outbound 标记会在基于观测时间的窗口寿命上限到期时清除。与带外元数据轮询的 `usage_refresh_seconds` 不同,重新探测每次提升都要花费一次真实上游请求的流量成本。为提供方启用 WebSocket 传输时,outbound Responses 池不会创建预留并会抑制重新探测。可选的 inbound Codex HTTP 端点仍会探测,该提供方的 `shunt.pool.reprobes` 只统计 inbound 探测。

## `[[upstreams]]`（有序故障转移）

`[[upstreams]]` 是命名上游的有序数组。声明顺序就是全局故障转移顺序；模型的 `[models.upstream_model]` 映射选择哪些条目参与。映射中的书写顺序不影响路由。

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

此示例依次尝试 `anthropic-primary`、`kimi-overflow`、`codex-fallback`。模型映射中未列出的上游不会参与。

| 键 | 必需 | 含义 |
| :-- | :-- | :-- |
| `name` | 是 | 非空且唯一的上游名称。路由、模型映射、`server.default_provider`、指标和管理界面都使用它。 |
| `provider` | 未设置 `kind` + `base_url` 时 | 内置 preset。提供 `kind`、`base_url` 和默认 auth。显式字段覆盖 preset 值。 |
| `kind` | 无 preset 时 | `anthropic`、`responses`、`cursor`、`openai_chat`、`gemini`、`antigravity` 或 `antigravity_cli`。`openai_chat` 是有界的纯文本 Anthropic Messages → OpenAI Chat Completions 适配器，必须使用带 `api_key_env` 的 `auth = "api_key"`，不接受其他认证模式；工具转换尚未支持并会被拒绝。`openai_chat`、`gemini`、`antigravity`、`antigravity_cli` 这四者在下方 preset 表中没有条目。内置的 `[providers.gemini]`、`[providers.antigravity]`、`[providers.antigravity-cli]` 是另一套旧式机制，不是 preset，因此有序 upstream 必须显式设置 `kind`。CLI 的表名是带连字符的 `antigravity-cli`，而 `kind` 值是下划线形式的 `antigravity_cli`。 |
| `base_url` | 无 preset 时 | 上游 base URL。对于 `kind = "cursor"`，它仅用于登录/令牌刷新接口；推理使用固定的代理主机 `https://agentn.global.api5.cursor.sh`，且只能通过 `SHUNT_CURSOR_AGENT_BASE_URL` 覆盖。 |
| `auth` | 否 | auth mode 字符串或特定于 mode 的映射。默认采用 preset 的 auth；没有 preset 时为 `passthrough`。 |
| `effort`, `classifier_model`, `count_tokens`, `websocket`, `tool_search`, `request_compression`, `retry` | 否 | 与旧式 provider 相同的按上游设置。preset 不会覆盖 `count_tokens`。Cursor 上游的 `retry` 也会被标准化，但不适用于 Cursor 流式推理请求。 |

可用 preset 如下：

| Preset | Kind | Base URL | 默认 auth |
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
| `opencode` | `anthropic` | `https://opencode.ai/zen` | `api_key`, env `OPENCODE_API_KEY`, 头 `x_api_key` |
| `cheaperinference` | `anthropic` | `https://api.cheaperinference.com` | `api_key`, env `CHEAPER_INFERENCE_API_KEY` |
| `chatgpt-plan` | `responses` | `https://api.openai.com/v1` | `chatgpt_plan_oauth` |

`auth = "claude_oauth"` 这样的字符串是 `auth = { mode = "claude_oauth" }` 的简写。`api_key` 映射接受 `env`（除非 preset 已提供，否则必需）和 `header`。省略 `header` 时保持默认值（`bearer`，或 `opencode` preset 的 `x_api_key`）。`claude_oauth`、`chatgpt_oauth`、`kimi_oauth`、`xai_oauth` 与 `antigravity_oauth` 映射可用 `account = "name"` 或 `accounts = [...]` 缩小范围，但不能同时设置两者。`accounts` 接受存储条目名称字符串和完整账户表；显式的 `accounts = []` 会被拒绝，而省略两个范围字段则扫描整个存储。若 ChatGPT 存储为空，`chatgpt_oauth` 仍会回退到 `~/.codex/auth.json`；若 Antigravity 存储为空且未配置任何内容，`antigravity_oauth` 会回退到 `~/.shunt/antigravity-auth.json`；若 xAI 存储为空且未配置任何内容，`xai_oauth` 会回退到 `~/.shunt/xai-auth.json`。`passthrough`、`cursor_oauth` 映射只接受 `mode`；特定 mode 下的未知键会报错。

不要在配置文件中同时声明 `[[upstreams]]` 与 `[providers.*]`：文件层同时存在这两种声明形式时，启动会失败。无论采用哪种形式，环境变量都可按标准化后的上游/provider 名称通过 `SHUNT_PROVIDERS__<name>__<field>` 覆盖单个字段。有序的 `[[upstreams]]` 数组本身应在配置文件中声明，不要试图用单个环境变量合成整个数组。旧式 `[providers.<name>]` 仍受支持，并会标准化为按名称排序的隐式上游。由于这种形式没有声明故障转移顺序，模型映射只能有零个或一个条目；向模型映射添加多个条目前，请迁移到 `[[upstreams]]`。

### 故障转移行为

对于多条目的模型映射，shunt 从声明的上游序列中筛出映射内的名称来构建链。当上游状态为 `429`、`401`、`403`、`404`、任意 `5xx`，或者在收到上游响应头之前失败时，会前进到下一条目。auth 配置错误、适配器自身的校验或头部构建错误等不代表上游尝试的网关本地错误会立即返回，使错误配置不会被故障转移掩盖。返回 `2xx` 响应头之后不再故障转移，即使后续流式正文失败也是如此。Responses 适配器的流式路径会在收到上游字节之前提交响应。仅含 `Anthropic`/`Responses` 元素且不使用 WebSocket 传输的链路会在已提交的流内执行故障转移（头部前传输失败和推进状态会在合成开始发出之前重试下一条上游），而无法推进的路由（终止性非 2xx 或 Anthropic 类型胜者的非 SSE 成功正文）则会把失败显示为一条终端 SSE `error` 事件。胜者的终端帧已中继之后发生的流式正文失败则会静默结束流——该回合已经完成，追加的 error 事件会破坏已完成的响应。TTFB 超时永不推进：配置的超时是一个答案，会显示为终端的 `504 timeout_error` 事件。在这条已提交路径上，响应带 `content-type` 和 `x-gateway-model`，并且当请求由 `[models.router]` 条目路由，或由 `[models.subagents]` 覆盖层转向时，还带上路由器的两个头（`x-gateway-routed-model`/`x-gateway-route-source`）——它们在首次尝试之前就已决定，因此不依赖哪个上游胜出：取决于胜者的 `x-gateway-upstream` 和 `x-gateway-upstream-model` 会被省略——头部随提交一起发出时胜者尚不可知——而且即使胜者是 Anthropic 类型，上游响应头（请求 id、`anthropic-ratelimit-*` 配额元数据等）也不会到达客户端。`x-gateway-model` 会保留（它指向客户端请求的 id），请求指标按每次尝试记录其分类状态，流归属会在流得知胜者后跟随胜者。

链耗尽时，shunt 按 `429` → `401`/`403` → `404` → 其他 `5xx` 的优先级返回最佳的已中继失败。响应头之前的失败不会被记为最佳失败。若没有记住任何已中继响应，则返回消息为 `all upstreams failed (N attempted)` 的 `502 api_error`。

Anthropic 协议的上游在拒绝账户（而不是拒绝请求）时也会前进到下一条目（`kimi_oauth` 池会原样转发这些拒绝）。shunt 会读取 `400` 或 `402` 的正文，在 `400` 的消息以 `You have reached your specified API usage limits` 或 `You have reached your specified workspace API usage limits` 开头时、在 `400` 或 `402` 的消息以 `Your credit balance is too low to access the Anthropic API` 开头时，以及对 `error.type` 为 `billing_error` 的任何 `402`，都会前进。其他所有 `400` 和 `402` 仍是终止性的，原样到达客户端。拒绝过的非 `passthrough` 上游，在 `You will regain access on … UTC` 所示时间之前会被新请求跳过；消息没有给出时间则跳过 1 小时。`passthrough` 上游从不被跳过。链中所有上游都被跳过时，按配置的顺序尝试该链。跳过状态只保存在内存中，重启后清除。在 Claude OAuth 池中，拒绝会让该账户在同一时段内冷却，请求轮换到下一个账户。链因拒绝而耗尽时，除非记住了优先级更高的失败，否则客户端会原样收到该上游的状态和正文;但在响应头已经是 `200` 的已提交流式链中,客户端改为以终止 SSE `error` 事件收到该上游的错误信封。

对于 `passthrough` 上游，客户端自己的 `authorization` / `x-api-key` 仅在故障转移尝试中当**主**路由自身为 `passthrough` 且该尝试的目标来源(origin)与该主路由一致时才转发。此时该凭据是客户端自己的上游凭据、对主路由而言是来源专属的，因此对**不同**来源的 `passthrough` 故障转移尝试会将其剥离并快速失败(fail closed)，而不会把主机专属令牌重放到另一个来源；同一来源的回退(例如同一主机上的两个 passthrough 条目)仍会携带该凭据。当主路由改为注入自己的凭据时，客户端头部是网关/客户端密钥而非上游凭据，因此每个 `passthrough` 回退无论来源如何都会将其剥离。`api_key`/OAuth 上游无论位置如何都会注入自己的服务端凭据。

与 origin 无关，每个被保留的槽位还会按它实际持有的值进行检查：只有当 `authorization` 或 `x-api-key` 槽位自身的值与 shunt 自己签发的 JWT **形状相符**——三段式结构，且载荷的 `aud` 声明为 `"shunt"`、`iss` 声明与本网关的身份一致，或 `shunt_token_use` 声明为 `"gateway-session"`（仅由 shunt 签发的专用标记）——或匹配配置的 `[server.auth]` 客户端令牌时，该槽位才会被清除。这项 JWT 检查刻意按“形状是否相符”而非“该令牌现在是否能通过认证”来判定：一个已过期的令牌、由使用不同 `public_url` 的兄弟实例签发的令牌，或在 `jwt_secret` 轮换后已不再能通过校验的令牌，仍然是 shunt 自己的凭据，因此仍会被清除。该标记只是形状检查新增的一个分支，而非必要条件：在该标记出现之前签发的令牌仍会按 `aud`/`iss` 匹配，`verify` 本身也不要求该标记，因此旧版本 shunt 签发的令牌只要仍在其 TTL 内就仍能通过认证 —— `apiKeyHelper` 会用同一个值填充两个槽位，因此任一凭据都可能出现在其中一个或两个槽位中。即使另一个槽位持有网关 JWT 或静态客户端令牌，持有真实上游凭据的槽位仍会被转发；只有持有门控凭据的那个槽位会被清除。`[server.auth] header` 可以是任意头名称，包括 `authorization` 本身；这样配置时客户端使用不带前缀的 `Authorization: <token>` 进行认证，因此该槽位除了按 `Bearer` 载荷检查外还会按整个值检查，此类令牌绝不会被转发到上游。该配置有一个注意事项：在推理请求上 shunt 会在路由前无条件移除配置的头部，因此该槽位不会向上游携带任何东西 —— 不只是门控令牌，调用方自己的凭据也会一并被丢弃。把 `header` 保持为默认的专用 `x-shunt-token` 可以避免这种冲突。

每个代理成功响应或最终失败都带有 `x-gateway-upstream`（所选上游名称）、`x-gateway-model`（客户端请求的 id）和 `x-gateway-upstream-model`（映射后的后端 id）——已提交的流式链路路径除外：响应带 `content-type` 和 `x-gateway-model`，以及在由路由器路由或由覆盖层转向时下文所述的两个路由器头，取决于胜者的 `x-gateway-upstream` 和 `x-gateway-upstream-model` 会被省略，上游响应头不会到达客户端。由 [`[models.router]`](#modelsrouter可选) 条目路由的响应还会带上 `x-gateway-routed-model`（路由器选中的目标）和 `x-gateway-route-source`（选中它的原因）；这对所有路由器 `type` 都成立，不限于[阶段路由器](/zh-cn/guides/stage-router/)。由 [`[models.subagents]`](#modelssubagents可选) 覆盖层转向的委派回合同样会带这两个头，此时 `x-gateway-route-source` 为 `subagent_type` 或 `subagent`，`llm_classifier` 形式下则为 [classifier 自己的来源](/zh-cn/guides/llm-classifier/#客户端看到什么)；只有当路由器与覆盖层都没有决定该回合时，这两个头才都不会出现。`count_tokens` 只使用链中第一个条目，不会故障转移，也不会带上这两个头。对于没有 `[[server.codex_endpoint.routes]]` 条目的模型，`[server.codex_endpoint]` 仍固定到所配置的单一上游；无论哪种情况都不参与此链。

### 迁移现有配置

现有配置**无需更改**。旧式 provider 会保留原有路由及按名称排序的选择行为。升级时有以下三项新增或有意的行为变化：

1. 解析到同一物理 OAuth 账户的旧式 provider 现在会共享配额窗口、health、cooldown、refresh lock 和 in-flight admission 状态。池持久化键的 schema 已提升版本,版本2配额缓存会迁移一次为分离使用率/status 新鲜度的版本3。
2. 每个代理响应都会新增上述三个 `x-gateway-*` metadata 头部。
3. 在 Anthropic Messages 路由（`/v1/messages`）上，无论 Claude 或 Codex OAuth 池的规模如何，若所有尝试都在响应头之前失败，现在都会返回 `all upstreams failed (N attempted)`，而不是该池专用的 `all Claude OAuth accounts failed before receiving an upstream response` 或 `all Codex OAuth accounts failed before receiving an upstream response`。单独的 `[server.codex_endpoint]` 入站路径不受影响，并保留 Codex 专用消息。

要采用有序故障转移，请把每个 `[providers.<name>]` 表改写为同名 `[[upstreams]]` 条目，把 `api_key_env`、`api_key_header` 和 OAuth `accounts` 折入 `auth` 映射，按偏好顺序排列条目，然后把每个参与名称加入模型的 `upstream_model` 映射。

`kimi` preset 读取 `MOONSHOT_API_KEY`。显式使用 `api_key_env = "KIMI_API_KEY"` 的旧示例在旧式形式中仍然有效；在上游形式中也可用 `auth = { mode = "api_key", env = "KIMI_API_KEY" }` 保留该名称。只有依赖 preset 默认值的用户才需要 export `MOONSHOT_API_KEY`。

## `[providers.<name>]`（旧式）

每个提供方都是一个以你自选名称命名的表。内置项(`anthropic`、`openai`、`codex`、`xai`、`grok`、`cursor`、`gemini`、`antigravity`、`antigravity-cli`)可被部分覆盖 —— 配置映射深度合并。

| 键 | 取值 | 含义 |
| :-- | :-- | :-- |
| `kind` | `anthropic` \| `responses` \| `cursor` \| `openai_chat` \| `gemini` \| `antigravity` \| `antigravity_cli` | 上游协议 / 适配器。`anthropic` = Messages API(透传,可选择重新设置密钥);`responses` = Anthropic Messages 转换为 OpenAI Responses API(Responses API 没有 `stop` 参数,因此 `stop_sequences` 不会被静默丢弃,而是在转换中于网关侧模拟);`cursor` = 原生 Cursor ConnectRPC/protobuf AgentService 适配器;`openai_chat` = 有界的纯文本 Anthropic Messages → OpenAI Chat Completions 转换，必须使用带 `api_key_env` 的 `auth = "api_key"`，不接受其他认证模式，工具转换尚未支持并会被拒绝;`gemini` = Anthropic Messages 转换为 Google Code Assist 后端的 Gemini `generateContent`/`streamGenerateContent`;`antigravity` = 通过 HTTP 连接 Google Antigravity 后端,与 `gemini` 使用相同的 Code Assist 协议,但以 Antigravity 订阅令牌认证,并在项目发现时以 `ideType: ANTIGRAVITY` 标识自身;`antigravity_cli` = **已弃用** —— 没有任何上游,以子进程方式运行本地 Antigravity CLI 二进制(`agy`)。由于 `agy` 自行解析工具调用，永远不会返回 `tool_use` 块，因此真正要求工具调用的请求——非空的 `tools` 数组，或值为 `any`、`tool` 的 `tool_choice`——会被 `400 invalid_request_error` 拒绝，而不是静默地以文本形式作答。`tool_choice: none`（即使与 `tools` 同时出现）、没有工具时的 `tool_choice: auto` 以及空的 `tools: []` 都不会强制工具调用，因此均被接受。 |
| `base_url` | URL | 上游 base；shunt 追加端点路径。对于 `kind = "cursor"`，它仅用于登录/令牌刷新接口，不会选择代理/推理主机。 |
| `auth` | `passthrough` \| `api_key` \| `chatgpt_oauth` \| `claude_oauth` \| `kimi_oauth` \| `xai_oauth` \| `chatgpt_plan_oauth` \| `cursor_oauth` \| `google_oauth` \| `antigravity_oauth` \| `none` | `passthrough` 转发客户端自己的 credential;`api_key` 从 `api_key_env` 注入一个密钥;`chatgpt_oauth` 复用 `~/.codex/auth.json`;`claude_oauth` 从显式 Anthropic 账户中选择;`kimi_oauth` 从显式 Kimi Code 账户(`shunt login kimi`)中选择,仅在 `kind = "anthropic"` 且 `base_url` 为 `kimi.com` 时有效;`xai_oauth` 汇集 `~/.shunt/accounts/xai/` 下的命名登录(`shunt login xai --name`),否则复用来自 `shunt login xai` 的 `~/.shunt/xai-auth.json`(仅经由 HTTPS 发送到 x.ai/grok.com 主机);`chatgpt_plan_oauth` 汇集 `~/.shunt/accounts/chatgpt-plan/` 下的命名 ChatGPT 套餐账户(`shunt login chatgpt-plan --name`),仅在 `kind = "responses"` 且 `base_url` 为 `api.openai.com` 时有效(见 [ChatGPT 套餐指南](/zh-cn/guides/chatgpt-plan/));`cursor_oauth` 复用 `~/.shunt/cursor-auth.json`(`shunt login cursor`);`google_oauth` 复用 gemini CLI 登录的 `~/.gemini/oauth_creds.json`,仅在 `kind = "gemini"` 下有效;`antigravity_oauth` 复用来自 `shunt login antigravity` 的 `~/.shunt/antigravity-auth.json`,仅在 `kind = "antigravity"` 下有效,且与 `google_oauth` **不可互换** —— Antigravity 会请求 Gemini CLI 令牌所没有的两个 scope(`cclog`、`experimentsandconfigs`);`none` 完全不发送 credential,用于没有上游需要认证的适配器(`kind = "antigravity_cli"`)。 |
| `api_key_env` | 环境变量名 | 当 `auth = "api_key"` 时,从何处读取密钥。该值自身也可以写成 `${VAR}` / `${file:...}`(见 [Secret 引用](#secret-引用))。 |
| `api_key_header` | `bearer`(默认) \| `x_api_key` | 注入的密钥在哪个头部中发送。 |
| `effort` | `low` … `max` | 可选的默认推理力度(`responses` 提供方)。也适用于 `kind = "antigravity"`,会作为目录的 effort 后缀追加到不带后缀的 `gemini-*` `upstream_model` 上。 |
| `count_tokens` | `tiktoken`(默认) \| `estimate` | `responses` 与 `cursor` provider:本地 tiktoken 计数 vs. `501 not_supported` 回退([详情](/zh-cn/guides/effort-and-context/#token-计数count_tokens))。 |
| `classifier_model` | 模型 id | 仅 `anthropic` provider。Claude Code 自动模式权限分类器请求所用的上游模型,仅凭请求形态识别 —— 其余请求一律保持客户端请求的模型。它是**该 provider 内部的**重映射,而不是通往另一个 provider 的路由 —— 该键仅在 `anthropic` 上游上被接受。默认不设置。参见 [Anthropic → 自动模式分类器](/zh-cn/providers/anthropic/#自动模式分类器)。 |
| `tool_search` | 未设置("auto",默认) \| `true` \| `false` | 在模型为 GPT-5.4+ 且风格不是 xAI/Grok 时,为 Claude Code 的工具搜索使用原生的客户端执行 `tool_search` 协议。未设置时仅对已验证支持的主机 —— ChatGPT/Codex 后端与 `api.openai.com` —— 默认使用原生协议,LiteLLM、vLLM、OpenRouter、自托管代理等其他所有 OpenAI 兼容端点都保留文本 shim。设为 `true` 可让已验证的自定义端点选择加入原生协议;设为 `false` 则始终强制使用 shim。见 [Codex → 工具搜索](/zh-cn/guides/codex/#原生协议)。 |

只带名称的条目读取 `~/.shunt/accounts/claude/<name>.json`,该文件由 `shunt login claude --name <name> --mode oauth|import|setup-token` 创建。交互式 CLI 会提示选择这三种 mode,并推荐可刷新的 OAuth。`--long-lived` 保留为 `--mode setup-token` 的 deprecated alias。`SHUNT_CLAUDE_ACCOUNTS_DIR` 可覆盖存储目录。可刷新的 OAuth/import 文件会在 provider 轮换 refresh token 时原地更新,因此每个文件只能有一个正在运行的 owner。不要在多个 shunt 进程之间共享或独立复制该文件。请为每个进程分别预配,或在适合时使用静态 setup token。

### `[providers.<name>.retry]`

对受支持的单凭据调用中的**瞬时**上游故障进行有界重试，适用于 `passthrough`/`api_key` Anthropic 路径和单凭据 Responses 路径（`api_key`、没有池化账户的 `chatgpt_oauth` provider，以及仅在 xAI 账户池为空时的 `xai_oauth` provider —— 此时它读取旧的 `~/.shunt/xai-auth.json`；非空的 xAI 账户池则按池规则轮换）。遇到连接层传输错误（连接 reset/refused、超时）时，它会重新发出请求（在任何响应字节到达客户端之前，携带完整请求体）。这些创建类 POST 不是幂等的，上游可能已经接受了一次计费的生成，因此瞬时响应状态不会重试。当前 Cursor 适配器的流式回合没有被这一重试层包裹，因此其规范化后的 `retry` 表不起作用，响应之前的连接失败会直接浮出。所有受支持的路径都不会重试 `4xx` 响应，响应正文开始流式传输之后也绝不会开始重试。

退避采用带随机化（full）抖动的指数方式，上限为 `max_backoff_ms`。服务器提供的 `Retry-After` 优先（delta-seconds 与 HTTP-date 两种形式都会遵循）；小数形式的 delta-seconds 也会被接受，并向上取整到下一个整数秒，格式错误或过长的值则会被忽略。如果它要求的等待超过 `max_backoff_ms`，响应会立即浮出，而不是超出预算地休眠等待。无论此设置如何，**`count_tokens` 都不会重试**。`claude_oauth` / `chatgpt_oauth` / `kimi_oauth` / `xai_oauth` 账户池各自执行账户轮换故障转移，不受此表影响。

```toml
[providers.openai.retry]
max_retries = 2          # 默认值；0 表示完全禁用重试
initial_backoff_ms = 500 # 默认值
max_backoff_ms = 8000    # 默认值；同时也是所遵循 Retry-After 的上限
multiplier = 2.0         # 默认值；指数增长因子（>= 1.0）
```

| 键 | 取值 | 含义 |
| :-- | :-- | :-- |
| `max_retries` | 整数（默认 `2`，最大 `10`） | 首次尝试之后的额外尝试次数。`0` 表示禁用重试。 |
| `initial_backoff_ms` | 毫秒（默认 `500`；当 `max_retries > 0` 时必须 `> 0`） | 首次重试前的退避上限（抖动在 `[0, 该值]` 内取值），每次尝试按 `multiplier` 倍增长。 |
| `max_backoff_ms` | 毫秒（默认 `8000`；当 `max_retries > 0` 时必须 `> 0`） | 单次退避以及所遵循的 `Retry-After` 的上限。 |
| `multiplier` | ≥ 1.0 的有限数（默认 `2.0`） | 每次尝试时应用于退避的指数增长因子。 |

## `[[routes]]`

旧式的精确匹配路由条目 —— 在匹配的 `[models.upstream_model]` 条目之后检查:

> **旧式:** 对于精确模型 id,建议使用 `[[models]]` 条目和 `[models.upstream_model]`;它能以单一事实来源同时路由并公开该 id。`[[routes]]` 将继续获得支持,但不再是推荐的精确路由形式。

| 键 | 必需 | 含义 |
| :-- | :-- | :-- |
| `model` | ✅ | Claude Code 发送的精确 `model` id |
| `provider` | ✅ | 已配置的上游名称 |
| `upstream_model` | — | 重写转发给上游的模型 id |
| `effort` | — | 按路由的推理力度覆盖。在 `antigravity` 路由上,它会固定合成到不带后缀的 `gemini-*` `upstream_model` 上的 effort 后缀。 |

## `[[route_prefixes]]`

前缀匹配的路由条目 —— 在精确路由之后检查:

| 键 | 必需 | 含义 |
| :-- | :-- | :-- |
| `prefix` | ✅ | 模型 id 前缀,如 `gpt-` |
| `provider` | ✅ | 已配置的上游名称 |

## `[[models]]`

由 `GET /v1/models` 为 [模型发现](/zh-cn/guides/model-discovery/) 返回的条目。id 必须以 `claude` 或 `anthropic` 开头,否则 Claude Code 会忽略它们。

顶层 `auto_include_builtin_models` 键默认为 `true`。启用后,shunt 会先返回管理员维护的 `[[models]]` 条目,再追加它自行发现的模型。对于 id 完全相同的条目,会保留管理员维护的条目并去重。若只想公开 `[[models]]` 列表,请将其设为 `false` —— 这也会一并关闭下述的上游调用。

发现的模型在 shunt 能取到实际上游列表时来自该列表。仅当 `server.default_provider` 为 Anthropic 类型时,它才会对该上游发起 `GET /v1/models`,并按其认证模式选择凭据。`auth = "passthrough"` 时使用调用方转发的凭据,因此每个调用方看到的都是该凭据有权使用的列表——但如果某个槽位中存放的不是真正的上游凭据,而是 shunt 自身的 `[server.gateway]` JWT 或配置的 `[server.auth]` 客户端令牌,则该槽位不会被转发。`authorization` 与 `x-api-key` 各自独立过滤,因此另一槽位中的真实凭据仍会被转发;只有当两个槽位都没有可转发的凭据时,发现才会回退到内置快照。`api_key` 时使用配置的密钥。`claude_oauth` 时使用推理路径所用的同一有效账户集合中第一个可解析且未禁用的账户。该集合包含从存储中扫描到的账户,并遵循 `account_scope` 顺序。发现不会进行账户池选择、冷却或配额记账。因此,后两种使用网关自有凭据的模式下,所有调用方共享由该凭据范围决定的目录。shunt 不做缓存。若 `server.default_provider` 不是 Anthropic 类型、没有凭据,或调用失败、超时(上限 2 秒),则回退到内置 Claude 目录快照。无论哪种情况,这些 id 都不需要专门的 `[[routes]]` 条目;它们按常规路由规则解析,当 `[[routes]]` 与 `[[route_prefixes]]` 均未匹配时回退到 `server.default_provider`。

在维护的条目中添加 `[models.upstream_model]`，即可通过同一声明公开 id、进行路由并转换为上游 id。对于精确 id 路由，建议使用此形式而不是 `[[routes]]`。使用有序 `[[upstreams]]` 时，映射可包含一个或多个 `upstream = "backend-id"` 键值对，并按 `[[upstreams]]` 声明顺序解析为故障转移链。旧式 `[providers.*]` 没有声明顺序，因此只能包含一个键值对。对于这个 id，该映射优先于 `[[routes]]`、`[[route_prefixes]]` 和 `server.default_provider`；每个上游的默认 `effort` 会应用到相应链条目。空映射、空或仅含空白字符的上游名称或后端 id、未知上游、同 id 的 `[[routes]]` 条目、以 `[1m]` 或 `[1M]` 结尾的带映射 id，以及至少有一项带映射的重复 `[[models]]` id 都会导致启动错误。client 会在匹配前移除 context-window hint，因此在带映射 id 中包含该 suffix 会使该条目无法命中。仅由不带映射条目组成的重复 id 保持原有行为，但其中一项带有 `[models.router]` 表时除外 —— 参见下文。

```toml
[[models]]
id = "claude-opus-4-8"
display_name = "Claude Opus 4.8"

[models.upstream_model]
codex = "gpt-5.2"
```

| 键 | 必需 | 含义 |
| :-- | :-- | :-- |
| `id` | ✅ | 暴露给 Claude Code 的模型 id |
| `display_name` | — | 在 `/model` 选择器中显示的标签 |
| `upstream_model` | — | 从已配置上游名称到后端模型 id 的映射；有序 `[[upstreams]]` 可形成多条目故障转移链，旧式 provider 只允许一个条目 |

### `[models.router]`(可选)

针对某一个对外 id 的按请求路由。该条目不再只指定一个目的地,而是带一张 `[models.router]`
表,由表中的 `type` 键挑选路由算法,再由算法挑选目的地。既没有这张表也没有 [`[models.subagents]`](#modelssubagents可选) 覆盖层时,`[[models]]`
条目的行为与之前完全一致。如何选择类型,见[路由概览](/zh-cn/guides/routing/)。

这里用的是 `type` 而不是 shunt 惯用的 `kind` 或 `mode`,这是**对 shunt 自身命名约定的有意
破例**,而参考文档只在这一处说明它。这些路由算法来自
[NVIDIA-NeMo/Switchyard](https://github.com/NVIDIA-NeMo/Switchyard),保留上游的键名意味着
它的 schema 文档和 `type` 取值可以原样照搬,不必再翻译一遍。

任何路由器指定的目标都是普通的公开模型 id,沿常规阶梯只解析一跳;返回给客户端的仍是它请求
的那个 id。

| `type` | 依据什么选择 | 是否读取请求体 |
| :-- | :-- | :-- |
| `stage_router` | 最近的 tool-result 元数据,逐轮选择 | 读 —— 只读 `tool_use.name` 与 `tool_result.is_error` |
| `auto` | 同一个路由器,套用上游预设 | 同上 |
| `random` | 按权重抽取,默认按会话固定 | 不读 |
| `noop` | 不做选择 —— 直接返回空消息 | 不读 |
| `prefill_router` | 读取最近一轮用户消息的学习型分类器(需要 `prefill-router` 构建) | 读 —— 用户消息的文本 |
| `llm_classifier` | LLM 裁判的判定,何时询问由 `classify_trigger` 决定;在 `mode = "escalation"` 下,则是裁判对已完成的弱目标回合的裁决 | 读 —— 通过内置提示词或你自己的提示词读取对话记录 |
| `composite` | LLM 裁判决定阶段路由器回落到哪个档位 | 读 —— 裁判读对话记录,信号读 tool-result 元数据 |
| `advisor` | 由一个执行模型提供每一轮,更强的审阅模型批准或打回它的收尾回合 | 读 —— 为审阅模型读取对话记录 |

`llm_classifier` 的 [`mode = "escalation"`](#mode--escalation) 和
[`type = "advisor"`](#type--advisor) 会把回合扣住,等裁决出来再提供,所以它们是 shunt 唯一会
缓冲客户端要求流式返回的响应的路由 —— 见[被扣住的回合](#被扣住的回合escalation-与-advisor)。
`prefill_router` 只有开启默认关闭的 `prefill-router` cargo feature 构建出来的二进制才有 ——
见[下文](#type--prefill_router)。

同一条目不能同时声明 `[models.router]` 和 `[models.upstream_model]`。

#### `type = "stage_router"`

内容感知的档位选择。条目指定**两个**目标 —— 一个强力档位和一个高效档位 —— 并让请求最近的
tool-result 历史逐轮在两者之间做选择。信号与迟滞的工作方式见
[阶段路由器指南](/zh-cn/guides/stage-router/)。

```toml
[[models]]
id = "claude-auto"
display_name = "Auto (stage router)"

[models.router]
type = "stage_router"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `stage_router` |
| `capable_target` | ✅ 必填 | 负责高难度推理、排查与错误恢复的模型 id |
| `efficient_target` | ✅ 必填 | 计划确定后负责常规产出的模型 id |
| `picker` | `efficient_first` | 信号不明确时使用的档位。`efficient_first` 或 `capable_first` |
| `confidence_threshold` | `0.5` | 依据信号作出判定所需的最低评分器置信度，范围 `(0.0, 1.0]` |
| `recent_turn_window` | `3` | 送入评分器的助手工具结果轮数。至少为 `1` |
| `min_dwell_turns` | `3` | 降档可以触发之前档位需保持的轮数。从选定档位的那一轮开始计数，因此 `0` 和 `1` 都表示没有下限 |
| `deescalate_threshold` | `0.75` | *降低*档位所需的置信度。默认值高于 `confidence_threshold` 的默认值，使下降方向更难触发；但两者各自独立做范围校验，因此低于 `confidence_threshold` 的值也会被接受，并在加载时发出警告 |
| `session_ttl_seconds` | `3600` | 空闲会话的固定档位可存续多久 |
| `capable_hold_turns` | `0` | 由信号触发升档后，强力档位继续保持的轮数。这些轮次的路由来源报告为 `capable_hold`；保持不算证据，因此无法把已固定的档位往任何方向推动。默认值 `0` 让固定行为与以前完全一致；上游自己的默认值是 `2` |
| `cache_aware` | `false` | 当切换因丢失提示缓存而代价过高时，让会话留在当前档位。这样的轮次报告路由来源 `cache_stay`。见[检查切换的缓存成本](/zh-cn/guides/stage-router/#检查切换的缓存成本) |
| `max_cache_penalty` | `2.5` | 该检查的上限。当切换比留下更贵，并且超过目标模型在不丢缓存时应收金额的这个倍数时，切换会被阻止。必须是不小于 `1` 的有限数；未设置 `cache_aware = true` 就设置它属于启动错误 |

`cache_aware` 和 `max_cache_penalty` 只在 `type = "stage_router"` 上接受。在 `composite` 或 `auto`
条目上写其中任何一个都属于启动错误。

#### `[models.router.tool_semantics]`(可选)

为单个路由器扩展 shunt 内置 Claude Code 工具词表的四个列表。它们在内置表**之后**生效,
而不是取代它,因此只能触及内置表未分类的名字 —— `Bash`、`Skill` 以及 `mcp__*` 服务器工具。
指定内置表已归入 observe、mutate 或 plan 的名字(`Read`、`Edit`、`TodoWrite` 等)会导致
**启动错误**。含空白字符的名字(`" Read "`、`"some tool"`)同样如此:名字按精确匹配处理,
带空白的名字在运行时不会匹配到任何工具。

```toml
[models.router.tool_semantics]
observe = ["mcp__jbcontext__code_search"]
mutate = []
plan = []
new = []
```

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `observe` | `[]` | 只读取、不改变任何东西的工具名 |
| `mutate` | `[]` | 会改变状态的工具名；按整文件写入计分 |
| `plan` | `[]` | 用于规划或委派的工具名 |
| `new` | `[]` | 评分器视为新引入工具的名字 |

改动其中任意一个列表，都会在下次加载时丢弃该路由器已有的会话固定，和改动阈值一样。

#### `[models.router.handoff_notes]`(可选)

只在信号改变档位的那一轮，向**转发出去的**请求追加一个 system 块，告诉接手的模型它是在
接替工作。

```toml
[models.router.handoff_notes]
escalation_note = "the previous model was stalling; pick up the diagnosis"
deescalation_note = "routine work resumes"
only_on_wrong_signal_escalation = true
```

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `escalation_note` | — | 信号把这一轮升到强力档位时追加 |
| `deescalation_note` | — | 评分器把工作交还高效档位时追加 |
| `only_on_wrong_signal_escalation` | `true` | 把 `escalation_note` 限制在由信号驱动的升档(路由来源 `override` 与 `dimensions`)。设为 `false` 则每次评分器作出的升档都会追加 |

这个块追加在 `system` 数组的**末尾**;Claude Code 的 attribution 块不会被动。空的备注是
启动错误。哪些轮次带备注,以及为什么每切换一次就付一次提示缓存未命中,见
[阶段路由器指南](/zh-cn/guides/stage-router/#告诉接手的模型为什么)。

#### `[models.router.classifier]`(可选)

为信号无法判定的轮次准备的 LLM **裁判**。配置这张表会把该条目移到需要裁判调用的那条
路径上:在打分器无法判定的轮次 —— 也就是本来会报告路由来源 `fall_open` 的轮次 —— 且会话
没有被 pin 占住时,shunt 会询问裁判并按它的判定路由。只有 `type = "stage_router"` 接受这
张表。

```toml
[models.router.classifier]
target = "claude-haiku-4-5"
base_threshold = 0.5
```

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `target` | ✅ 必填 | 裁判的公开 model id。只被询问,永远不会提供给客户端 |
| `base_threshold` | `0.5` | 让受支持的任务留在高效档位的 `p_solve` 下限,取值范围 `(0.0, 1.0]` |
| `classify_trigger` | `every_request` | 什么时候可以去问裁判。`every_request` 允许在任何未定夺的轮次询问,包括工具续轮。`user_turn` 只在最近一条消息是人类用户回合时询问 —— 即 `role: user` 且至少带有一个不是 `tool_result` 的块 —— 于是工具续轮沿用会话的 pin,而不再另付一次裁判调用。`new_session` 在这里的行为与 `every_request` 完全相同,上游对自己的阶段路由也是这么说的:这个路由器已经把决策保存在 shunt 自己的会话 pin 里了 |

裁判目标和档位目标一样受一跳规则约束,并且不能解析到 **passthrough** 路由 —— 裁判调用会
剥离调用方的凭证,所以这样的目标属于启动错误。`auth = "none"` 可以接受。由裁判判定的轮次
报告路由来源 `llm-classifier`(如果 `cache_aware` 阻止了这次切换,则为 `cache_stay`);裁判失败不论何种形式都按 `fall_open` 处理。裁判的凭证、准入
与失败如何运作,见[阶段路由器指南](/zh-cn/guides/stage-router/#裁判回退)。

#### 每次调用的上限

六个键为一个条目发起的每一次内部调用设定上限。它们放在真正发起这些调用的那张表上 ——
带 `classifier` 的 `stage_router`、`llm_classifier`、`composite`、`advisor` 等 driven
类型的 `[models.router]`,以及 classifier 形态的
[`[models.subagents]`](#modelssubagents可选) 覆盖层(它自带一份)。越过上限会取消对应的
上游调用。每个值至少为 `1`,填 `0` 是会指明该键的启动错误。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `judge_timeout_ms` | `30000` | 非流式裁判调用的端到端期限,同时覆盖响应头*和*响应体,所以先返回 `200` 再卡住的响应也会在这里被切断 |
| `judge_max_response_bytes` | `65536` | 收集裁判响应的最大字节数;超过则按 `fall_open` 处理 |
| `gated_max_bytes` | `8388608` | 被保留轮次的最大字节数:SSE 帧字节或 JSON 响应体 |
| `gated_idle_ms` | `60000` | 被保留轮次中两个完整内容帧之间允许的最长间隔。SSE 保活帧(`event: ping` 帧和 `:` 注释帧)不会重置它；跨分块拆分的帧会先重组再分类 |
| `gated_max_duration_ms` | `600000` | 被保留轮次的墙钟时间上限,同时覆盖响应头和响应体 |
| `max_judge_calls` | `8` | 单个会话可以发起的裁判调用次数。在调用发出时计数,且不退还。每个被委派的 agent id 有自己的预算,不带 agent id 的委派回合按会话共用另一份预算。不发起裁判调用的回合永远不会被拒绝。被扣住的回合本身不是裁判调用,不计入 |

三个 `gated_*` 键约束的是 [`escalation`](#mode--escalation) 或 [`advisor`](#type--advisor)
条目上**被扣住**的回合,也就是 shunt 在裁决出来之前扣住的回合。其他条目没有被扣住的回合,
这三个键也就不约束任何东西。

字节上限和空闲上限同样作用于适配器自行拼装非流式回复的地方,也就是 shunt 收集回复之前。
字节上限计入的内容取决于该适配器收到的东西:Anthropic、Gemini 以及经 HTTP 的 Responses
按到达时的响应体计;Codex WebSocket 按每个事件的类型与负载的紧凑 JSON 计;Antigravity 按
CLI 的 stdout 计,含行终止符;Cursor 按保留的文本与工具调用字段计。空闲间隔在 WebSocket
事件之间(包括等待第一个事件)以及带内容的 Antigravity 输出行之间计时,单独的工具步骤不会
重置它。对 OpenAI Responses 目标,间隔从请求发出的那一刻开始计时,所以等待响应头,或等待 WebSocket
握手(复用连接池中的连接时为存活检查)和第一个事件的时间,都计入间隔。shunt 在本地计算 token 的
时间(最多 1 秒)与读取回复同时进行,因此超出间隔才到达的回复仍会被截断。错误响应的正文也在同一
间隔内读取;`chatgpt_oauth` 账户池的账户全部失败后转发的错误正文,则在从最后一个账户失败时
重新计时的间隔内读取。对 OpenAI Responses 目标,错误正文的读取最多持续 5 秒:到那时仍未收到任何字节的正文,即使间隔
更长也视为停滞而截断;已经开始到达但未读完的正文,则替换为注明该状态码的消息,连同状态码一并转发。重新发送的请求会重新开始计时。在这些调用中因缓存为空而触发的 Antigravity 模型目录拉取,也按同样的上限读取;被拒绝
的目录会回退到没有目录时 shunt 推测的模型 id,下一次客户端回合会重新拉取。

#### `type = "llm_classifier"`

由 LLM **裁判**决定整个回合。条目里写明裁判、它可以挑选的目的地,以及 `mode` —— 裁判产出
三种判定形态中的哪一种。这里介绍 `capability` 和 `custom`;`escalation` 放在
[单独一节](#mode--escalation)。与上游 schema 不同,`mode` 是**必填**的 —— 上游把它默认成
`capability`。见 [LLM 分类器指南](/zh-cn/guides/llm-classifier/)。

**`mode = "capability"`** —— 内置裁判返回该任务的解决概率。达到或超过 `base_threshold`
的回合留在 `weak_target`,低于它的回合去 `strong_target`。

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

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `llm_classifier` |
| `mode` | ✅ 必填 | `capability` |
| `classifier_target` | ✅ 必填 | 裁判的公开 model id,或某个[决策模型](#decision_modelsname可选)的名称。只被询问,不会被提供 |
| `strong_target` | ✅ 必填 | 裁判没有把握的任务去往的 model id |
| `weak_target` | ✅ 必填 | 裁判认为能解决的任务去往的 model id |
| `base_threshold` | ✅ 聊天模型裁判必填 | 仍然路由到 `weak_target` 的解决概率下限,取值范围 `(0.0, 1.0]`。与决策模型裁判并用时会被拒绝 |
| `threshold_step` | `0.0` | 有限且非负。对不确定的判定加一次,对不受支持的判定加两次,对未匹配的判定加 `unmatched_steps` 次(默认一次)。`base_threshold + 2 × threshold_step` 必须不超过 `1.0` |
| `unmatched_steps` | `1` | 对未匹配的判定加几次 `threshold_step`:`0`、`1` 或 `2`。`threshold_step` 为 `0` 时不起作用 |
| `prompt` | 内置提示词 | 替换内置的 capability 提示词。schema 作为结构化输出配置单独发送,所以提示词里不能含 `{{RESPONSE_SCHEMA}}`,也不能只有空白 |
| `decision` | — | 仅用于决策模型裁判的 [`decision` 表](#decision-表) |

使用[决策模型](#decision_modelsname可选)裁判时,`base_threshold`、`threshold_step`、
`unmatched_steps`、`prompt` 和 `max_output_tokens` 会被拒绝。

**`mode = "custom"`** —— 提示词和 JSON Schema 由你提供,再用一个 JSON Pointer 从判定里
取出**模型分组的名字**,该分组的第一个模型来处理这一回合。`any` 和 `judge` 是保留且必填
的分组,其余名字都归你 —— 这正是一个条目能在两个以上模型之间做选择的原因。

```toml
[models.router]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
prompt = "为这一回合恰好挑选一个目标。只返回符合响应 schema 的 JSON。"
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `llm_classifier` |
| `mode` | ✅ 必填 | `custom` |
| `models.any` | ✅ 必填 | 所有可被选中的目的地。其他每个回答分组的目标也必须出现在这里（`judge` 除外）,缺一个就是启动错误 |
| `models.judge` | ✅ 必填 | 一个或多个有序的裁判候选。只被询问,不会被提供 |
| `models.<你起的名字>` | — | 你自己命名的分组;判定点到它时,选中该分组的第一个模型 |
| `default_target` | ✅ 必填 | 拿不到可用判定时使用的分组。必须是 `judge` 之外已配置的分组,且不能为空 |
| `prompt` | ✅ 必填 | 裁判的系统提示词。不能只有空白,也不能含 `{{RESPONSE_SCHEMA}}` —— schema 会单独发送 |
| `response_schema` | ✅ 必填 | 以 TOML 字符串承载的内层 JSON Schema。必须能解析成 JSON 对象,提供方那层包装由 shunt 补上 |
| `policy` | ✅ 必填 | 形如 `{ type = "target_selector", selector = "…" }`;`selector` 是指向判定内部的 JSON Pointer,例如 `/target` |

两种模式共用下面这些键,以及六个[每次调用的上限](#每次调用的上限):

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `classify_trigger` | `every_request` | 裁判何时运行。`every_request` 每轮都判定,包括工具续轮。`user_turn` 在每一个新的人类用户回合判定一次,并在其间的工具调用中沿用该目标。`new_session` 只判定一次,整个会话都复用该目标 |
| `message_hash_fallback` | `false` | 为不发送会话 id 的客户端改用第一条用户消息作为保留键。需要 `classify_trigger = "new_session"`;在其他触发器上开启会导致启动错误 |
| `recent_turn_window` | 未设置 | 设置后,裁判额外能看到的尾部回合数。至少为 `1`。决策模型裁判总是带有窗口,未设置时为 `10` |
| `judge_max_images` | 未设置(无上限) | 最新用户消息中裁判最多可看到的图片数。`0` 发送文本,并为每张图片放一个占位符。正数上限不会裁减图片:需要判定的回合超过上限时,不调用裁判,直接去往默认目标,结果为 `input_rejected`。classifier 形式的 [`[models.subagents]`](#modelssubagents可选) 也接受它,`escalation` 和 `composite` 不接受。见[裁判看到的图片](/zh-cn/guides/llm-classifier/#裁判看到的图片) |
| `max_output_tokens` | `4096` | 裁判判定的完成 token 上限。至少为 `1` |

裁判调用以任何方式失败、被 `max_judge_calls` 拒绝,或需要判定的回合超过 `judge_max_images` 时,该回合改走算法的默认目标 ——
`capability` 模式是 `strong_target`,`custom` 模式是 `default_target` 分组的第一个模型 ——
路由来源为 `classifier_fail_open`。`count_tokens` 探测从不咨询裁判。保留、预算和探测的行为
见 [LLM 分类器指南](/zh-cn/guides/llm-classifier/#裁判何时运行)。

除[决策模型](#decision_modelsname可选)外,每一个目标和每一个裁判都是普通的公开 model id,
受与阶段路由器相同的一跳规则约束;聊天模型裁判也不能解析到 **passthrough** 路由,理由与[上文](#modelsrouterclassifier可选)相同。

#### `mode = "escalation"`

`llm_classifier` 的第三种模式让每个会话先从 `weak_target` 开始,扣住每一轮,并让裁判对
**已完成**的回合作出裁决。连续 `confirmations` 次升档判定,且每次都针对同一类失败给出新证据之后,会话被锁定,由
`strong_target` 提供这一轮以及之后的每一轮;返回策略可以让会话再回到弱目标。见[升级路由指南](/zh-cn/guides/escalation/)。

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

# [models.router.escalation.deescalation]   # 可选的返回策略
# strong_min_calls = 4
# strong_max_calls = 12
# confirmations = 2
# weak_cooldown_calls = 2
```

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `llm_classifier` |
| `mode` | ✅ 必填 | `escalation` |
| `classifier_target` | ✅ 必填 | 轨迹裁判的公开 model id。只被咨询,从不提供给客户端 |
| `strong_target` | ✅ 必填 | 会话锁定后提供的 model id |
| `weak_target` | ✅ 必填 | 锁定前提供的 model id。可以与 `classifier_target` 是同一个 id |
| `prompt` | 内置提示词 | 替换内置的轨迹裁判提示词 |
| `max_output_tokens` | `4096` | 裁判判定的补全 token 上限。至少为 `1` |
| `escalation.confirmations` | `2` | 锁定所需的连续升档判定次数,每次都必须针对同一类失败给出新证据。至少为 `1`。大于 `1` 时需要会话 id:没有的话每一轮都从零开始,会话永远不会锁定 |
| `escalation.recent_turn_window` | `28` | 给裁判看的最近消息条数。至少为 `1` |
| `escalation.window_message_chars` | `500` | 该窗口内每条消息的字符上限。至少为 `50` |
| `escalation.deescalation` | — | 返回策略。省略时,已锁定的会话一直留在 `strong_target` |
| `escalation.deescalation.strong_min_calls` | ✅ 必填 | 从第几个强目标回合起扣住并裁决,锁定会话的那一轮算第一个。至少为 `1`;由于锁定的那一轮是实时提供的,`1` 与 `2` 的行为相同 |
| `escalation.deescalation.strong_max_calls` | — | 硬性上限:强目标回合达到这个数量后,下一轮不经裁决直接从 `weak_target` 开始。不得小于 `strong_min_calls`。省略则没有上限 |
| `escalation.deescalation.confirmations` | ✅ 必填 | 返回所需的连续返回裁决次数。至少为 `1` |
| `escalation.deescalation.weak_cooldown_calls` | `0` | 因 `strong_max_calls` 强制返回之后,不调用裁判就提供的弱目标回合数 |

`[models.router.escalation]` 表是可选的;省略时使用三个默认值,也就是上游跑过基准的那套
配置。六个[每次调用的上限](#每次调用的上限)放在 `[models.router]` 上。classifier 形态的
[`[models.subagents]`](#modelssubagents可选) 覆盖层仍然只接受 `mode = "custom"`。

返回策略需要会话 id。它的裁判调用与弱目标回合使用同一个 `max_judge_calls`,所以添加该策略时
请调高这个上限。见[返回弱目标](/zh-cn/guides/escalation/#返回弱目标)。

与 `classifier_target` 不同,`weak_target` 可以是 **passthrough** 路由。被扣住回合的路由
来源与失败处理见[被扣住的回合](#被扣住的回合escalation-与-advisor)。

#### `type = "composite"`

由裁判决定阶段路由器回落到哪个档位,而信号评分本身不受影响。stage 表**不接受 `picker`**
—— 那个档位由 classifier 提供 —— 所以在这里写 `picker` 会导致启动错误。见
[组合路由指南](/zh-cn/guides/composite/)。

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

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `composite` |
| `classifier.target` | ✅ 必填 | 档位裁判的公开 model id,或某个[决策模型](#decision_modelsname可选)的名称。只被询问,不会被提供 |
| `classifier.base_threshold` | ✅ 聊天模型裁判必填 | 仍然路由到高效档位的 `p_solve` 下限,取值范围 `(0.0, 1.0]`。与决策模型裁判并用时会被拒绝 |
| `classifier.classify_trigger` | ✅ 必填 | `user_turn` 在用户每次开口时重新挑一次档位,`new_session` 只挑一次并保持。`every_request` 在这里会被**拒绝** —— 每个工具步骤都调一次裁判的代价,正是这个类型要避免的 |
| `classifier.message_hash_fallback` | `false` | 为不发送会话 id 的客户端改用第一条用户消息的哈希来保留档位 |
| `classifier.decision` | — | 仅用于决策模型裁判的 [`decision` 表](#decision-表) |
| `stage.capable_target` | ✅ 必填 | 强力档位 |
| `stage.efficient_target` | ✅ 必填 | 高效档位 |
| `stage.confidence_threshold` | ✅ 必填 | 一个决定性信号需要的佐证程度,取值范围 `(0.0, 1.0]` |
| `stage.recent_turn_window` | `3` | 计算信号时回看的 tool result 数量。至少为 `1` |
| `stage.capable_hold_turns` | `0` | 信号切换档位之后保持该档位的轮数,对两个方向都生效:向上切换后路由来源报告为 `capable_hold`,向下切换后为 `efficient_hold`。在 `classify_trigger = "user_turn"` 下,新的用户回合会解除保持。shunt 的默认是 `0`,上游是 `2` |
| `stage.tool_semantics` | — | 与 [`[models.router.tool_semantics]`](#modelsroutertool_semantics可选) 相同的四张列表,规则也相同;`bash`、`exec` 等 libsy 内置名称也会被拒绝 |

六个[每次调用的上限](#每次调用的上限)放在 `[models.router]` 上,而不是放进两张子表里。
裁判够不到的回合回落到 `stage.efficient_target`,这也是没有请求体的那些接口所报告的值。

#### `type = "advisor"`

由一个**执行模型**(executor)提供客户端看到的每一轮。更强的**审阅模型**(advisor)在客户端
看到之前审阅执行模型的收尾回合,要么批准被扣住的回合,要么把执行模型打回去重做。审阅模型从不
提供回合。见 [advisor 门控指南](/zh-cn/guides/advisor/)。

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

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `advisor` |
| `executor_target` | ✅ 必填 | 提供客户端看到的每一轮 |
| `advisor_target` | ✅ 必填 | 审阅被扣住的回合。从不提供给客户端 |
| `gate_trigger` | `no_tool_call` | 触发审阅的条件:`no_tool_call`(执行模型第一次不带工具调用结束的回合)或 `pattern` |
| `gate_trigger_pattern` | 未设置 | `pattern` 触发器的正则表达式,按搜索而非锚定匹配。在 `pattern` 下必填且不能为空;在 `no_tool_call` 下设置它是启动错误 |
| `max_reviews` | `1` | 每个会话允许的审阅次数。至少为 `1`。没有 `x-claude-code-session-id` 的请求单独算作一个会话,因此没有会话的调用方之间不会共用同一份预算 |
| `gate_stall_turns` | `0` | 对话中的 assistant 回合数达到这个值时,审阅一轮作为任务中途的检查点。`0` 表示关闭 |
| `gate_min_tool_results` | `0` | `no_tool_call` 回合可被审阅之前,对话中至少需要的 tool result 数 |
| `advisor_max_tokens` | `2048` | 每次审阅的输出 token 上限。至少为 `1` |
| `advisor_temperature` | 未设置 | 审阅的采样温度。未设置时不写进审阅请求 |
| `transcript_max_chars` | `200000` | 发给审阅模型的对话记录上限;更长的会从中间截掉。至少为 `256` |
| `fail_open` | `true` | 审阅失败时提供被扣住的回合。设为 `false` 则改为以 `502` 让请求失败 —— 会话已用完 `max_judge_calls`、审阅根本没有发出时也是如此;失败的审阅仍按其结果计数(例如 `upstream_error`、`timeout`),被 `max_judge_calls` 拒绝的则计为 `budget_exhausted` |
| `reviewer_system_prompt` | 内置提示词 | 替换 APPROVE/REDO 审阅提示词 |
| `redo_feedback_prefix` | 内置提示词 | 替换回传给执行模型的 REDO 计划前面的那段文字 |

六个[每次调用的上限](#每次调用的上限)放在 `[models.router]` 上。
与 `advisor_target` 不同,`executor_target` 可以是 **passthrough** 路由。只要会话还有审阅
预算,执行模型的每一轮都会被扣住 —— 见[被扣住的回合](#被扣住的回合escalation-与-advisor)。

#### 被扣住的回合:escalation 与 advisor

**被扣住**(gated)的回合 —— 锁定前 escalation 的弱目标回合、由返回策略裁决的强目标回合,
或者会话仍有审阅预算时 advisor 的执行模型回合 —— 会先生成、扣住,等裁决出来之后才提供,响应头要到回放开始时才提交。其他
回合都和以前完全一样地流式返回。调用方的模式如何保持、什么算完整的回合、扣住要付出什么代价,
见[路由概览](/zh-cn/guides/routing/#被扣住的回合)。

`x-gateway-route-source` —— 以及 `shunt.router.decisions` 的 `source` 标签 —— 说明发生了
什么:

| 来源 | 条目 | 含义 | 送达方式 |
| :-- | :-- | :-- | :-- |
| `escalation_weak` | escalation | 裁判放行了弱目标回合:它拒绝升档,或者连续升档计数仍低于 `confirmations`。也包括强制返回后冷却期内未经裁决的回合 | 回放 |
| `escalation_latch` | escalation | 会话在这一轮或更早已被锁定,由强目标提供这一轮 | 实时 |
| `escalation_strong` | escalation | 有返回策略时,强目标回合被扣住并裁决。无论裁决如何都会提供 | 回放 |
| `escalation_fallback` | escalation | 弱目标回合失败,或在终止标记之前被切断,或其上游以超出上下文窗口为由拒绝,于是由强目标提供这一轮。有返回策略时,也包括被扣住的强目标回合在完成之前被切断、改由弱目标提供的情况。没有调用裁判 | 实时 |
| `classifier_fail_open` | escalation | 被扣住的回合(无论弱目标还是强目标)完成之后裁判失败,于是提供了该回合 | 回放 |
| `advisor_approve` | advisor | 执行模型回合经过审阅并被批准 | 回放 |
| `advisor_pass` | advisor | 执行模型回合未经审阅就被提供:它没有触发门控(例如以工具调用结束),或者没能预留到审阅 | 回放 |
| `advisor_fail_open` | advisor | 在完整的执行模型回合之后审阅失败,于是提供了这一轮 | 回放 |
| `advisor_redo` | advisor | 审阅模型给出 REDO。被丢弃的回合从未发出;这是执行模型的重跑 | 实时 |
| `advisor_exhausted` | advisor | 会话的 `max_reviews` 已用完,或者审阅模型的调用已失败三次(失败的调用会退还 `max_reviews`),执行模型不经缓冲直接流式返回 | 实时 |
| `gated_error` | 两者 | 被扣住的回合无法提供 —— 见下文 | 错误 |

**出错时:**

| 出错的环节 | `escalation` | `advisor` |
| :-- | :-- | :-- |
| 被扣住的回合越过某个 `gated_*` 上限,或在终止标记之前结束 | 在发送任何响应头之前丢弃,由强目标实时提供这一轮(`escalation_fallback`)。如果被扣住的是强目标回合,则由弱目标提供;该回合不计数,下一轮仍从 `strong_target` 开始 | 在发送任何响应头之前丢弃,请求以网关自有、Anthropic 错误形态的 `502` 失败(`gated_error`)。这既不是 REDO,也不是一次故障转移尝试 —— 上游已经以 `2xx` 作答 |
| 被扣住调用的上游以超出上下文窗口为由拒绝该回合:`error.message`(若消息中没有这些短语,则为整个原始正文,无论是否为 JSON)包含 `prompt is too long`、`maximum number of tokens`、`context window` 或 `context length` 的 `400` | 由强目标实时提供这一轮(`escalation_fallback`)。如果被扣住的是强目标回合,则原样转发(`gated_error`) | 原样转发(`gated_error`),以便客户端压缩上下文 |
| 被扣住调用的上游返回其他错误状态 | 与实时回合一样原样转发给客户端,并附带上游的 `retry-after`(`gated_error`)。`chatgpt_oauth` 账户池的账户全部耗尽时也是如此 | 原样转发(`gated_error`) |
| 在完整回合之后裁判或审阅失败 —— 超时、响应过大或无法解析、上游错误,或 `max_judge_calls` 用完 | 提供被扣住的回合(`classifier_fail_open`)。如果是强目标回合,还会计数,并让连续的返回裁决重新计数。轮到裁决、但开始时 `max_judge_calls` 已经用完的强目标回合不会被扣住,而是实时流式返回(`escalation_latch`),并计为 `budget_exhausted` | `fail_open = true` 时提供执行模型回合(`advisor_fail_open`);`fail_open = false` 时请求以网关自有的 `502` 失败(`gated_error`),`max_judge_calls` 拒绝审阅时也是如此 —— 失败的审阅仍按其结果计数(例如 `upstream_error`、`timeout`),被 `max_judge_calls` 拒绝的则计为 `budget_exhausted` |

#### `type = "auto"`

上游的阶段路由器预设:`picker = "efficient_first"` 与 `confidence_threshold = 0.5`,其余
阶段键全部取 shunt 的默认值。除 `type` 外它只接受两个目标;要设置其他阶段键,请改用
`type = "stage_router"`。这也包括 `[models.router.classifier]` 和每次调用的上限键 ——
预设不带裁判,在 `auto` 条目上写 classifier 表属于启动错误。

```toml
[[models]]
id = "claude-quick"

[models.router]
type = "auto"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `auto` |
| `capable_target` | ✅ 必填 | 同 `stage_router` |
| `efficient_target` | ✅ 必填 | 同 `stage_router` |

#### `type = "random"`

在两个或更多目标之间按权重分流,用于金丝雀发布。默认情况下,一个 Claude Code 会话会固定
落在同一路上。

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

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `random` |
| `targets` | ✅ 必填 | 参与分流的模型 id |
| `weights` | 均等 | 每个目标一个非负权重；`0` 表示停用该目标。每个权重都必须是有限值，其总和也必须是有限值 —— 总和溢出为无穷大的列表会在加载时被拒绝 |
| `seed` | `0` | 在 `session` 亲和下是哈希盐值，在 `request` 亲和下是抽取种子 |
| `affinity` | `session` | `session` 让一个会话固定在一路，`request` 每次请求都抽取 |

在 `affinity = "session"` 下,这一路是把 `sha256(seed ‖ model ‖ 会话 id)` 映射到权重区间得到
的;没有发送 `x-claude-code-session-id` 的请求单独做一次按权重的抽取。会话亲和是粘性,不是
访问控制。没有请求体的接口报告第一个权重为正的目标。见[路由概览](/zh-cn/guides/routing/#random)。

#### `type = "noop"`

完全不调用上游就作答:用调用方自己的模式合成一条空的终止助手消息。对 `stream: true` 是一段
合法的 SSE 序列(`message_start`、带 `stop_reason: "end_turn"` 的 `message_delta`、
`message_stop`),否则是一个 Message JSON 对象。`count_tokens` 返回 `input_tokens: 0`。这条
路由和其他路由一样要经过鉴权,所以它不是一个免鉴权的口子 —— 它是客户端接线的冒烟测试,不花
一个 token 就能验证整条入站链路。

```toml
[[models]]
id = "claude-noop"

[models.router]
type = "noop"
```

它只接受 `type` 一个键。

#### `type = "prefill_router"`

学习型路由器。上游的分类器给最近一轮文本用户消息打分,再从条目的目标中挑一个;它在本进程内
跑自己的模型,而不是向上游发一次裁判调用。

**只有这一种要挑构建。** `prefill_router` 只有在开启 `prefill-router` cargo feature 时才会
编译进来,而这个 feature **默认关闭**,发布流程也从不开启它 —— 所以发布二进制和 Homebrew
安装都没有它。请从源码构建:

```sh
cargo build --release --features prefill-router          # 需要看板就再加 ,ui
```

下面这段配置在任何构建里都能解析。不同的是加载:没有该 feature 的
二进制会加载失败,于是 `shunt check` 会报告出来,而不是让网关在缺少所配算法的情况下启动。
该 feature 错误会先于针对这张表的其他所有报错给出,因此按键校验(空目标、空的
`checkpoint`、不大于 0 的 `max_length` 或 `batch_size`)是开启该 feature 的构建才会报告的。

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

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | `prefill_router` |
| `targets` | ✅ 必填 | 可供选择的模型 id,按检查点的 head 顺序排列 |
| `checkpoint` | ✅ 必填 | 仅含张量的路由检查点路径;相对路径以进程的工作目录为基准解析 |
| `device` | 自动探测 | 运行路由器的 torch 设备 —— `cpu`、`cuda`、`cuda:0` |
| `cache_dir` | — | 编码器及其分词器使用的 Hugging Face 缓存目录 |
| `max_length` | `2048` | 编码器输入的最大 token 长度,超出的部分会被截断;必须大于 `0`,不填则沿用上游自己的默认值 |
| `batch_size` | `32` | 编码器每次 forward 最多处理的 prompt 数,必须大于 `0`,不填则沿用上游自己的默认值 |

**运维人员需要自备的东西。** 这个 feature 通过 PyO3 内嵌 Python,所以构建会链接 libpython,
运行中的网关需要在它内嵌的解释器里能 import `torch`、`transformers`、`numpy` 和
`accelerate`。构建时请把 `PYO3_PYTHON` 指向那个解释器(3.10 及以上,带共享 libpython),否则
PyO3 会用 `PATH` 上找到的第一个 `python3`。此外还需要一个路由检查点:Switchyard v0.5.0 不附带
检查点、导出器或编码器资源,所以获取或训练一个兼容的检查点是运维人员自己的事。两者缺一,网关
都会拒绝启动;热重载时遇到同样的问题则会拒绝这次重载,保持正在运行的配置不变:

```text
models entry <id> router type = "prefill_router" failed to load: <upstream error>
```

重载会重建路由器,而按会话的亲和关系就存在它里面,所以一次重载就会忘记每个会话原本落在哪个
目标上。

**准入在先。** 只有在 `[server.auth]` 与 gateway policy 的 `availableModels` 放行请求之后,路由器才会被驱动。
入站认证针对该条目命名的每一个目标,而不是它最终会选中的那一个,所以只要有任何一个目标会注入凭据,
调用方就必须认证;而 managed-model 策略只检查请求的 id,因此 `availableModels` 里写的是这个 id,
而不是它背后的目标。所以被其中任一道关卡拒绝的调用方都无法触发推理,也不会为它发来的会话 id
写入亲和关系。

前半句要当作条件来读。若某个条目的目标*全部*是直通的,它的 envelope 中任何一处都不注入凭据,
入站认证便无从要求,连匿名调用方也会被放行,并由它驱动路由器。若你要保护的正是这次驱动,
就给该条目配一个会注入凭据的目标;对全部直通的条目而言,`[server.auth]` 和 gateway 登录
都不能提供保护。

**一轮是怎么定下来的。** 交给算法的只有 `user` 和 `assistant` 两种角色,以及 `text` 和
`tool_result` 两种块。算法给最近一轮文本用户消息打分,并把所有块都是 `tool_result` 的消息
视为工具续跑而非新的人类发言。会话身份来自 `x-claude-code-session-id`,如果是被委派的子代理
还会读 `x-claude-code-agent-id`,因此续跑请求会复用这一轮的判定,不必重跑推理;两者都不发送的
调用方则回落到上游的规则 —— 对第一条用户消息取哈希。推理跑在阻塞工作线程上,每个条目同一时间
只做一次预测。`count_tokens` 探测也按同样的方式判定,续跑时命中的是亲和关系而不是一次推理。

`x-gateway-route-source`,以及 `shunt.router.decisions{algorithm="prefill_router"}` 上的
`source` 标签,会说明发生的是三者中的哪一种:

| 来源 | 含义 |
| :-- | :-- |
| `prefill` | 路由器决定了这一轮 —— 通过推理或会话亲和关系 |
| `prefill_fail_open` | 路由调用出错,请求转到默认目标:按上游的规则就是 `targets` 里的第一个 |
| `prefill_default` | 没有请求体的接口 —— `/v1/models` 发现、`GET /routes`、模型解析 —— 没有可打分的一轮,因此报告第一个目标 |

`GET /routes` 会以 `algorithm: "prefill_router"` 和它的目标列出该条目。
`shunt.stage_router.*` 指标仍然属于只看信号的路由器,不会新增 prefill 的行。

#### 校验

目标本身就是路由器、目标为空、阈值超出 `(0.0, 1.0]`、`recent_turn_window` 为 `0`、
路由器 **id** 以 `[1m]` 或 `[1M]` 结尾、其中一项带有路由器表的重复 `[[models]]` id、本次构建
尚未实现的 `type`，或同一条目同时声明了 `[models.upstream_model]`，都会导致启动错误。在 `prefill_router`
条目上，空的 `targets`、同一个目标写了两次、空的 `checkpoint`，以及为 `0` 的 `max_length`
或 `batch_size`，同样都会导致启动错误 —— 这些是开启该 feature 的构建才会报告的错误；没有
该 feature 的构建会在触及其中任何一项之前，先以缺少的 cargo feature 为由拒绝该条目。重复
目标也与其他所有目标比较一样，先去掉结尾的 `[1m]`/`[1M]` 提示再比较。不带
映射的两个条目本可共用同一个 id，但路由器指定的是路由策略而非发现元数据，重复会让一个 id
留下两份策略。目标 id 会先去掉结尾的 `[1m]` 或 `[1M]` 提示再比较，与路由的匹配方式一致；因此
只要目标解析到一个自带路由器的条目，无论两者的 `type` 是什么都会被拒绝，这正是把解析限制在
一跳之内的办法。[`[models.router.classifier]`](#modelsrouterclassifier可选) 的目标同样
受这条一跳规则约束，并且多两项检查：`classifier.base_threshold` 与
`confidence_threshold` 以完全相同的方式做范围校验；裁判目标不能解析到 passthrough 路由
—— 实际链路中包含 passthrough 上游的目标，在裁判调用剥离掉调用方凭证之后就无所凭依，
属于启动错误。`auth = "none"` 是可以接受的：不需要凭证的端点，和凭证丢失了的端点是两回事。
[每次调用的上限](#每次调用的上限)这六个键中任何一个为 `0`，都是会指明该键的启动错误。
以下四种情况
只发出警告而不会让加载失败，因为每一种都可能是运维人员的本意 —— 未匹配到任何显式路由
的目标（它仍会像其他未匹配的 id 一样经由 `server.default_provider` 解析，该警告现在覆盖
所有路由器 `type`）、解析到同一个
id 的 `capable_target` 与 `efficient_target`（有意把两个档位压到同一个模型上）、低于
`confidence_threshold` 的 `deescalate_threshold`（把下降方向变得更容易，这可能正是成本
优先的部署所需要的），以及写了路由器自身 id 的 `[[routes]]` 条目（该 id 的去向由路由器
决定，因此不会被查询）。仅仅是 id 以某个前缀开头的 `[[route_prefixes]]` 条目**不会**被
报告 —— 匹配该前缀的其他 id 仍由它处理。每条警告在每次加载时各输出一次；热重载
同样是一次加载，所以配置不改就会在每次重载时再次输出。

### `[models.subagents]`(可选)

面向 **被委派的工作** 的覆盖层,可以加在任意 `[[models]]` 条目上:带 `[models.upstream_model]`
映射的条目、带 `[models.router]` 表的条目,或者没有映射、经由 `[[routes]]` 解析的 id。请求
这个 id 的 `Task` 子 agent、hook agent 或 workflow 子 agent 会被分流到覆盖层的目标;父会话
自己的回合从不读这张表。见[子 agent 路由指南](/zh-cn/guides/subagents/)。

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

| 键 | 默认值 | 含义 |
| :-- | :-- | :-- |
| `type` | ✅ 必填 | 上面那种固定形态 `passthrough`,或由裁判挑选子任务目标的 [`llm_classifier`](#subagents-type--llm_classifier) |
| `target` | ✅ 必填(`passthrough`) | 当 `by_type` 没有为某一轮的 agent 类型指定模型时,这一轮被委派的请求去往的模型 id —— 没有发送 agent 类型头部时,所有被委派的回合也都去这里 |
| `by_type` | `{}` | agent 类型 → 模型 id,按 `x-claude-code-agent-type` 的字面值作键 |

**什么算被委派的工作**。`x-claude-code-request-class` 为 `subagent` 或 `workflow` 的请求;
该头部缺失时,则是带有非空 `x-claude-code-agent-id` 的请求。`main`、`compaction` 和
`auxiliary` 从不走这张覆盖层,要用上 `by_type` 需要客户端设置
`CLAUDE_CODE_GATEWAY_HINT_HEADERS=1` —— 见
[什么算被委派的工作](/zh-cn/guides/subagents/#什么算被委派的工作)。

**`by_type` 的键** 精确匹配,大小写也算在内,匹配对象是
[子 agent 路由指南](/zh-cn/guides/subagents/#passthrough-形态)中列出的
`x-claude-code-agent-type` 字面取值。空的键,或者带空白字符的键,会导致启动错误:它永远
不可能匹配上。

**目标** 都是普通的公开模型 id,并且受与路由器目标相同的一跳规则约束:`target` 和每个
`by_type` 取值在去掉结尾的 `[1m]`/`[1M]` 提示之后,都不能解析到一个自带 `[models.router]`
或 `[models.subagents]` 表的条目 —— 反过来,路由器的目标也不能解析到带这张覆盖层的条目。
空目标、以 `[1m]` 或 `[1M]` 结尾的被覆盖 id,以及两个条目中任一带这张表的重复 `[[models]]`
id,都会导致启动错误。未匹配到任何显式路由的目标只在加载时发出警告,与路由器目标一样,
并仍经由 `server.default_provider` 解析。

**不保存状态**。目标只由配置和请求的头部决定:没有会话固定、没有存储、不调用裁判。被分流
的一轮在 `x-gateway-route-source` 中报告:命中 `by_type` 时是 `subagent_type`,回退到
`target` 时是 `subagent`,并以 `algorithm = "subagents"` 计数。没有请求的接口从不解析覆盖层
分流到的目标,覆盖层自身也从不出现在 `GET /routes` 的 `routers` 数组里。

#### subagents `type = "llm_classifier"`

覆盖层的第二种形态:不再指定一个固定目标,而是由裁判读过被委派的任务之后,点名由哪个分组
来处理。这里只有 `mode = "custom"` —— `mode = "capability"` 会导致启动错误 —— 各个键就是
[上文](#type--llm_classifier)详细说明的 `custom` 模式的键。见
[子 agent 路由指南](/zh-cn/guides/subagents/#llm_classifier-形态)。

```toml
[models.subagents]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
classify_trigger = "new_session"
max_output_tokens = 64
prompt = """
为这项被委派的任务恰好挑选一个目标。

- 代码评审、批评、审计、正确性分析,选 "capable"。
- 实现、调研、讲解以及其他被委派的工作,选 "efficient"。

只返回符合响应 schema 的 JSON。
"""
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

有三条规则与 `[models.router]` 形态不同:

- **`classify_trigger` 默认是 `new_session`**,并且 `user_turn` 会被拒绝。
- **`message_hash_fallback` 必须是 `false`。** 这里的分类按 (会话, agent) 取键。
- **父会话从不被分类。** 不属于被委派工作的回合,都像这张表不存在一样解析该条目,也不会
  发出裁判调用。

六个[每次调用的上限](#每次调用的上限)放在这张表上,因为发起调用的正是它。裁判受与别处
相同的约束:一跳、不能是 passthrough 路由。

## `[decision_models.<name>]`(可选)

**决策模型**以固定选项中每一项的概率来回答路由器的问题。它只做裁决:从不回答回合,也不会出现在
`/v1/models` 中。只有 [`composite`](#type--composite) 路由器的裁判和
[`mode = "capability"` 的 `llm_classifier`](#type--llm_classifier) 的裁判可以指名它。用在
其他任何地方都会导致配置加载失败。它如何路由、会收到什么,见
[LLM 分类器指南](/zh-cn/guides/llm-classifier/#用决策模型做裁判)。

```toml
[decision_models.decide]
endpoint = "https://openrouter.ai/api/v1/decisions"
api_key_env = "DECISION_API_KEY"
model = "inception/mercury-decide:free"
```

| 键 | 必填 | 含义 |
| :-- | :-- | :-- |
| `endpoint` | ✅ | 服务决策路由的完整 URL。须为 `https`,或回环主机上的 `http`,且不含 userinfo |
| `api_key_env` | ✅ | 保存服务密钥的环境变量。每次调用时读取,并以 `Authorization: Bearer` 发送。名称中不能包含 `=` |
| `model` | ✅ | 发送给服务的模型名 |

裁判键里写 `<name>`,带不带 `[1m]` 提示均可。名字本身不能为空,不能以 `[1m]` 结尾,也不能与
provider 名称、`[[models]]` 的 id 或 `[[routes]]` 的 model 相同。服务必须使用 System One 格式。
对回环 `http` 端点的调用不经过主机代理,任何调用都不跟随重定向。

在[准入](/zh-cn/guides/routing/#裁判调用)时,决策模型按使用网关凭证的裁判处理。

### `decision` 表

在 `capability` 分类器上是 `[models.router.decision]`,在组合路由器上是
`[models.router.classifier.decision]`。可以省略。与聊天模型裁判并用时,即使为空也会导致配置
加载失败。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `cutoff` | `capability` 为 `0.6`,`composite` 为 `0.92` | 取 `0` 到 `1`。被比较的概率严格高于它时,该回合判为 capable |
| `instructions` | 内置指令 | 替换默认指令 |
| `choices` | `capable` 和 `efficient` | `{ id, description }` 数组。不能为空,id 不能重复 |
| `apply_cutoff_to` | `capable` | 用其概率与 `cutoff` 比较的选项。必须是某个选项的 id |

默认问题询问任务应当从强力模型开始,还是从高效模型开始,优先考虑整个任务的成功率,其次考虑总
成本。自定义的 `choices` 不含 `capable` 这个 id 时,需要设置 `apply_cutoff_to`:

```toml
# 在组合路由器上,写作 [models.router.classifier.decision]。
[models.router.decision]
cutoff = 0.7
instructions = "Pick the kind of model this task needs."
apply_cutoff_to = "hard"
choices = [
  { id = "hard", description = "The task needs the more capable model." },
  { id = "routine", description = "The efficient model can complete the task." },
]
```

[每次调用的上限](#每次调用的上限)中的 `judge_timeout_ms`、`judge_max_response_bytes` 和
`max_judge_calls` 适用于决策调用。

## `[store]`(可选)

用于保存池配额、网关 refresh token、支出限制及其审计记录的可选事务型存储,支持 SQLite 或 PostgreSQL。没有这个表时一切照旧:这三个子系统继续使用 JSON `state_path` 快照及其恢复路径。设置后,存储取代这些快照,已有快照只导入一次。完整行为见 [`docs/store.md`](https://github.com/pleaseai/shunt/blob/main/docs/store.md)(英文)。将已有快照迁移到存储的步骤见 [迁移到存储](/zh-cn/guides/store-migration/)。`[store]` 仅在重启后生效:配置重载时修改它会记录一条警告,重启后才会应用。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `backend` | —(必填) | `"sqlite"` 或 `"postgres"`。`"postgres"` 需要带 `store-postgres` Cargo feature 的构建:预构建的发布二进制包含它,`cargo build` 和 `cargo install` 不包含(需用 `--features store-postgres` 构建)。没有该 feature 时配置加载失败,错误信息会指出 feature 名称 |
| `url` | —(必填) | SQLite:文件路径(按原样使用),或 `sqlite:` / `sqlite://` URL(其路径会做百分号解码,因此 `sqlite:///data/my%20store.db` 打开的是 `/data/my store.db`);SQLite 的 `file:` URI、URL 查询选项(`?...`)和内存数据库会在加载配置时被拒绝。PostgreSQL:`postgres://` URL。Redacting secret —— 在诊断输出中显示为 `[redacted]`(见 [Secret 引用](#secret-引用)) |
| `max_connections` | `4` | PostgreSQL 连接池大小,至少为 `1`。SQLite 始终只用一个连接,设置此项会被拒绝 |
| `password_env` | 未设置 | 仅 PostgreSQL:保存密码的环境变量名。只在 URL 不含密码时使用(userinfo 和 `?password=` 都没有)。需要它但变量未设置或为空时,启动失败 |
| `allow_insecure_remote_tls` | `false` | 允许不是 `localhost`、回环 IP 或 unix 套接字的 PostgreSQL 主机不带 `sslmode=verify-full`。会记录一条警告 |
| `hold_stale_seconds` | `30` | 超过这么多秒没有心跳,实例 hold 就变为 stale,下一个进程可以接管。至少为 `3`;持有者每 `hold_stale_seconds / 3` 秒续期一次 |

**TLS 规则。** 非回环的 PostgreSQL 主机必须在 URL 中带 `sslmode=verify-full`,除非设置了 `allow_insecure_remote_tls = true`,否则配置加载(以及 `shunt check`)会失败。该规则依据 sqlx 从 URL 解析出的主机和 `sslmode` 判定,因此 `?host=`、`?hostaddr=` 无法绕过。TLS 客户端用内置的 Mozilla 根证书集验证,而不是操作系统的证书库;使用私有 CA 时,请在 URL 中加上 `sslrootcert=/path/ca.pem`。

**SQLite 文件。** 文件不存在时,启动时以 `0600` 权限创建(`-wal` 和 `-shm` 辅助文件继承该权限);已有文件的权限保持不变。shunt 以 WAL 模式打开一个连接。

**持久性。** 支出限制和网关 refresh token 在 admin API 调用或 token 响应返回之前同步写入。池配额采用 write-behind:每 15 秒写入一次,并在正常关闭时再写一次,因此硬崩溃最多会丢失最近 15 秒的配额;配额会从上游响应中重新得出。

**只导入一次。** 首次启动时,池、网关(已配置 `[server.gateway]`)和支出(已配置 `[server.spend]`)的快照会按各自的 `state_path`(网关和支出使用默认路径)复制进存储,每个子系统一个事务,并同时写入一条导入记录。已有记录的子系统不会再次导入,即使其数据后来被删除;之后才出现的快照会被忽略。shunt 不会修改快照,只会在已导入的快照旁写一个 `<state_path>.imported` 附属文件。格式错误或版本不匹配的快照会让启动失败,错误中会指出子系统和文件,且该子系统不导入任何内容。挂载存储后,`state_path` 只是导入来源。

**回退。** 导入是复制,不是同步。之后移除 `[store]`,会从导入时刻的快照启动,可能让此后在存储中撤销的会话重新生效,并撤销在存储中所做的支出限制修改。无存储的启动若读到与已导入内容完全相同的快照,会记录一条相应的警告;该次启动重写文件后警告即停止。

**每个存储一个进程。** 存储带有实例 hold。对一个 hold 仍有效的存储再运行第二个 `shunt run`,会以非零状态退出,并指出持有者(`{HOSTNAME}:{pid}`)以及距上次续期过去了多久。在 PostgreSQL 上,若一个未结束的事务(通常来自客户端已断开的后端)占着 hold 行,使第二个进程在 5 秒内拿不到该行的锁,则该进程改为以 lock timeout 错误退出。超过 `hold_stale_seconds` 未续期的 hold 会被接管,接管会记入日志,因此崩溃后重启最多可能被拒绝这么长时间。运行中的进程发现 hold 被夺走后,会拒绝之后的存储写入,但继续处理代理请求。正常关闭时释放 hold。

**存储写入失败时。** 代理路径从不等待存储。无法写入的 admin 支出限制修改会返回与以往相同的 Anthropic 格式 `500`,且不会产生任何变更。在网关 `/oauth/token` 端点上,签发 token(device grant)或轮换 refresh token 无法写入时,会返回带 `Cache-Control: no-store` 的 `503` `{"error":"temporarily_unavailable"}`,并回滚此次轮换,客户端重试即可成功;如果 device-grant 签发是在 grant 已被消耗之后失败的,该用户需要重新登录。对已轮换 token 的重放(replay)仍返回 `401` `invalid_grant`,其 family 保持已撤销状态;如果存储无法记录这次撤销,则会在下一次成功的存储写入或下一次 15 秒刷新时写入,若在此之前进程崩溃则会丢失。每次写入失败都会使 `shunt.store.write_failures` 计数器(`subsystem` = `pool`、`spend` 或 `gateway`)加一。

**`shunt check`。** 有 `[store]` 时,[`shunt check`](/zh-cn/reference/cli/#shunt-check) 以只读方式打开存储并报告其 schema 版本;不会执行迁移、修改数据库,也不会创建不存在的 SQLite 文件(检查 WAL 模式的数据库时,SQLite 可能会创建或删除 `-wal` / `-shm` 辅助文件)。

**安全。** 存储中保存着 refresh token 的哈希(SHA-256,不保存原始 token)、每个 token 所签发给的身份,以及支出审计记录,请限制对数据库的访问和备份。

```toml
# SQLite(始终可用)
[store]
backend = "sqlite"
url = "/var/lib/shunt/shunt.db"

# PostgreSQL(需要 store-postgres feature)
# [store]
# backend = "postgres"
# url = "postgres://shunt@db.example.com:5432/shunt?sslmode=verify-full"
# password_env = "SHUNT_STORE_PASSWORD"
# max_connections = 4
```

## `[sentry]`(可选)

可选启用的错误上报,发送到你自己的 Sentry 项目。未设置 `dsn` 时关闭;与 `[otel]` 相互独立。上报网关自身的诊断信息 — 致命的网关启动/服务错误、panic 和 `error` 级日志事件(`warn`/`info` 作为 breadcrumb,仅含消息)— 此外,只要设置了 `dsn`,每当上游提供方本身返回失败响应时都会无条件发送一个错误/警告事件:5xx 响应对应 `error`,429/529(限流/过载)对应 `warning`,并且仅附带 `model`、`provider`、`upstream_status` 三个标签。请求/响应正文、头部和凭证永远不会发送。指标和 tracing 各自是进一步的独立可选项。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `dsn` | — | Sentry 项目 DSN。留空则关闭;无效 DSN 为启动错误。Redacting secret —— 在诊断输出中显示为 `[redacted]`(见 [Secret 引用](#secret-引用))。 |
| `environment` | — | 上报事件上的可选 environment 标签 |
| `metrics` | `false` | 同时发送用量指标 — OpenTelemetry 指南中列出的 gateway 指标序列(仅聚合值) |
| `traces_sample_rate` | `0.0` | 同时发送性能 trace:每个请求的 span 成为一个 Sentry 事务,按 `[0.0, 1.0]` 范围内的该比率做头部采样。`0.0` 完全不发送 span;超出范围为启动错误。 |
| `include_session_id` | `false` | 在发送给 Sentry 的请求 span 上附加客户端会话 id |

## `[otel]`(可选)

可选启用的 OpenTelemetry(OTLP/HTTP)导出,将 trace、指标与日志发送到你自己的 collector([详情](/zh-cn/guides/opentelemetry/))。未设置 `endpoint` 时关闭;与 Sentry 相互独立。

| 键 | 默认 | 含义 |
| :-- | :-- | :-- |
| `endpoint` | — | OTLP/HTTP 基础 URL(例如 `http://localhost:4318`);shunt 会追加 `/v1/{traces,metrics,logs}`。留空则关闭;非 `http(s)` 的 URL 为启动错误。 |
| `service_name` | `shunt` | `service.name` 资源属性(优先于 `OTEL_SERVICE_NAME`) |
| `environment` | — | 可选:`deployment.environment.name` |
| `sample_ratio` | `1.0` | `[0.0, 1.0]` 范围内基于 head 的 trace 采样;超出范围为启动错误 |
| `traces` | `true` | 导出每次请求的 `proxy_request` span |
| `metrics` | `true` | 导出 OpenTelemetry 指南中列出的 gateway 指标序列 |
| `logs` | `true` | 导出 `tracing` 日志事件(stderr 日志不受影响) |
| `include_session_id` | `false` | 将客户端 session id 附加到请求 span |

## `[otel.headers]`(可选)

附加到每个 OTLP 请求的 header(例如托管 collector 的令牌)。会合并到标准 `OTEL_EXPORTER_OTLP_HEADERS` 之下。每个 header 值都是 redacting secret 类型,在诊断输出中显示为 `[redacted]`(见 [Secret 引用](#secret-引用))。

| 键 | 含义 |
| :-- | :-- |
| 任意 | header 名称 → 值,例如 `authorization = "Bearer <token>"` |

## 路由优先级

在委派的回合中，匹配的 `[models.subagents]` 覆盖层 → 匹配的 `[models.router]` 条目 → 匹配的 `[models.upstream_model]` 条目 → 精确 `[[routes]]` 匹配 → `[[route_prefixes]]` 前缀匹配 → `server.default_provider`。

覆盖层排在最前，且仅对委派的工作生效：指向带覆盖层 id 的 `Task` 子请求，会在该条目自身的
路由器或映射被查询之前转向覆盖层的目标；而父会话自身的回合，以及 `compaction` 与
`auxiliary` 回合，都会当这张表不存在来解析该条目。下面这条链，正是这些回合以及所有不带
覆盖层的 id 所要解析的路径。

路由器排在其次，是因为它在 `[[models]]` 条目本身上完成匹配：指向带路由器 id 的请求由路由器
应答，路由器选定档位后再把**那个目标**交给其余的解析链。因此 `[[routes]]` 或
条目应当写目标，而不是路由器 id。写了路由器 id 的精确条目永远不会被查询，并会在加载时
发出警告。`[[route_prefixes]]` 条目不受影响：路由器只从该前缀中取走自己的 id。
