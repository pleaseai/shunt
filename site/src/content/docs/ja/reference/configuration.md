---
title: 設定リファレンス
description: すべての shunt.toml キー — server、providers、routes、models。
---

ファイルの場所、優先順位、注釈付きの例については [Configuration](/ja/guides/configuration/) を参照してください。完全なテンプレート: [`shunt.toml.example`](https://github.com/pleaseai/shunt/blob/main/shunt.toml.example)。

## Secret 参照

設定ファイルの文字列値は、リテラルの代わりに `${VAR}` または `${file:/絶対/パス}` として書けます。`${VAR}` は環境変数 `VAR` の値に置き換わり、`"Bearer ${TOKEN}"` のようにより長い文字列に埋め込むこともできます(変数が未定義だと設定の読み込みは失敗します)。`${file:/絶対/パス}` は指定したファイルの内容(トリム済み)に置き換わり、パスは絶対パスでなければならず、フィールドの値全体でなければなりません — 他の文字列に埋め込むことはできません(ファイルが読み取れない、パスが相対パスである、または他の文字列に埋め込まれている場合、設定の読み込みは失敗します)。`$${` はリテラルの `${` にエスケープされます。解決は再帰的ではありません — 解決済みの値は再スキャンされません。この置換は設定ファイルにのみ適用され、`SHUNT_*` 環境変数オーバーライドはそのまま使われます。起動時、`shunt check`、[ホットリロード](https://github.com/pleaseai/shunt/blob/main/docs/config-reload.md)(SIGHUP とファイル監視)を含む設定の読み込みのたびに再実行されるため、`${file:}` で参照したシークレットはファイルを書き換えてリロードをトリガーするだけで、再起動なしにローテーションできます。ただし、ローテーションした値が実際に反映されるかどうかは、そのフィールド自身のリロード動作に従います。`[sentry]` と `[otel]` は起動時に一度だけ初期化されるため、この 2 つのセクションのシークレットをローテーションしても設定が更新されるだけで、反映するには再起動が必要です。

`[sentry] dsn`、`[otel.headers]` の値、`[server.gateway.telemetry] forward_to[].headers` の値、`[server.gateway.session] jwt_secret`、`[server.auth.exchange] signing_secret`、そして `[[server.admin.write_keys]]`・`[[server.admin.read_keys]]` 各エントリーの `key` — この 7 つのフィールドパスは redacting secret 型として扱われ、診断出力では `[redacted]` と表示されます。前の 5 つはリテラル値を書いても以前とまったく同じように動作し、リテラルを保持している場合、shunt は設定を読み込むたびに(起動時とホットリロードのたびに)該当するフィールドパスのみを(値は決して含めずに)知らせる勧告的な警告を 1 回記録します。管理キー配列の 2 つは例外で、リテラルを書くと警告ではなく**設定の読み込み自体が失敗**します。

既存の `tokens_env`、`jwt_secret_env`、`client_secret_env`、`api_key_env`、`users_env`、`token_env`、`tokens_file` フィールドはこの変更の影響を受けず、引き続き環境変数(`tokens_file` の場合はファイルパス)を指します(`jwt_secret_env` は別途 [`session.jwt_secret`](#servergatewaysessionオプション) に置き換えられ deprecated です)。

## `[server]`

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `bind` | `127.0.0.1:3001` | shunt がリッスンするアドレス |
| `default_provider` | `anthropic` | マッチするルートがないモデルのプロバイダー |
| `shutdown_timeout_seconds` | `30` | 最初の SIGTERM/SIGINT 後、実行中の HTTP/SSE/WebSocket をドレインしてから残りをキャンセルするまでの秒数。`1`–`3600` が必須で、変更後は再起動が必要です |
| `max_concurrent_requests` | `1024` | レスポンスボディの完了まで実行中として数えるインバウンドリクエストの最大数。超過したリクエストはキューに入れず、即座に `503` と `Retry-After: 1` で拒否します。`0` で制限を無効化でき、`/` と `/health` は対象外です。このキーを変更した後は再起動が必要です |
| `sse_keepalive_seconds` | `30` | SSE `ping` が注入されるまでのアイドル秒数。`0` で無効化（[詳細](/ja/guides/shared-gateway/#sse-キープアライブ-ping)） |

## HTTP チューニングテーブル

`[server.access_control]` は `allow_cidrs = []`、`deny_cidrs = []`、`trust_forwarded_for = false` を提供します。deny が先に評価され、`/` と `/health` にも適用されます。allow リストが空でなければデフォルト拒否になりますが、この 2 つのヘルスパスは allow チェックだけを免除されます。転送ヘッダーは、クライアント指定値を上書きする信頼済みプロキシの背後でのみ信頼してください。変更には再起動が必要です。

この `trust_forwarded_for` 設定は `[server.gateway] trust_forwarded_for` とは独立しています。access-control の設定は CIDR の許可・拒否ルールとトークン交換の失敗制限（`[server.rate_limits.exchange_failure]`）のクライアントアドレスを決め、gateway の設定はデバイスフローのレート制限だけに適用され、トークン交換には影響しません。両方のサーフェスを信頼済みリバースプロキシの背後で運用する場合は、両方の設定を有効にしてください。一方だけを設定すると、もう一方のサーフェスは引き続きソケットのピアアドレスを使用します。

`[server.limits]` の `max_request_bytes` は Anthropic Messages とインバウンド Codex Responses のリクエストボディに適用され、デフォルトは `33554432`（32 MiB）です。超過時は `413` を返します。その他のゲートウェイ、管理、テレメトリ、分析ルートでは、エンドポイント固有のボディ制限が維持されます。`max_request_header_bytes` と `max_url_length` はデフォルト未設定で、それぞれ `431` と `414` を返します。ヘッダーサイズは、解析済みの全ヘッダーについて名前と値の長さを合計した値です。ボディ制限はホットリロードされますが、ヘッダーと URL の制限には再起動が必要です。

`[server.timeouts] upstream_ttfb_ms` はデフォルト `120000` で、`0` で無効化します。推論アップストリームの HTTP レスポンスヘッダー待ちだけを制限するため、レスポンスボディと長時間の SSE ストリームには全体時間制限を設定しません。SSE レスポンスをまだコミットしていないリクエストは `504 timeout_error` を返し、コミット済みストリーミングリクエストは同じエンベロープを持つ 1 つのターミナル SSE `error` イベントとしてタイムアウトを通知します — タイムアウトがチェーンを進めることは決してありません。Anthropic Messages、OpenAI Responses HTTP（WebSocket フォールバックを含む）、Gemini HTTP、インバウンド Codex Responses パススルーを対象とし、Codex WebSocket、Cursor、Antigravity、補助 HTTP 呼び出しは対象外です。

`[server.rate_limits.device_authorization]` のデフォルトは `max = 30`、`window_seconds = 600`、`[server.rate_limits.device_verify]` は `max = 10`、`window_seconds = 600` です。2 つの per-IP 制限は独立し、`[server.gateway]` がなければ無効です。変更には再起動が必要です。

`POST /v1/oauth/token` にはオプションのテーブルが 2 つあり、それぞれデフォルトとフィールド単位でマージされます（`max` だけ設定するとデフォルトのウィンドウが保たれます）。`max` と `window_seconds` は 0 より大きくなければならないため、制限を無効にはできません。`[server.rate_limits.exchange]`（デフォルト `max = 60`、`window_seconds = 600`）は、検証済み ID ごとの成功した交換回数を制限します。ID は一致する `[[server.auth.jwt]]` エントリが抽出した値（identity claim）で、エントリごとに数えます。同じ issuer の 2 つのエントリは別々に、同じアドレスの 2 つの ID も別々に数えます。`[server.rate_limits.exchange_failure]`（デフォルト `max = 10`、`window_seconds = 600`）は、クライアントアドレスごとの失敗した試行を制限します。誤った `Content-Type`、読み取れない・大きすぎる・不正な形式のボディ、誤ったフィールド型や `assertion` の欠落、未対応の `grant_type`、オプトインしたどのエントリも検証できない assertion（`400` と `401`）が失敗として数えられます。成功した交換、key set を取得できなかったことによる `503`、ID 制限の `429` は数えません。アドレスが制限を超えると、ボディの読み取りや assertion の検証より前にリクエストが拒否され、有効な assertion でも同じです。2 つのテーブルは、`[server.gateway]` の有無にかかわらず `[server.auth.exchange]` が設定されていれば適用されます。

どちらの制限を超えても `429` と本文 `{"error":"slow_down","error_description":"Too many requests. Wait before retrying."}` を返し、`Retry-After` にそのキーのウィンドウがリセットされるまでの整数秒、`Cache-Control: no-store` を付けます。2 つの制限の本文は同一で、違いうるのは `Retry-After` だけです。クライアントアドレスは TCP ピアで、`[server.access_control] trust_forwarded_for` が `true` のときは最初の `X-Forwarded-For` の値、次に `X-Real-IP` です（`[server.gateway] trust_forwarded_for` は影響せず、転送された `ip:port` は IP でキーが決まります）。失敗は応答時に数えられるため、上限に達した時点で処理中の同一アドレスのリクエストはそのまま完了し、以後のリクエストは拒否されます。カウンターはメモリ上のみで再起動すると失われ、各リミッターは最大 4,096 個のキーを追跡してアイドルなキーを掃除します。容量がいっぱいのとき、新しい ID は `429` で拒否され、新しいアドレスは有効な assertion の交換を続けられますが、その失敗は追跡されずに `429` で応答されます。拒否されたキーには自身のウィンドウがないため、容量による拒否では `Retry-After` にウィンドウ全体の長さを設定します。リミッターは起動時に作られるため、値を変更するには再起動が必要です。エラー表は[エンドポイント](/ja/reference/endpoints/)を参照してください。

## `[server.auth]`（オプション）

このテーブルの存在がインバウンドのクライアントトークン認証を有効化します（[詳細](/ja/guides/shared-gateway/)）。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `header` | `x-shunt-token` | クライアントトークンを運ぶヘッダー |
| `tokens_env` | `SHUNT_CLIENT_TOKENS` | カンマ区切りの `name:token` ペアを保持する環境変数 |
| `jwt_header` | 未設定 | インバウンド Codex エンドポイント（と Codex 形式のモデル検出）が IdP の JWT を追加で読むヘッダー。Codex `gateway_oauth` の `delivery.kind = "header"` 用 |
| `jwt_cookie` | 未設定 | インバウンド Codex エンドポイント（と Codex 形式のモデル検出）が IdP の JWT を追加で読む Cookie。`delivery.kind = "cookie"` 用 |

指定された環境変数には 1 つ以上の認証情報が必要です。例: `SHUNT_CLIENT_TOKENS="alice:<token>,bob:<token>"`。テーブルが存在するのに変数が未設定・空・不正な場合、起動はフェイルクローズします。ゲートされるルート（マッピングされた `/v1/messages` 推論と `GET /v1/models` discovery）は、設定されたヘッダー、`Authorization: Bearer`、`x-api-key` のいずれでもトークンを受け付けます — 複数のスロットに有効なトークンがある場合は専用ヘッダーが優先されます。

`tokens_env` の値も、他の設定ファイル文字列と同様に `${VAR}` / `${file:...}` で書けます([Secret 参照](#secret-参照)を参照)。shunt がトークンを読み取る環境変数名を指す点は変わりません。

インバウンド認証が設定されていない場合（このテーブルも `[server.gateway]` ログインもない場合）、認証情報を注入するルートはクロスオリジンリクエストを `403 permission_error` で拒否します。`Sec-Fetch-Site` がある場合はこれを優先し、`same-origin` と `none` のみ許可します。そのため、`Host` を書き換えるリバースプロキシの背後でも、クロスオリジン保護を弱めずに同一オリジンのブラウザリクエストを許可できます。`Sec-Fetch-Site` がない場合は `Origin` と `Host` を比較するため、そのようなプロキシは `Sec-Fetch-Site` を保持する必要があります。ブラウザがこのヘッダーを送るのは HTTPS またはループバックのアドレスに対してだけなので、それ以外のアドレスの shunt に通常の `http://` で送られるリクエストには常にこの比較が使われます。その構成でプロキシが `Host` を書き換えると、同一オリジンのリクエストも `403` で拒否されます。元の `Host` を転送するようにプロキシを設定してください。インバウンドの Codex ルートは、このテーブルがない場合に同じリクエストを OpenAI 形式の `403 forbidden` で拒否します。`Origin` を送らない非ブラウザクライアントには影響しません。インバウンド認証が設定されている場合、このチェックは適用されません。別のオリジンから shunt を呼び出すブラウザアプリには `[server.auth]` が必要です。設定にかかわらず、shunt はリクエストをアップストリームへ転送する前に `Origin`、`Referer`、`Sec-Fetch-*` を削除します。

### `[[server.auth.jwt]]`（オプション）

インバウンド認証情報の 2 つ目の種類を追加するテーブル配列です。外部 identity provider が発行した JWT を、shunt は発行元の鍵セットで**検証します**。この経路で shunt は独自のトークンを発行しません — ログインフローもセッションストアも署名 secret もありません。ただし、エントリを[ワークロードトークン交換](#serverauthexchangeオプション)にオプトインした場合は例外です。クライアントの設定は静的トークンと同じ（base URL と bearer）なので、`[server.gateway]` ログインと違って Claude Code を gateway provider モードに入れず、そのモードで無効化されるクライアント機能も失いません。[動作仕様](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md)を参照してください。

```toml
[server.auth]
tokens_env = "SHUNT_CLIENT_TOKENS"   # JWT issuer を設定したら任意

[[server.auth.jwt]]
issuer = "https://accounts.google.com"
audience = ["<shunt 専用の client id>"]
email_domains = ["example.com"]

# ワークロード ID: GitHub Actions の OIDC トークンには email がありません
[[server.auth.jwt]]
issuer = "https://token.actions.githubusercontent.com"
audience = ["https://shunt.example.com"]
require = { repository_owner_id = "1234567", repository_id = ["7654321"] }
identity_claim = "repository"
```

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `issuer` | 必須 | `iss` の完全一致。HTTPS 必須（`localhost` と `127.0.0.1` のみ HTTP 可）、パスは可 |
| `audience` | 必須 | 受け入れる `aud` 値。文字列または配列 |
| `email_domains` | `[]` | 大文字小文字を区別しないドメイン。最後の `@` の後ろの部分と**完全一致**で、サフィックス一致ではない |
| `allowed_emails` | `[]` | 大文字小文字を区別しない完全なメールアドレス |
| `require` | `{}` | クレーム名 → 文字列または文字列配列のテーブル。列挙した各クレームはトップレベルの JSON **文字列**で、いずれかの値と完全一致（大文字小文字を区別）する必要がある。クレーム間は AND。`email` を持たないワークロード issuer 向け |
| `subject_prefix` | `[]` | 文字列または配列。設定すると `sub` がいずれかで始まる必要がある（大文字小文字を区別）。区切り文字で終えること — 例: `repo:pleaseai/`（`repo:pleaseai` は `pleaseai-evil` にも一致する）。GitHub の `sub` 形式はリポジトリの作成時期と管理者の設定によって変わるため、ID クレームに対する `require` を優先すること |
| `identity_claim` | `email` | 文字列値（空でなく 256 バイト以下）が呼び出し元 identity になるクレーム。エントリに `email_domains`/`allowed_emails` がない場合は必須。`sub` ではなく `repository` のように長さが限られたクレームを選ぶ。identity には issuer の接頭辞が付かないため、静的クライアント名や他のエントリの identity と値が同じだと、使用量と spend で同じ呼び出し元として扱われる。`actor` のような単純なユーザー名クレームは避けること |
| `algorithms` | `["RS256"]` | 受け入れる署名アルゴリズム。非対称のみ |
| `authorized_parties` | `audience` | `azp` クレームが存在する場合に受け入れる値 |
| `clock_skew_seconds` | `0` | `exp` と `nbf` に適用する許容誤差 |
| `max_token_age_seconds` | `3600` | `exp - iat` がこれを超えたら拒否 |
| `jwks_url` | discovery | discovery ドキュメントを提供しない issuer 向けの明示的な JWKS エンドポイント |
| `exchange` | `false` | このエントリを[ワークロードトークン交換](#serverauthexchangeオプション)にオプトインする。`[server.auth.exchange]` が必要 |

各エントリには `issuer`、`audience`、そして認可ルールが最低 1 つ必要です: `email_domains`/`allowed_emails` の値、`aud`・`iss` 以外のクレームを指定した `require` テーブル（この 2 つは shunt がすでに行う検査の繰り返しにすぎません）、または `subject_prefix`。`audience` だけでは認可ルールになりません — issuer によっては呼び出し側が自分で audience を選べるからです（任意の GitHub リポジトリが任意の `aud` でトークンを発行できます）。メールルールのないエントリは `identity_claim` も設定する必要があります。設定されたすべてのグループ（メールルール、`require`、`subject_prefix`）を通過する必要があります。`email_verified = true` は、エントリにメールルールがある場合、identity クレームが `email` の場合、または `require` が `email` を指定している場合に強制され、それ以外のエントリは `email` を読みません。`algorithms` に対称アルゴリズムや未知の値がある場合、また `issuer` が `[server.gateway]` の `public_url` と同じ場合も、起動は fail closed します。両方の検証器が同じ bearer スロットを読むため、issuer が重なるとトークンの所有権が評価順に左右されます。

エントリが 1 つでもあれば `tokens_env` は空でも構いません — 認証をすべて IdP に任せるデプロイには設定すべき静的トークンがありません。トークンリストもエントリもない場合、`[server.auth]` は従来どおり起動に失敗します。

JWT は `Authorization: Bearer` で受け付けます。これは Claude Code がすでに `ANTHROPIC_AUTH_TOKEN` を送っているスロットです。インバウンド Codex エンドポイントと Codex 形式のモデル検出に限り、後述の任意スロット `jwt_header` と `jwt_cookie` でも受け付けます。設定された `header` や `x-api-key` から JWT を読むことはありません。ゲートされたルートでは、まず静的トークン、そのルートが受け付ける場合は gateway JWT、次に `iss` で JWT エントリの順に確認します。検証はアルゴリズムを config で固定し（トークンヘッダーの `alg` が選ぶことはありません）、`kid` を必須とし、`exp`/`nbf`、`aud`、`azp`、`exp - iat`、設定された `require`/`subject_prefix` オペレーター、メール許可リスト、およびエントリが `email` を読む場合は `email_verified = true` を確認します。検証済みの identity クレーム（デフォルトはメール）がログと使用量の帰属における呼び出し元 identity になり、256 バイトを超える値は切り詰めずに拒否します。ゲートされるルートは `[server.auth]` がすでに保護しているルートです: 認証情報を注入する `/v1/messages` と `/v1/messages/count_tokens`、`GET /v1/models`、`GET /usage`、`GET /api/oauth/usage`（loopback 以外のみ）、そしてインバウンド Codex エンドポイント（HTTP、WebSocket、analytics）。

key set は issuer ごとに初回使用時に遅延取得されるため、IdP に到達できなくても起動を妨げません。キャッシュした key set を信頼するのは最大 5 分で、その後は次のリクエストが再取得を試みます（60 秒の再取得下限が適用されます）。再取得に成功すると key set を丸ごと置き換えるため、issuer が取り下げた鍵は約 5 分以内に検証に使われなくなります。再取得に失敗した場合は、IdP の障害が全面停止に広がらないよう期限切れの key set を使い続け、discovery 自体が失敗したときは最後に発見した `jwks_uri` を代わりに試します。config reload は、エントリの `issuer` と `jwks_url` がどちらも変わらない場合に限りキャッシュ済みの鍵を保持します。未知の `kid` は key set あたり 60 秒のウィンドウで最大 1 回しか再取得を起こしません。どのエントリでも検証できなかったトークンは `401`、検証できたエントリがなく、トークンの issuer に一致するエントリのうちキャッシュ済みの key set がなく取得にも失敗したものがある場合は **`503`** です — IdP の障害が不正な認証情報として報告されることはありません。

shunt は失効状態を保持しないため、有効なトークンは期限まで使えます。その範囲を制限するのが `max_token_age_seconds` で、issuer は分単位の寿命のトークンを発行すべきです。許可リストからドメインやアドレスを削除した場合は次のリクエストから反映されます。

### `[server.auth.exchange]`（オプション）

ワークロードが、検証済みの JWT を shunt 自身が署名する有効期間の短いトークンに交換できるようにします。実行の間ずっと新しい IdP トークンを持てないクライアント（たとえば AWF sidecar の背後の GitHub Agentic Workflows）が、ゲートウェイを呼び続けられます。`POST /v1/oauth/token` を追加します。shunt がすでに信頼している ID の有効期間を延ばすだけで、同じ JWT を直接使った場合に認可されない呼び出し元を認可することはありません。既定では未設定で、その場合このルートは `404` を返します。[動作仕様](https://github.com/pleaseai/shunt/blob/main/docs/inbound-jwt-auth.md)と [GitHub Actions ガイド](/ja/guides/github-actions-oidc/#github-agentic-workflows-gh-aw)を参照してください。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `signing_secret` | 必須 | 32 バイト以上の HS256 署名 secret。文字列 1 つ、またはローテーション用の配列で、先頭が署名し、すべての要素が検証します。`Secret` 型のフィールドで、[`[server.gateway.session] jwt_secret`](#servergatewaysessionオプション) と構文が同じです |
| `max_ttl_seconds` | `3600` | 発行トークンの有効期間で、エンドポイントが返す `expires_in`。0 より大きくする必要があります。assertion 自身の有効期間とは無関係です。短く保ってください — トークンがその背後の ID より長く生き残る期間の上限になります。ただし gh-aw では 300 秒より十分大きくしてください。それ以下では AWF sidecar がトークンを受け取るたびにすぐ交換し直します |

エンドポイントが試すのは `exchange = true` の `[[server.auth.jwt]]` エントリだけで、assertion は同じ JWT を `Authorization: Bearer` で送った場合とまったく同じようにそのエントリで検証されます。起動と `shunt check` は次の場合に失敗します: このテーブルなしの `exchange = true`（メッセージがエントリを示す）、オプトインしたエントリがないこのテーブル、空の `signing_secret` リスト、32 バイト未満の secret（メッセージがインデックスを示す）、`max_ttl_seconds = 0`、`[server.gateway]` のセッション署名 secret と同じ secret（2 つのトークン系列は secret を共有してはいけません）、`issuer` が `urn:shunt:workload-exchange` のエントリ（予約済み）。

ルートは起動時にこのテーブルがあるときだけ登録されるため、追加には再起動が必要で、リロードでテーブルを削除するとルートは `404` になります。それ以外はすべてホットリロードされます。

発行されたトークンは、`[[server.auth.jwt]]` の JWT を受け付けるすべてのルート（`/v1/messages`、`count_tokens`、モデル検出、`GET /usage`、`GET /api/oauth/usage`、インバウンド Codex エンドポイント）で `Authorization: Bearer` としてのみ受け付けられ、JWT を直接使った場合と同じ ID、使用量、spend の主体として扱われます。`x-api-key`、`[server.auth]` の `header`、`jwt_header`、`jwt_cookie` からは読まれず、管理画面、spend Admin API、テレメトリ取り込みは認証しません。両方ある場合は静的トークンが優先されます。shunt は発行されたトークンを、状態にかかわらず上流へ転送しません。

発行されたトークンは、assertion を検証したエントリに紐づきます。そのエントリの `issuer`、`audience`、`algorithms`、`authorized_parties`、`email_domains`、`allowed_emails`、`require`、`subject_prefix`、`identity_claim` のフィンガープリントを持ちます（`jwks_url`、`clock_skew_seconds`、`max_token_age_seconds` は対象外）。エントリの削除、`exchange = true` の解除、これらのルールの変更、そのトークンを検証できる署名 secret をすべて外すことのいずれでも、すでに発行されたトークンは次のホットリロードで拒否されます。オプトインしたエントリがそれ 1 つだけなら、同じ編集で `[server.auth.exchange]` も削除してください。オプトインしたエントリがないテーブルは検証に失敗し、リロードは以前の設定を保ちます。そのためルールを編集すると、実行中の GitHub Agentic Workflows の実行は、AWF sidecar の次の定期更新まで切断されます。トークン単位の失効はありません。エンドポイントは、検証済み ID ごと、失敗したクライアントアドレスごとにレート制限されます（上の HTTP チューニングテーブルを参照）。

### Codex gateway OAuth: `jwt_header` と `jwt_cookie`

Codex CLI のネイティブ `gateway_oauth` は `Authorization` を予約しており、ID プロバイダー（IdP）のアクセストークンを Cookie またはカスタムヘッダーで渡します。任意の 2 つの `[server.auth]` キーで shunt が読む場所を指定し、トークンは bearer JWT と同じ `[[server.auth.jwt]]` エントリで検証されます。Microsoft Entra ID の例を含む手順全体は [Codex CLI の接続ガイド](/ja/guides/connect-codex-cli/)にあります。

```toml
[server.auth]
jwt_cookie = "auth-openid"        # Codex: delivery = { kind = "cookie", name = "auth-openid" }
# jwt_header = "X-Gateway-Token"  # Codex: delivery = { kind = "header", name = "X-Gateway-Token", scheme = "Bearer" }
```

- **検証。** 起動時に次を拒否します: `[[server.auth.jwt]]` エントリのないままキーを設定した場合、空の値、不正なヘッダー名、および `authorization`、`x-api-key`、`cookie`、`x-shunt-token`、`x-shunt-admin-token`、`x-shunt-inbound-client`、Codex エンドポイントで shunt が読み取る、または書き換えるヘッダー（`session-id`, `x-claude-code-session-id`, `content-type`, `content-length`, `content-encoding`, `transfer-encoding`, `host`, `origin`, `upgrade`, `connection`, `openai-beta`, `sec-websocket-*`）、Codex CLI が送信する、または shunt がそこで合成するヘッダー（`originator`, `x-codex-routing-hint`, `thread-id`, `x-client-request-id`, `x-codex-window-id`）、`[server.auth]` の `header`、`[server.admin]` の `header` のいずれかであるヘッダー名。Cookie 名は RFC 6265 の token でなければならず、管理ダッシュボードの `shunt_admin_session` であってはなりません。どちらのキーも hot-reload されます。
- **対象範囲。** このキーを読むのはインバウンド Codex エンドポイントだけです: Responses ルート（`/v1/responses`、`/backend-api/codex/responses`、`/responses` の HTTP と WebSocket）、`/alpha/search`、analytics sink、Codex 形式のモデル検出レスポンス（`GET /models`、`GET /backend-api/codex/models`、`[server.codex_endpoint]` が有効で、リクエストに `client_version` クエリフィールドがある `GET /v1/models`）。検出はこれまで受け付けていた認証情報をそのまま受け付け、空の Codex カタログ `{"models":[]}` を返します。`/v1/messages`、`/usage`、Anthropic 形式の `/v1/models`（`client_version` がない、または Codex エンドポイントが無効）は JWT を `Authorization: Bearer` でのみ受け付けます。
- **スロットの順序。** 静的トークン、`Authorization: Bearer` の JWT、`jwt_header`（生の JWT または `Bearer <jwt>`、scheme の大文字小文字は不問）、`jwt_cookie` の順です。検証に成功した最初のスロットが採用されるため、`Authorization` の ChatGPT トークンは Cookie にフォールスルーします。スロットはスキャンが到達したときだけ調べます。設定したヘッダー名または Cookie 名が複数回現れると、先行スロットがすでに認証した場合を除きリクエストを拒否します。認証情報がない、または無効なら `401`、issuer の鍵を取得できなければ `503` で、このエンドポイントではどちらも OpenAI のエラー形式です。
- **Origin ルール。** Cookie を参照するのは、リクエストに `Origin` ヘッダーがない場合、またはリクエストの scheme、`Host`、実効ポートと一致する `Origin` がちょうど 1 つある場合だけです。scheme は最初の `X-Forwarded-Proto` の値（`http` または `https`）で、ない場合は shunt 自体が平文 HTTP で待ち受けるため `http` です。TLS を終端するプロキシの背後では、プロキシに `X-Forwarded-Proto` を送らせてください。cross-origin（scheme が異なる場合を含む）、`null`、解析できない、または重複した `Origin`、および `Host` がない、または `X-Forwarded-Proto` を認識できないリクエストの `Origin` は Cookie スロットを無効にします。ヘッダースロットには影響しません。ブラウザはゲートウェイのドメインに対して保持する Cookie をリクエストに付けるため、`jwt_cookie` をそのような Cookie（例: shunt の前段にある SSO プロキシの Cookie、Cloudflare Access の `CF_Authorization`）に向けないでください。
- **転送。** 設定したヘッダーとすべての `cookie` ヘッダーは、プールでもルーティング先プロバイダーでも、アップストリームへのリクエスト前に取り除かれます。
- **WebSocket。** ハンドシェイクの認証情報は毎ターン再検証されます。IdP トークンが期限切れになると次のターンが `401` エラーフレームで失敗し、Codex は更新されたトークンで再接続します。
- **サイズ。** Entra のアクセストークンは大きくなります。`[server.limits]` の `max_request_header_bytes` を設定している場合はその対象に含まれ、リバースプロキシは通常 Cookie 1 つを約 4 KB に制限します。どちらかが問題になるならヘッダー配信を使ってください。

## `[server.admin]`（オプション）

このテーブルの存在が、ブラウザーでのアカウントプロビジョニングとアカウントプールの健全性のための管理 Web サーフェスを有効化します（[詳細](/ja/guides/admin-remote-provisioning/)）。テーブルがない場合、`/admin*` ルートは一切登録されません。同じ認証情報が [`[server.spend]`](#serverspendオプション) の spend-limit API も認証します。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `header` | `x-shunt-admin-token` | API/curl 呼び出し用の管理認証情報を運ぶヘッダー。管理ルーターと spend-limit ルーターでは `x-api-key` も併せて受け付けます |
| `tokens_env` | `SHUNT_ADMIN_TOKENS` | カンマ区切りの `name:token` ペアを保持する環境変数。これは **write** ティアです |
| `tokens_file` | _(未設定)_ | `name:token` ペアを保持するファイルのパス（1 行に 1 つ、またはカンマ区切り）。`tokens_env` が未設定または空のときに使われます。これも **write** ティアです |
| `session_ttl_secs` | `3600` | ログイン後のブラウザーセッションの寿命（秒） |
| `pending_ttl_secs` | `600` | 開始したプロビジョニングフローを完了できる時間（秒） |
| `hide_observed` | `false` | `true` の場合、shunt はホストの CLI/アプリのログインを一切読み取りません。`GET /admin/api/observed` は引き続き管理認証を必要としますが空のリストを返し、ダッシュボードの **Accounts and usage** 表には管理対象のプールアカウントのみが表示されます。設定のホットリロードで適用され、すでに開いているダッシュボードはページを再読み込みすると新しい値に従います |

管理トークンは環境変数からもファイルからも与えられます。指定された環境変数には 1 つ以上の認証情報が必要です。例: `SHUNT_ADMIN_TOKENS="ops:<token>"`。あるいは `tokens_file` にパス（`~` は展開されます）を設定し、そのファイルにペアを置くこともできます — これは `shunt dashboard setup` が `~/.shunt/admin-token` に書き込むファイルそのもので、起動環境に秘密を置かずに済みます。両方が設定されている場合は、空でない `tokens_env` が優先されます。テーブルが存在するのに 3 つの認証情報ソース（`tokens_env`/`tokens_file`、`write_keys`、`read_keys`）が**すべて**未設定・空・不正な場合、起動はフェイルクローズします。`tokens_env` を設定せずキー配列だけを使う構成は正常に起動します。

管理認証情報は `[server.auth]` の下で設定されるクライアントトークンとは別個の認証情報です。1 つの認証情報を両方のサーフェスで再利用しないでください。管理認証情報が認証するのは `/admin*` と spend-limit ルートだけで、推論ルートを認証することはありません — そちらの `x-api-key` は呼び出し元自身の Anthropic 認証情報スロットです。またこれらのルーターがあるスロットで受け付けた値は、上流へのリクエスト前に同じスロットから取り除かれるため、管理認証情報が provider に転送されることはありません。

`[server.auth]` の `tokens_env` と同様、この `tokens_env` と `tokens_file` の値も `${VAR}` / `${file:...}` で書けます([Secret 参照](#secret-参照)を参照)。

### `[[server.admin.write_keys]]` / `[[server.admin.read_keys]]`（オプション）

`{ id, key }` テーブルを要素とする 2 つのキー配列です。`id` はログに出しても安全で、spend-limit の監査証跡には `admin-key:<id>` として記録されます。`tokens_env`/`tokens_file` のペアは代わりに `admin-token:<name>` として記録されます。

```toml
[[server.admin.write_keys]]
id = "terraform"
key = "${SHUNT_ADMIN_KEY_TERRAFORM}"

[[server.admin.read_keys]]
id = "reporting"
key = "${file:/run/secrets/shunt-reporting-key}"
```

| 配列 | アクセス権 | 意味 |
| :-- | :-- | :-- |
| `write_keys` | `write` | フルアクセス。`write` は `read` を含みます。`tokens_env`/`tokens_file` と同じティアです |
| `read_keys` | `read` | 管理サーフェスと spend-limit API のすべての `GET` を通過し、すべての変更操作では `403 permission_error` で拒否されます。ダッシュボードには読み取り専用セッションとしてサインインできます: `POST /admin/login` はこれを受け入れ、セッションが `read` 階層を記録し、その Cookie で送る変更操作は引き続き `403` で拒否されます |

認証情報の権限は一致したすべての集合に対する**最大値**なので、集合を走査する順序が権限を変えることはありません。各 `id` は空であってはならず、各キーは 32 文字以上である必要があります。id とキー値はそれぞれ 3 つの認証情報集合（`tokens_env`/`tokens_file`、`write_keys`、`read_keys`）全体で一意でなければならず、衝突した場合はキー値をログに出さずに衝突した id だけを報告します。32 文字未満の既存 `tokens_env` トークンは、このルールより前から存在するため失敗ではなく警告になります。

各 `key` は redacting secret であり（[Secret 参照](#secret-参照)を参照）、リテラルが警告ではなく**設定ロードの失敗**になる唯一のフィールドです。`${VAR}`、`${file:/絶対/パス}`、または `SHUNT_*` 環境変数オーバーライドで供給してください。

## `[server.spend]`（オプション）

このテーブルの存在が、`/v1/organizations/spend_limits` 配下の spend-limit Admin API を登録し、`/v1/messages` と[受信 Codex エンドポイント](#servercodex_endpointオプション)の支出計測と上限適用を有効にします。**ポリシーのみ**を保持するトップレベルのセクションで、キー材料は一切持ちません。ルートは [`[server.admin]`](#serveradminオプション) の認証情報で認証するため、spend limit を有効にしても gateway ログインサーフェスは不要です。`[server.admin]` のない `[server.spend]` は設定検証に失敗します。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `blocked_message` | 未設定 | `429` 拒否メッセージ（`spend limit reached`、`spend limit unavailable`）の末尾にエムダッシュ付きで追加 |
| `audit_retention_days` | `365` | 将来の監査レコード保持日数 |
| `spend_retention_months` | `13` | counters ファイルに保持するメーターカウンターの暦月数。まだ開いているウィンドウは削除しません |
| `identity_retention_days` | `90` | 将来のアイデンティティ保持日数 |
| `group_limit_mode` | `min` | `min` または `max`。将来のグループ上限解決用 |
| `state_path` | `~/.shunt/gateway-spend.json` | 上限と監査レコードを保存するバージョン付き JSON。`""` はメモリのみ。[`[store]`](#storeオプション) を設定すると上限と監査レコードのインポート元としてだけ使われます。メーターのカウンターは `[store]` の有無にかかわらず兄弟ファイル `<stem>.counters.json`（デフォルト `~/.shunt/gateway-spend.counters.json`）に保存され、10 秒ごとと終了時に flush されます |

管理認証情報は設定された `[server.admin] header` または `x-api-key` で送信します。`read_keys` の認証情報は `GET` のみ使用できます。状態ファイルは変更のたびに非公開の一時ファイルを使ってアトミックに置換されます。ホームディレクトリを解決できない場合、デフォルトはメモリのみです。上限の適用と支出の計測は現在の設定を読むため、リロードでテーブルを削除すると即座に停止し、追加すると即座に開始します。spend-limit Admin API のルートと永続化は起動時に固定されます。テーブルを追加・削除してもルートは登録も削除もされず、状態パスを変えてもストアは移動しません。再起動までは、どちらの場合もリロード時に警告が記録されます。

### `[server.spend.pricing]`（オプション）

リクエストのコストを定義します。テーブルを省略すると、組み込みの定価に multiplier 1 が適用されます。メーターは計測対象の各 `/v1/messages` レスポンスと完了した各受信 Codex ターンを、応答したアップストリームモデルでこのテーブルに通して価格計算します。価格を解決できないモデルは 100 万トークンあたり入力 / 出力 / キャッシュ読み取り / キャッシュ書き込み `$5 / $25 / $0.50 / $6.25`（`multiplier` を乗算）で計算され、最初の 256 種類のモデル ID まではモデル ID ごとに警告を 1 回記録し、それ以降はこれ以上報告しない旨の警告を 1 回だけ記録します。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `multiplier` | `1` | 定価・override を問わず、解決されたすべての rate に乗算されます。割引を表すため最小 `0.000001`、最大 `1` |

各 `[[server.spend.pricing.overrides]]` 行は、1 つの upstream の 1 つのモデルについて定価を置き換えます。

| キー | 必須 | 意味 |
| :-- | :-- | :-- |
| `upstream` | はい | 構成済みの upstream 名か、[`[decision_models]`](#decision_modelsnameオプション) のエントリ名である必要があります |
| `model` | はい | クライアントまたは upstream のモデル id。大文字小文字を区別せずに一致 |
| `input`, `output`, `cache_read`, `cache_write` | はい | 100 万トークンあたりの USD。それぞれ最小 `0.001`、最大 `18,446,744,073` |

rate はトークンあたりの整数 femto-USD（1e-15 USD）として保持されます。2 つの下限は、その積がちょうどトークンあたり 1 femto-USD ―― メーターが表現できる最小の非ゼロ rate ―― になるように決められています。そのため、受け入れられる rate と multiplier の組み合わせは常にトークンあたり 1 femto-USD 以上になります。下限を下回る値を拒否するのは、もう一方の値が十分に小さいと積が `0` に切り捨てられ、有効な割引に見えながら実際にはリクエストの価格が 0 になるためです。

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

範囲外の multiplier、欠落または範囲外の rate、空の `upstream`、構成済みの upstream も `[decision_models]` のエントリも指さない `upstream`、1 つの upstream で同じモデルを指す 2 行は、いずれも起動時の検証で失敗します。2 行が衝突するのは文字列が同じときではなく、同じモデルを指すときです。`claude-sonnet-4-6` と `claude-sonnet-4-6-20260217` は 1 つのモデルです。組み込みモデルでもなく、**その行の `upstream`** でどの `[[models]]`・`[[routes]]`・`[[route_prefixes]]` エントリーからも要求できない `model` は、エラーではなく警告を記録します。この検査は upstream 単位で、プレフィックスルートも対象とし、プレフィックスはルーティングとは異なり大文字小文字を区別せずに比較します(ただしルーティングは最初の一致を採用するため、別の場所へルーティングする先行プレフィックスが大文字小文字まで一致する接頭辞として含むプレフィックスは隠れてしまい、対象に含まれません)。行はリクエストのモデルと大文字小文字を区別せずに一致するため、そのモデルのいずれかの綴りがその upstream にルーティングされれば行は到達可能であり、綴りを選ぶのはクライアントだからです。別の upstream の `upstream_model` としてのみマッピングされたモデルは依然として警告され、その行の upstream にある `[[route_prefixes]]` エントリーが処理するモデルは警告されません。`[models.router]` の id は、そのルーターの target と judge が解決される upstream で要求でき(judge の呼び出しもルーターの id で価格が付きます)、`noop` ルーターは自ら upstream を呼び出しません。同じエントリーの `[models.subagents]` オーバーレイは、その呼び出しも親 id で価格が付くため、オーバーレイの target と judge が解決される upstream を加えます。それ以外の upstream にあるその id の行は警告されます。`server.default_provider` を指す行は警告されません。どのルートやプレフィックスにも一致しなかったモデルは、すべてその provider にルーティングされるためです。受信 Codex エンドポイントの provider を指す行、および `[[server.codex_endpoint.routes]]` エントリの provider を指し、そのルートのモデルまたは upstream モデルを指定する行も警告されません。組み込みの料金表には GPT/Codex の価格がないため、オーバーライド行を追加するまで Codex エンドポイントのモデルは不明モデルのレートで課金されます。

モデル id は照合前に正規化されます。Claude Code の `[1m]` コンテキストウィンドウヒント、Bedrock のリージョン接頭辞と `anthropic.` 名前空間、Bedrock の `-v<major>:<minor>` バージョン接尾辞、日付スナップショット接尾辞（`-20260217`、`@20251101`）、そして OpenRouter・Vercel AI Gateway 形式が対象です。後者は `anthropic/` 名前空間を取り除き、ドット区切りのバージョンをハイフンに変換するため、`anthropic/claude-opus-4.8` は `claude-opus-4-8` として価格計算されます。`~anthropic/claude-sonnet-latest` のような浮動エイリアスはバージョンを指定しないため、価格を計算できないままです。

rate は upstream ごとに、最も具体的なものから順に一致します。upstream モデル id に一致する override、次にクライアントモデル id に一致する override、次に同じ組み込みモデルを別の id（日付スナップショット、Bedrock id）で指す override、次に upstream モデルの組み込み定価（クライアントモデルの定価は使わないため、組み込みのクライアント id を Anthropic 以外の upstream モデルに再マッピングしても Anthropic の料金では課金されません）、そして該当なし — 価格を計算できないリクエストです。サーバーサイドのウェブ検索はトークンではなくリクエスト単位（`$0.01`）で課金されるため、multiplier のみが適用されます。すべての金額は USD の**推定値**であり、報告されたトークン数を公開定価に当てはめて計算するため、実際の請求書とセント単位までは一致しません。

#### 決定呼び出しに価格を付ける

[決定モデル](#decision_modelsnameオプション)は、自身の名前で価格が付きます。`upstream` にその
名前を、`model` にエントリの `model` を指定します（ルーターの id も一致します）。

```toml
[[server.spend.pricing.overrides]]
upstream = "decide"
model = "inception/mercury-decide:free"
input = 0.10
output = 0.40
cache_read = 0.10
cache_write = 0.10
```

行がなければ、`model` が組み込みの料金表にある場合はその定価で、それ以外は上記の未知モデルの
レートで課金されます。`usage` を報告しない応答はサイズから推定して課金するため、たいていは
実際より少なく課金されます。料金は判定されたターンの呼び出し元に課金され、そのターンを
passthrough ルートが処理した場合も同じです。課金するのは `2xx` の応答だけです。どのルーターも
そのモデルに尋ねない場合や、`model` がどちらの id にも一致しない場合、決定モデルの行は警告を
出します。

### `[server.spend.enforcement]`（オプション）

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `fail_closed_on_error` | `false` | プリンシパルのメーターを信頼できないとき（復元に失敗したカウンターレコード。そのウィンドウが終わるまで）: `false` はリクエストを転送して警告を記録、`true` は上限のあるプリンシパルを `429` `spend limit unavailable` で拒否（上限のないプリンシパルは転送） |

上限適用は `POST /v1/messages` に対して行われます（`count_tokens` は対象外）。プリンシパルは静的な `[server.auth]` トークン名、検証済み JWT の identity（`identity_claim`、既定はメール）、または gateway ログインのメールで、`user` 上限の `user_id` とそのまま照合されます。認証情報を注入するが ID を持たないリクエストは `shunt:anonymous` を共有し、passthrough または `type = "noop"` ルートのみのチェーンは適用も計測もされません。UTC の期間（日、月曜開始の週、月）ごとの上限は、そのプリンシパルの `user` 行、なければ `organization` 行（共有プールではなくユーザーごとのデフォルト）、それもなければ無制限です。`amount: null` の `user` 行は明示的な無制限です。チェックは予約を伴わない事前チェックなので、処理中のリクエストは上限を超えることがあります。上限に達したプリンシパルには `retry-after` と `x-should-retry: false` 付きの `429 billing_error`（`spend limit reached (<period>; resets YYYY-MM-DD 00:00 UTC)`）が返り、上限のあるプリンシパルの計測対象レスポンスでは（passthrough または `noop` ルートのみのチェーンはアップストリームのヘッダーをそのまま保持）、すべてのステータスでアップストリームの `anthropic-ratelimit-*` ヘッダーが除去され、そのプリンシパル自身の `anthropic-ratelimit-unified-*` ヘッダーは `2xx` と 2 種類の支出上限による拒否、つまり上限超過の `429` と、`anthropic-ratelimit-unified-overage-disabled-reason: fetch_error` が付く fail-closed の `429 spend limit unavailable` にのみ付きます（その他のエラーや fail-open での転送には付きません）。`/audit`、監査・アイデンティティの保持スイープ、group scope は未実装です。詳細な動作は [Gateway spend limits](https://github.com/pleaseai/shunt/blob/main/docs/gateway-spend-limits.md)（英語）を参照してください。

受信 Codex エンドポイント（`[server.codex_endpoint]`）も同じ上限とカウンターでチェックおよび計測されるため、1 つの上限が両方のサーフェスにまたがるプリンシパルの支出を制限します。すべてのターンは、HTTP でも Responses WebSocket でも、アップストリームを呼ぶ前にチェックされます。プリンシパルは静的トークン名、検証済み JWT の identity（`identity_claim`、既定はメール）、または `[server.auth]` がない場合の `shunt:anonymous` です。上限を超えたターンには `429` が返り、`error.type` と `error.code` は `usage_limit_reached`、さらに `resets_at`（エポック秒、到達した上限のうち最後にリセットされるもの）、`retry-after`、`x-should-retry: false` が付き、`blocked_message` が純粋な ASCII であれば `x-codex-promo-message` でも伝えられます。`fail_closed_on_error` は、上限を持つプリンシパルを同じ type で、`resets_at` と `retry-after` なしで拒否します。完了したターンは Responses の `usage` から課金されます。キャッシュされた入力トークンは `cache_read` レート、残りの入力は `input` レートで、推論トークンは出力に含まれます。使用量が報告されずに終わったターンは、推定入力の下限に配信済みの出力を加えて課金されます。クライアントから見える動作は[受信 Codex エンドポイント](/ja/guides/inbound-codex-endpoint/#支出上限)を参照してください。

## `[server.gateway]`（オプション）

このテーブルの存在が、Claude Code の managed `forceLoginMethod: "gateway"` で使う [OAuth device-flow gateway ログイン](/ja/guides/gateway-login/)を有効化します。テーブルがなければ、shunt は `/.well-known/oauth-authorization-server`、`/oauth/device_authorization`、`/oauth/token`、`/device`、`/managed/settings` を登録しません。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `public_url` | 必須 | JWT issuer および OAuth endpoint の基点となる外部公開 HTTPS origin。`http` は loopback のみ許可 |
| `jwt_secret_env` | `SHUNT_GATEWAY_JWT_SECRET` | 32 bytes 以上の HS256 signing secret を保持する env 変数。**Deprecated**。単独使用では引き続き完全にサポートされる — [`session.jwt_secret`](#servergatewaysessionオプション) に置き換えられた |
| `users_env` | `SHUNT_GATEWAY_USERS` | カンマ区切りの `email:secret` approval user を保持する env 変数 |
| `token_ttl_seconds` | `3600` | access token の寿命。`expires_in` として返される。**Deprecated**。単独使用では引き続き完全にサポートされる — [`session.ttl_hours`](#servergatewaysessionオプション) に置き換えられたが、1 時間未満の寿命を指定できる唯一の方法として残る |
| `trust_forwarded_for` | `false` | `/device` の rate-limit identity として `X-Forwarded-For`／`X-Real-IP` を信頼する。client 提供値を置換する trusted proxy の背後でのみ有効化 |
| `state_path` | `~/.shunt/gateway-sessions.json` | restart をまたいで refresh session を保持するファイル。token は SHA-256 hash で保存し、アトミックに書き込む（Unix では所有者のみの権限 `0600`）。`""` にすると memory-only session（home directory を解決できない場合も同様）。[`[store]`](#storeオプション) を設定するとインポート元としてだけ使われます |

URL が path 等を含まない HTTPS origin でない場合（`http` は loopback のみ許可）、TTL が 0 の場合、secret がないか 32 bytes 未満の場合、または user list が空・不正な場合、起動は fail closed します。secret には `:` を含められ、最初の colon だけが email と secret を分けます。`jwt_secret_env` と `users_env` の値も、他の設定ファイル文字列と同様に `${VAR}` / `${file:...}` で書けます([Secret 参照](#secret-参照)を参照)。env-backed secret と user の変更は config reload で反映されますが、route tree は boot 時に固定されるため、テーブルの追加・削除には restart が必要です。

Deprecated なキーと、それに対応する `[server.gateway.session]` の置き換えキーを両方設定すると、キーごとに起動が失敗します: `jwt_secret_env` と `session.jwt_secret` を併用するとエラー、`token_ttl_seconds` と `session.ttl_hours` を併用するとエラーです。2 つのペアをまたいで組み合わせる(例: `session.jwt_secret` と `token_ttl_seconds` の併用)のは問題ありません。shunt は、deprecated なキーが設定ファイルであれ `SHUNT_*` 環境変数 override であれ明示的に設定されるたびに deprecation 警告を 1 回記録し、そのキー自体が一切設定されずデフォルトが適用される場合にのみ警告なしのままです — `jwt_secret_env` を設定せず `SHUNT_GATEWAY_JWT_SECRET` env 変数に secret の値だけを入れておく設定は、その変数が deprecated なキー自体ではなく secret の値を保持しているだけなので、引き続き警告しません。ペアの片方だけが設定されている場合、`session.*` があればそちらが優先され、なければ deprecated なキー、どちらもなければデフォルトが使われます。

発行された bearer は、選択された provider が server-side credential を注入する場合に `/v1/models`、`/v1/messages`、`/v1/messages/count_tokens` を認証します。passthrough provider は open のままです。`[server.auth]` もある場合は、どちらかの credential で access できます。refresh session はデフォルトで restart をまたいで維持されます。boot 時に `state_path`（token は hash 化して保存）を復元するため、ユーザーは引き続き silent refresh できます。このファイルを複数の shunt process で同時に共有してはいけません。`state_path = ""` の場合 session は memory-only で、config reload では維持されますが、shunt を restart すると無効になり、access JWT の期限切れ後にユーザーは再度サインインします。Device grant と rate-limit counter は常に memory-only なので、ログインの途中で restart するとその試行だけが失われます。期限切れの grant と idle な rate-limit identity は opportunistic に掃除されます。Device grant と rate-limit identity はそれぞれ 4,096 件が上限です。使用済み refresh-token の tombstone は family あたり最大 64 件を 30 日間保持し、30 日間使われなかった active refresh token は失効します。

### `[server.gateway.session]`（オプション）

upstream の Claude apps gateway の `session:` ブロックに対応します:

```toml
[server.gateway.session]
jwt_secret = "${SHUNT_GATEWAY_JWT_SECRET}"
ttl_hours = 1
```

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `jwt_secret` | このテーブルがある場合は必須 | HS256 signing secret。32 bytes 以上の entropy が必要(例: `openssl rand -base64 32`)。単一の文字列、またはローテーション用の array も指定可能 — index 0 が新しいトークンに署名し、すべてのエントリが検証に使われる |
| `ttl_hours` | `1` | access token の寿命(時間単位) |

`jwt_secret` は `Secret` 型のフィールドです: 他の設定ファイル文字列と同様に `${VAR}` / `${file:/絶対/パス}` を使え([Secret 参照](#secret-参照)を参照)、診断出力では redact されます。既存のセッションを無効化せずにローテーションするには、新しい secret を array の先頭に追加し、`ttl_hours` の間だけ待って未完了の access token を失効させてから、古いエントリを削除します:

```toml
[server.gateway.session]
jwt_secret = ["new-secret-value", "old-secret-value"]
```

### `[[server.gateway.policies]]`（オプション）

`[server.gateway]` が存在すると、認証済み `GET /managed/settings` が登録されます。順序付きの空でない policy list は、その managed document を提供します。各 policy は任意の `[server.gateway.policies.match]` と、必須の open-schema `[server.gateway.policies.cli]` object を持ちます。`match` の省略、`match = {}`、または `emails` なしは catch-all です。明示的な空の `emails` list または空白 entry は起動エラーです。

すべての catch-all policy を順番に merge し、その上に、大文字小文字を区別せず完全一致した最初の email policy を merge します（`match.emails` の各項目とサインインしたメールアドレスはどちらも小文字にしてから比較します）。object は再帰的に merge し、array は置換します。ただし key に `deny` を含む array は重複なしの union になります。既知の key は起動時と hot reload 時に検証されます。`availableModels` は string のみの array、`env` は string・number・boolean の scalar value のみを含む table でなければなりません。未知の key は open-schema のままですが、すべての value は JSON で表現可能でなければならず、非有限 float は拒否されます。

`policies` がなければ endpoint は `404` を返します。policy が設定されていても user-specific または catch-all settings が一致しない場合、telemetry が有効なら telemetry のみの `settings.env` を、無効なら `settings: {}` を含む `200` を返します。response は `uuid`、`checksum`、checksum を含む quoted `ETag` を持ち、一致する `If-None-Match` には `304` を返します。

解決された `cli.availableModels` は gateway JWT request の `/v1/messages` と `/v1/messages/count_tokens` に適用されます。top-level `model` から末尾の Claude Code context-window hint（`[1m]` または `[1M]`）を 1 つ取り除いてから比較し、list にない場合は `400 invalid_request_error` になります。static `[server.auth]` credential は gateway policy user を識別しないため、この制限の対象外です。

### `[server.gateway.desktop_bootstrap]`（オプション）

デバイスコードログインの後に Claude Desktop の [bootstrap サインイン](/ja/guides/connect-claude-desktop/#bootstrap-サインインデバイスコード)が取得する構成エンドポイント `GET /user/bootstrap` を提供します。このテーブルがなければルートは `404` を返します。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `template` | 必須 | トップレベルがオブジェクトの JSON ファイルへのパス。設定のロードと `shunt check` の時点で存在し、パースできる必要があります。リクエストごとに読み込まれるため、編集は再起動なしで反映されます。相対パスは設定ファイルではなく shunt の作業ディレクトリを基準に解決されます |

指定できるのはパスのみで、URL は使えません。レスポンスはテンプレートそのままで、文字列値の中の `${user.email}`、`${user.sub}`、`${user.name}` だけがサインインしたユーザーの値に置き換わります（未知の `${...}` トークンとオブジェクトのキーはそのままです）。`[[server.gateway.policies]]` がない場合、policy の `match.emails` にユーザーが含まれる場合、または catch-all policy がある場合、そのユーザーは対象です。それ以外のユーザーは `403` を受け取ります。

```toml
[server.gateway.desktop_bootstrap]
template = "/etc/shunt/claude-desktop-bootstrap.json"
```

### `[server.gateway.telemetry]`（オプション）

`forward_to` は、必須の base OTLP/HTTP `url`、任意の string `headers` map、signal ごとの opt-in boolean（`metrics` は既定で `true`、`logs`／`traces` は既定で `false`）を持つ destination の array です。`headers` の各値は redacting secret 型として扱われ、診断出力では `[redacted]` と表示されます([Secret 参照](#secret-参照)を参照)。いずれかの signal を opt-in した list は managed `settings.env` に 6 つの値を注入します。`CLAUDE_CODE_ENABLE_TELEMETRY=1`、各 `OTEL_METRICS_EXPORTER`／`OTEL_LOGS_EXPORTER`／`OTEL_TRACES_EXPORTER` はその signal を opt-in した destination があれば `otlp`、なければ `none`、`OTEL_EXPORTER_OTLP_ENDPOINT=public_url`、`OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf` です。どの signal も opt-in されていない場合は何も注入しません。競合時は policy の env value が優先します。同じ list は inbound ingest も駆動します（M-C、#189）。`[server.gateway]` があれば常に登録される `POST /v1/{metrics,logs,traces}` route がクライアントの OTLP payload を受け取り、その signal を opt-in したすべての destination に verbatim で relay し、opt-in した destination がない signal は受理後に破棄します。`logs`／`traces` が既定で off なのは、Claude Code の log record と span に command line、prompt、ファイルパスが含まれ得るためです。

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

デフォルトでは `/device` は forwarding header を無視し、socket peer を rate limit します。shunt が、client 提供の forwarding header を削除して自分の値を設定する trusted reverse proxy からのみ到達可能な場合に限り、`trust_forwarded_for = true` を設定してください。直接公開された gateway では有効化しないでください。

## `[server.codex_endpoint]`（オプション）

このテーブルは inbound の OpenAI Responses passthrough を有効にし、**Codex CLI** が `base_url` を shunt に向けて ChatGPT/Codex OAuth アカウントプール間で load balancing できるようにします（[詳細](/ja/guides/inbound-codex-endpoint/)）。テーブルがなければ、ルートは登録されません。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `provider` | `codex` | どの route にも `model` が一致しない inbound request を処理する `[providers.<name>]` テーブル名。`auth = "chatgpt_oauth"` を使う必要があります |
| `routes` | `[]` | オプションのモデル単位ルーティング（下記参照） |

`/backend-api/codex/responses`、`/responses`、`/v1/responses` のそれぞれに `POST` と `GET`（WebSocket アップグレード）を登録し、いずれも指定した provider のアカウントプールが処理します。`[server.auth]` があれば、他のサーバー側 credential ルートと同様に有効なクライアントトークンを要求します。`[server.auth]` がなければ、オペレーターの Codex credential を注入しつつ到達可能な誰にでも**開放**された状態になるため、loopback 以外の環境では必ず保護してください。`/v1/messages` と異なり、request は Anthropic Messages へ変換したりその逆を行ったりせず、アップストリームへそのまま relay されます。

### `[[server.codex_endpoint.routes]]`（オプション）

各エントリは、上記の固定 `provider` の代わりに、特定のモデル 1 つを別の Responses 互換アップストリームへ送ります。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `model` | *(必須)* | Codex クライアントが Responses 本文で送る公開モデル id。**完全一致**かつ**大文字小文字を区別**します — prefix マッチも `[1m]` の除去も文字集合の制限もないため、`MiniMax-M3`、`openai/gpt-5.6-sol`、`~openai/gpt-latest` のようなベンダーのスラッグも書いたとおりにルーティングされます |
| `provider` | *(必須)* | このモデルを提供する provider。`kind = "responses"` でなければならず、credential を持たない auth モード（`passthrough` または `none`）は使えません |
| `upstream_model` | `model` | アップストリームへ送るモデル id。`model` と異なる場合、shunt は本文トップレベルの `model` だけを書き換え、他のフィールドはそのまま残します |

未知の provider、`responses` 以外の provider、credential を持たない auth モード（`passthrough` または `none`）の provider へ向かう route は検証で拒否され、重複した `model` や空のフィールドも拒否されます。route はライブの設定スナップショットから読み込まれるため、追加・編集・削除は**リロード**時に反映されます。再起動が必要なのは `[server.codex_endpoint]` テーブル自体を有効化・無効化するときだけです。ChatGPT 以外の provider へルーティングされた request は、新しいヘッダー許可リストから始まります。クライアントから引き継ぐのは `content-type`（なければ `application/json`）と `accept` だけで、shunt が解決された credential、flavor ゲートを通過した `OpenAI-Beta`、`xai_oauth` route の Grok CLI identity ヘッダー一式、そして host が正確に `api.openai.com` で、空でない conversation id が解決された `api_key` route に新しく生成した `session-id`、`thread-id`、`x-client-request-id`、`x-codex-window-id` を加えます。呼び出し元が送った credential、Codex identity、session、`x-codex-*` ヘッダーは引き続き削除されます。xAI とその他のサードパーティ OpenAI 互換 host にはアフィニティヘッダーを追加せず、API キーパスは `accept: text/event-stream` も生成しません。request は identity エンコードの本文と credential 1 つだけを使い、フェイルオーバーはありません。`xai_oauth` route では、xAI プールが空でない場合、その credential はプール選択順でログインを読み込める最初のアカウントになります（provider の `account`/`accounts` スコープ、`priority`、`disabled`、管理画面の一時停止がすべて適用されます）。xAI プールが空の場合は、従来の `~/.shunt/xai-auth.json` です。ログインを読み込めないアカウントはクールダウンされてスキップされますが、上流で失敗した request を別のアカウントで再送することはありません。
同じオプトインで `GET /models` と `GET /backend-api/codex/models` も登録され、通常のモデル検出認証ゲートの後に有効な Codex フォールバック `{"models":[]}` を返します。共有の `GET /v1/models` でも、`client_version` クエリがある場合は Anthropic 風のヘッダーより優先して Codex の空形式を選択します。`client_version` がなければ、既存の Anthropic 検出レスポンスは変わりません。shunt は不完全な Codex `ModelInfo` 行を生成しません。

## `[server.usage]`（オプション）

このテーブルの存在により、共有アカウントプールのクォータ状態をサニタイズして集約した `GET /usage` が登録されます。管理サーフェスを使わずに、クライアントがスロットリングを予測するためのエンドポイントです（[エンドポイントの詳細](/ja/reference/endpoints/)）。テーブルがなければ、ルートは登録されません。

現在このテーブルにキーはなく、存在だけで有効になります。[`[server.auth]`](#serverauthオプション) または [`[server.gateway]`](#servergatewayオプション) が必須です。呼び出し元をクライアントトークンまたはゲートウェイログインで識別するため、どちらもないまま `[server.usage]` を設定すると起動に失敗し（`UsageEndpointRequiresAuth`）、プールのテレメトリーを未認証で提供することはありません。

`GET /usage` は `/v1/messages` と同じクライアントトークン（設定されたヘッダー、`x-api-key`、または `Authorization: Bearer`）、または `Authorization: Bearer` で送られた[ゲートウェイログイン](/ja/guides/gateway-login/)のアクセストークン（`shunt gateway claude` のセッションが送るもの）で認証し、ウィンドウごとの残り余裕（そのウィンドウを報告した無効化されていないアカウントの `mean(clamp(cap - utilization, 0, 1))`（`cap` はそのウィンドウについてのアカウントの解決済み `max_utilization*` ハードキャップで、該当するものがなければ `1.0`）、つまりキャップによってアカウントが除外されるまでにプール全体の容量のうちまだ使える割合 — 使い切ったアカウント 9 つとキャップなしの新しいアカウント 1 つなら `0.1`、50% のキャップの下で 44% のアカウントは `0.06` として数えられます。キャップがそのウィンドウのリクエストからすでに除外しているアカウントは 0 として数えられ、`5h` または `7d` のキャップは Fable リクエストからもそのアカウントを除外します — プール全体の集約値であり、次のリクエストが受け付けられるかの予測ではありません）、それらのアカウントが報告した最も早いリセット時刻、`ok`／`degraded`／`exhausted`／`capped` のステータスを返します。アカウント名、件数、priority、`disabled`、しきい値、アカウント単位の数値は返しません。ウィンドウが `null` になるのは、無効化されていないアカウントがそのウィンドウを一度も報告していない場合だけです。Codex の `x-codex-*` レスポンスヘッダーは 5 時間と共有週次ウィンドウを埋めます。Codex 自体には Fable スコープ（`7d_oi`）のシグナルはありませんが、混在したプロバイダープールでは別のプロバイダーが集約 Fable 値を提供できます。正の `usage_refresh_seconds` を設定すると、オプションの `wham/usage` ポーラーも imported かつ更新可能な `chatgpt_oauth` アカウントのそのウィンドウを埋めます。ポーリングはデフォルトで無効です。

レスポンスはプール全体の集計を `pool` に持ち、`providers` にはプールされるプロバイダーごとの同じサニタイズ済み集計を、設定されたプロバイダー名（`[providers.<name>]` の `<name>`、または `[[upstreams]]` エントリの `name` であり、アカウントの身元ではありません）をキーとして持ちます。モデルをそのキーに対応付けるのはクライアントの役割です。[`GET /routes`](/ja/reference/endpoints/) は `[[routes]]` に明示されたモデルだけを扱い、`[[models]].upstream_model`、`[[route_prefixes]]`、`server.default_provider` の対応付けを公開するエンドポイントはなく、`GET /v1/models` のエントリにはプロバイダーのフィールドがありません。混在プールでは `pool` がすべてのプロバイダーのアカウントを 1 つの平均にまとめて報告するため、特定のプロバイダーにルーティングするクライアントは、そのプロバイダーの余裕とステータスを `providers.<name>` から読み取ってください。プールされない認証モードのプロバイダーは省略され、Fable スコープのシグナルを持たないプロバイダーの `fable` ウィンドウは、`pool` が値を報告していても `null` です。完全な形は[エンドポイントリファレンス](/ja/reference/endpoints/)を参照してください。

## `[server.pool]`（オプション）

バージョン2の移行では、`observed_at_status` のない集約 `status` が、保存された `reset_5h`、`reset_7d`、`reset_7d_oi` のうち最も早いリセットを不変の期限として捕捉します。そのリセットがすでに過ぎている場合は、期限切れのリセット、スタンプのない集約 `status`、およびそのために合成したスタンプを同じ import で削除します。7 日という妥当な範囲を超える未来のリセットは、起動時刻から 7 日後を上限にします。リセットがなければ起動時刻から 7 日の上限を開始します。既存の v2 スタンプはリセットから再解釈しませんが、通常の import は孤立したメタデータを正規化し、経過したシグナルを失効させ、未来の時刻を起動時刻に補正し、残ったスタンプのない集約には必要に応じて起動時刻を設定します。後続の reset-only または usage 更新は捕捉した期限を延長せず、v3 への書き換えと二回目の復元後も同じ状態を保ちます。

アカウントプール向けの、クォータを考慮した負荷分散のチューニングです — Claude（Anthropic）（[詳細](/ja/guides/anthropic-multi-account/#選択のチューニングserverpool)）と、issue #195 以降は Codex/ChatGPT（[詳細](/ja/guides/codex-multi-account/)）が対象です。テーブルが存在しない場合、選択はこのテーブルが導入される前と同じ、組み込みの単一しきい値 `0.98` を使います。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `hard_threshold` | `0.98` | すべてのクォータウィンドウに対する安全策のバックストップ。これ以上のアカウントは、利用可能なアカウントの中で常に最後にソートされます |
| `default_threshold` | 未設定 | より具体的な値を持たないウィンドウに対するソフトなデフォルトしきい値 |
| `default_threshold_5h` | 未設定 | 5 時間ウィンドウのソフトなデフォルト |
| `default_threshold_7d` | 未設定 | 共有の週次（`7d`）ウィンドウのソフトなデフォルト |
| `default_threshold_fable` | 未設定 | fable 専用の週次（`7d_oi`）ウィンドウのソフトなデフォルト |
| `default_max_utilization` | 未設定 | より具体的な値を持たないすべてのウィンドウのハードキャップのデフォルト。これ以上のアカウントは選択から除外されます |
| `default_max_utilization_5h` | 未設定 | 5 時間ウィンドウのハードキャップのデフォルト |
| `default_max_utilization_7d` | 未設定 | 共有の週次（`7d`）ウィンドウのハードキャップのデフォルト |
| `default_max_utilization_fable` | 未設定 | fable 専用の週次（`7d_oi`）ウィンドウのハードキャップのデフォルト。Fable モデルのリクエストにのみ適用されます |
| `burn_rate_avoidance` | `false` | ウィンドウのリセット前にソフトしきい値を使い切ると予測されるアカウントも回避する |
| `sort_by_reset` | `false` | バーンレートのヘッドルームではなく、利用可能なアカウントをクォータのリセットが最も早い順(昇順、不明なリセットは最後)に並べ替える。`shunt.toml` を編集せずに、管理ダッシュボードまたは `PATCH /admin/api/pool` でランタイムに切り替え可能 — [プールアカウント制御](/ja/guides/pool-account-controls/)を参照。フェイルオーバーの順序とセッションのないトラフィックの順序だけに影響し、セッションバインディングの配置や移動は行わない |
| `assignment` | `spread` | 新しいセッションをどのアカウントにバインドするか([セッションバインディング](/ja/guides/anthropic-multi-account/#セッションバインディング))。`spread` は健全なアカウントに対する rendezvous ハッシュで配置し、`priority` は無視する。`soonest_weekly_reset` は `priority` 順、次に適用される週次リセットが最も早い順(不明なリセットは最後)で配置する。値は大文字と小文字を区別し、それ以外の値は設定エラー |
| `usage_refresh_seconds` | 無効（`0`/未設定） | Claude `GET /api/oauth/usage`、Codex `GET /wham/usage`、Antigravity `POST :retrieveUserQuotaSummary`、プールされた xAI（Grok）アカウントの `GET /billing` のポーリング間隔（秒）。60 未満の正の値は 60 秒の下限に切り上げられます |
| `state_path` | 未設定 | プールのアカウント単位のクォータ状態とセッションバインディングを保存するファイル。再起動時に空のプールではなく、最後に観測された使用率からウォームスタートし、各セッションを同じアカウントに保ちます。未設定で永続化は無効（デフォルト）。[`[store]`](#storeオプション) を設定するとストアがクォータとバインディングを保持し、このファイルはインポート元としてだけ使われます |
| `ramp_initial_concurrency` | 無効（`0`/未設定） | ストーム制御: トラフィックを受け始めたばかりのアカウントアイデンティティに対する初期の並行受け入れ許容量。`0` または未設定で受け入れゲーティングは無効 |
| `reprobe_seconds` | このテーブルが存在すれば `900`。`0` で無効 | 陳腐化した近接クォータの Codex/ChatGPT アカウントに対する日和見的な再プローブ間隔（秒）。60 未満の正の値は 60 秒の下限に切り上げられます。`0` で再プローブは無効。`[server.pool]` 自体が存在しない場合、この値に関係なく再プローブは無効（issue #135 以前の挙動）。WebSocket を使わない outbound Responses 選択とオプションの inbound Codex HTTP エンドポイントは再プローブを維持し、WebSocket 有効時の outbound 選択では無効 |

各ウィンドウ `X` について、有効なソフトしきい値は次の順で解決されます: アカウントの `threshold_X` → アカウントの `threshold` → `default_threshold_X` → `default_threshold` → `hard_threshold`。これは `hard_threshold` を上限としてクランプされます。すべてのしきい値は `[0.0, 1.0]` の使用率の割合であり、範囲外の値は起動時にエラーになります。しきい値とバーンレートのノブが選択に影響するのは Anthropic と Codex/ChatGPT の 2 ファミリーです。Anthropic は `anthropic-ratelimit-unified-*` ヘッダー、Codex/ChatGPT は `x-codex-*` の 5 時間／週次ウィンドウを使います（Codex には Fable 用の `7d_oi` はありません）。`usage_refresh_seconds` は imported の `antigravity_oauth` アカウントも Code Assist の `retrieveUserQuotaSummary` RPC でポーリングします。Antigravity の summary は **Gemini Models** と **Claude + GPT Models** の 2 つの共有クォータプールを返し、プランで提供される場合は各プールに 5 時間と週次のウィンドウがあります。これらはダッシュボード表示専用で、プール選択には使われません。

ハードキャップはソフトしきい値とは別物です。各ウィンドウ `X` について、有効なハードキャップは次の順で解決されます: アカウントの `max_utilization_X` → アカウントの `max_utilization` → `default_max_utilization_X` → `default_max_utilization` → キャップなし。`hard_threshold` では制限されず、アカウントのキャップは `[server.pool]` がなくても機能します。ストアのスキャンで見つかったアカウント（`[[providers.X.accounts]]` エントリがないもの）にはプールのデフォルトのみが適用されます。すべてのキャップは `[0.0, 1.0]` の範囲の使用率で、それ以外の値は起動と `shunt check` を失敗させます。アカウントを並べ替えるだけの `threshold_*` や `hard_threshold` と異なり、対象ウィンドウで観測された使用率がキャップ以上のアカウントは選択から除外されます。5 時間と共有週次のキャップはすべてのリクエストに適用され、Fable のキャップは Fable モデルのリクエストにのみ、かつそのアカウントの `7d_oi` 使用率が観測されたあとにのみ適用されます。使用率が観測されていないウィンドウは除外しません。除外されたアカウントは、使用率がキャップを下回ると自動的に再び選択対象になります。ウィンドウのリセットまたは失効、より低い観測値、設定リロード時のキャップ引き上げがその経路です。キャップは新しいルーティングを止めるだけで正確な予算ではなく、ディスパッチ済みのリクエストのために使用量を確保することもないため、処理中または同時のリクエストは消費した分だけキャップを超過することがあります。キャップにより選択可能なアカウントがプールに残らない場合、shunt はゲートウェイが生成する HTTP `429` `rate_limit_error`（"all selectable accounts for provider '…' are at their max_utilization cap for this request"）を返し、最も早い復帰時刻が分かる場合は `retry-after` を付けます。アップストリームの `429` と同様に [`[[upstreams]]`](#upstreams順序付きフェイルオーバー) のフェイルオーバーチェーンを進めるため、後続のアップストリーム（従量課金の場合もあります）がリクエストを処理し、どれも処理できない場合にのみクライアントは `429` を受け取ります。ただし、すでに Codex/ChatGPT プールにコミット済み（HTTP `200` 送信済み）のストリーミングリクエストは、後続のアップストリームが処理できない場合、HTTP `429` や `retry-after` ヘッダーではなく、ストリーム内の終端 SSE `error` イベントを受け取ります。インバウンドの Codex エンドポイントでは、同じエラーが OpenAI のエラー形式で返ります。キャップは Claude OAuth プール（5h、7d、`7d_oi`）と Codex/ChatGPT プール（5 時間と週次のウィンドウ。Fable 用キーはここでは無効）で有効です。Kimi OAuth プールでも、Kimi のアップストリームが使用率ヘッダーを報告する場合はキャップが適用されます。報告は観測されていないため、実際には無効のままで、観測されていないウィンドウは除外しません。Antigravity のクォータはキャップに反映されません。管理ダッシュボードはキャップに達したアカウントを「Capped」、Fable のみのキャップなら「Capped (Fable)」と表示するとともに、設定された各キャップをアカウントの使用量バーとプール表に示し、`GET /admin/api/pool` はアカウントごとに解決済みの `max_utilization_5h`、`max_utilization_7d`、`max_utilization_fable` を報告します（割合で、そのウィンドウに適用されるキャップがなければ `null`）。`GET /usage` は利用可能なアカウントがなく、有効（`disabled` でない）かつ一時停止されていないアカウントのうち 1 つ以上がキャップに達している場合にプール状態 `capped` を報告します。例: アカウントに `max_utilization_fable = 0.5` を設定すると、Opus はそのアカウントを使い続ける一方、Fable はそのアカウントの Fable 週次バケットの約 50% までしか使いません。

アカウントレベルのキー `max_utilization`、`max_utilization_5h`、`max_utilization_7d`、`max_utilization_fable` は、各 `[[providers.X.accounts]]` エントリに設定します。詳細は英語版リファレンスの [accounts テーブル](/reference/configuration/#providersnameaccounts)を参照してください。

正の `usage_refresh_seconds` は、Claude の公式 usage API、Codex/ChatGPT の非公式 `wham/usage`、Antigravity の非公開 `retrieveUserQuotaSummary` RPC、プールされたリフレッシュ可能な xAI アカウント（ストアのログインと `credentials` ファイルを持つインラインエントリ）向けの Grok CLI プロキシの非公開 `billing` エンドポイントを対象にバックグラウンドポーラーを起動します。未設定または `0` で無効（デフォルト）です。ポーリングするのは imported（更新可能）なアカウントだけで、長期の `claude setup-token` と `token_env` 資格情報はスキップします。Claude では報告された各ウィンドウの使用率・リセット時刻・使用率観測時刻を補正し、status の鮮度はヘッダー由来のままです。Codex では使用率とその観測時刻を補正し、リセットメタデータは応答由来、status はヘッダー由来のままです。保存済みの未来のリセットは保持し、経過したものだけを新しい使用率の書き込み前に消去します。wham の `reset_at` は実際のリセットメタデータとして採用しません。Antigravity では本番ホスト表記を既存の daily-host resolver で正規化し、Gemini / Claude+GPT の grouped windows をダッシュボード用フィールドにだけ保存します。generic な選択用 quota state には反映しません。xAI では、プールされた各アカウントのクレジット合計と製品別の使用量（例: "Grok Build"）を同じく表示専用で保存し、プロバイダーが推論をどのホストに送るかにかかわらず、常に Grok CLI プロキシに問い合わせます。非公開 schema は fail-soft に扱い、間隔は起動時に固定され、設定リロードでは開始・停止・再調整しません。

`state_path` はプールのクォータ状態（すべてのプロバイダーのアカウントについて、ウィンドウごとの使用率と各ウィンドウ固有のリセット時刻、使用率と status の独立した観測時刻およびキャプチャ済み status のリセット境界）をディスクに保存します。セッションバインディングも、同じバージョン 3 のファイルに任意の `bindings` 配列として保存します。各エントリには provider、セッションの SHA-256 hex ハッシュ（生の ID は保存しない）、バインド先のアカウント、時単位に切り捨てた `last_used` が入ります。以前のリリースはこのファイルを読み込み、配列を無視します。復元時には、期限切れのバインディングと、アカウントが設定から消えたバインディングを破棄します。これも、同じ状態を自身で保存する `[store]` も設定しない場合、再起動は空のプールから始まり、各アカウントは再起動後の最初のレスポンスまで未観測に見えるため、burn-rate 回避が無効になり、トラフィックでプールが再充填されるまで `GET /usage` は空を返します。このファイルは権威あるソースではなくベストエフォートのキャッシュで、`[store]` がなければ、ファイルが欠落・陳腐化・破損していても起動失敗にはなりません。`[store]` を設定している場合は、最初の起動でこのファイルを一度 import します。ファイルがなければスキップし、後から現れたファイルも import しませんが、読み取れない、有効な JSON でない、またはサポートしないバージョンのファイルは起動を止めます。クォータはいずれにせよアップストリームのレスポンスから再導出されるため、コールドスタートになるだけです。セッションバインディングは再導出されないため、失われると既存のセッションが再配置され、別のアカウントに移ることがあります。書き込みは非公開の temp ファイル（Unix では `0600`）を対象にアトミックにリネームする方式で、クォータまたはセッションバインディングが変化したときだけバックグラウンドタイマーで行われます。書き込みに失敗した場合は次の tick で再試行します。クールダウンは保存されず（再起動で失効）、復元されたウィンドウのうちすでにリセットを過ぎたものは、復元時の import 中に最初の選択または snapshot より前に破棄されます。使用率は自身の観測時刻による上限と、そのウィンドウのリセットの早い方で失効し、上限だけが過ぎた場合はそのウィンドウの未来のリセットが残ります。status は自身の観測時刻による上限と観測時にキャプチャした status リセット境界の早い方で失効し、キャプチャした境界も status とともに消去されます。バージョン2のファイルは明示的な移行経路でバージョン3に書き直され、バージョン3のリセットなし status はリセットのみの更新後もリセットなしのままです。スタンプ済みの集約 status は、自身の観測時刻による 7 日の上限と、観測時に受け取った `anthropic-ratelimit-unified-reset` の早い方で失効します。パスは起動時に固定され、設定のリロードでは永続化の開始・停止・パス変更は行われません。

正の `ramp_initial_concurrency` は、すべてのアカウントプールで**ストーム制御**（storm control）を有効にします。フェイルオーバーの切り替え後、そうしなければ進行中の並行リクエストがすべて切り替え直後のアカウントに一度に着地してしまいます。ゲートを有効にすると、トラフィックを受け始めたばかりのアイデンティティ（新規、クールダウンから復帰、または 60 秒アイドル）は、設定された数までの並行リクエストしか受け入れません。成功レスポンスごとに許容量が倍増し（スロースタート）、フェイルオーバーに値する失敗はランプをリセットし、拒否されたリクエストは選択順で次のアカウントに回されます。最後に残った候補はゲートに関係なく常に試行されるため、ゲーティングはリクエストを遅延させることはあっても、ゲートなしのプールなら処理できたリクエストを失敗させることは決してありません。これは、プールのすべてのアカウントが単一のアップストリームアイデンティティに解決される場合、実質的にゲートなしと同じであることも意味します。唯一の候補は常に最後の候補でもあるため、この設定は異なるアカウントアイデンティティが 2 つ以上あるときにのみ効果を持ちます。

`reprobe_seconds` は、帯域外の usage ポーラーが無効または次のポーリングを待つ Codex/ChatGPT プールのための安全網です。rotation の代表アカウントが Codex/ChatGPT ファミリーで、近接クォータで、クールダウン中でなく、最新の観測がこの間隔より古い場合、間隔ごとに 1 回だけ選択順の先頭に昇格され予約されます。鮮度は 4 つの論理値で判定します。5h、共有 7d、Fable 7d_oi では、それぞれ使用量観測と status 観測の新しい方を使い、4 つ目には独立した aggregate status 観測を使います。使用量だけのポーリングは使用量の鮮度だけを更新し、各ウィンドウの status 鮮度は更新しません。admission または認証情報の解決に失敗すると予約を取り消し、最初の実際の HTTP 送信時にプローブ時刻と `shunt.pool.reprobes` をコミットします。次の実際のリクエストがそのアカウントのクォータを更新するため、遠い将来の週次リセットまでアカウントが除外されたままになることを防ぎます。対象は Codex/ChatGPT アカウントのみです。Claude と Kimi は一般的な 429 拒否に対してより遅いクールダウン復帰（`PauseSame`、最大 5 分）を使うため、日和見的なプローブは実際のリクエストを停滞させるリスクがあり、Claude アカウントには代わりに上記の `usage_refresh_seconds` があります。設定されたポーラーが早期復旧を提供するのは imported かつ更新可能な `chatgpt_oauth` アカウントだけで、ポーラーがない場合や対象外のアカウントでは outbound マークは観測時刻に基づくウィンドウ寿命の上限で期限切れになります。再プローブは、帯域外のメタデータポーリングである `usage_refresh_seconds` と異なり、昇格のたびに実際のアップストリームリクエスト 1 回分のトラフィックコストがかかります。プロバイダーの WebSocket 転送が有効な場合、outbound Responses プールは予約を作らず再プローブを抑止します。オプションの inbound Codex HTTP エンドポイントは引き続きプローブし、そのプロバイダーの `shunt.pool.reprobes` は inbound プローブだけを数えます。

## `[[upstreams]]`（順序付きフェイルオーバー）

`[[upstreams]]` は、名前付きアップストリームの順序付き配列です。宣言順がグローバルなフェイルオーバー順となり、モデルの `[models.upstream_model]` マップが参加するエントリを選択します。マップ内の記述順はルーティングに影響しません。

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

この例では `anthropic-primary`、`kimi-overflow`、`codex-fallback` の順に試行します。モデルマップにないアップストリームは参加しません。

| キー | 必須 | 意味 |
| :-- | :-- | :-- |
| `name` | はい | 空でない一意のアップストリーム名。ルート、モデルマップ、`server.default_provider`、メトリクス、管理画面で使われます。 |
| `provider` | `kind` と `base_url` を設定しない場合 | 組み込み preset。`kind`、`base_url`、デフォルト auth を提供します。明示したフィールドは preset 値を上書きします。 |
| `kind` | preset がない場合 | `anthropic`、`responses`、`cursor`、`openai_chat`、`gemini`、`antigravity`、`antigravity_cli`。`openai_chat` はテキスト専用の限定的な Anthropic Messages → OpenAI Chat Completions アダプターで、`auth = "api_key"` と `api_key_env` が必須であり、他の認証モードは受け付けません。ツール変換は未対応のため拒否されます。`openai_chat`、`gemini`、`antigravity`、`antigravity_cli` の 4 つは下記の preset 表に項目がありません。組み込みの `[providers.gemini]`、`[providers.antigravity]`、`[providers.antigravity-cli]` は preset ではなく別のレガシー機構です。順序付き upstream ではこの 4 つに `kind` を明示する必要があります。CLI のテーブル名はハイフン区切りの `antigravity-cli`、`kind` の値はアンダースコア区切りの `antigravity_cli` です。 |
| `base_url` | preset がない場合 | アップストリームの base URL。`kind = "cursor"` ではログイン／トークン更新用エンドポイントにのみ使われます。推論は固定のエージェントホスト `https://agentn.global.api5.cursor.sh` を使用し、`SHUNT_CURSOR_AGENT_BASE_URL` でのみ上書きできます。 |
| `auth` | いいえ | auth mode の文字列、または mode 固有のマップ。デフォルトは preset の auth、preset もなければ `passthrough`。 |
| `effort`, `classifier_model`, `count_tokens`, `websocket`, `tool_search`, `request_compression`, `retry` | いいえ | レガシー provider と同じアップストリーム単位の設定。preset は `count_tokens` を上書きしません。Cursor アップストリームでも `retry` は正規化されますが、Cursor のストリーミングターンには適用されません。 |

利用可能な preset は次のとおりです。

| Preset | Kind | Base URL | デフォルト auth |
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
| `opencode` | `anthropic` | `https://opencode.ai/zen` | `api_key`, env `OPENCODE_API_KEY`, ヘッダー `x_api_key` |
| `cheaperinference` | `anthropic` | `https://api.cheaperinference.com` | `api_key`, env `CHEAPER_INFERENCE_API_KEY` |
| `chatgpt-plan` | `responses` | `https://api.openai.com/v1` | `chatgpt_plan_oauth` |

`auth = "claude_oauth"` のような文字列は `auth = { mode = "claude_oauth" }` の省略形です。`api_key` マップは `env`（preset が提供しない場合は必須）と `header` を受け取ります。`header` を省略するとデフォルト（`bearer`、または `opencode` preset の `x_api_key`）がそのまま使われます。`claude_oauth`、`chatgpt_oauth`、`kimi_oauth`、`xai_oauth`、`antigravity_oauth` のマップは `account = "name"` または `accounts = [...]` で範囲を絞れますが、両方は指定できません。`accounts` にはストアエントリ名の文字列と完全なアカウントテーブルを指定できます。明示的な `accounts = []` は拒否され、両方のスコープフィールドを省略するとストア全体を走査します。ChatGPT ストアが空の場合、`chatgpt_oauth` は従来どおり `~/.codex/auth.json` にフォールバックします。Antigravity ストアが空で何も設定されていない場合、`antigravity_oauth` は `~/.shunt/antigravity-auth.json` に、xAI ストアが空で何も設定されていない場合、`xai_oauth` は `~/.shunt/xai-auth.json` にフォールバックします。`passthrough`、`cursor_oauth` のマップは `mode` のみを受け付け、mode 固有の未知のキーはエラーです。

設定ファイル内で `[[upstreams]]` と `[providers.*]` を混在させないでください。ファイル層に両方の宣言形式があると起動に失敗します。環境変数はどちらの形式でも、正規化後のアップストリーム／provider 名を指定する `SHUNT_PROVIDERS__<name>__<field>` により個々のフィールドを上書きできます。順序付き `[[upstreams]]` 配列そのものは、1 つの環境変数で合成しようとせず、設定ファイルで宣言してください。レガシー `[providers.<name>]` は引き続きサポートされ、名前順の暗黙的アップストリームに正規化されます。この形式はフェイルオーバー順を宣言しないため、モデルマップは 0 または 1 エントリだけをサポートします。モデルマップに複数エントリを追加する前に `[[upstreams]]` へ移行してください。

### フェイルオーバー動作

複数エントリのモデルマップでは、宣言済みアップストリーム列からマップ内の名前だけを残してチェーンを構成します。アップストリームのステータスが `429`、`401`、`403`、`404`、任意の `5xx` の場合、またはアップストリームのレスポンスヘッダーを受け取る前に失敗した場合は、次のエントリへ進みます。auth の設定不備やアダプター自身の検証・ヘッダー構築エラーなど、アップストリーム試行を表さないゲートウェイローカルエラーは直ちに返し、設定問題をフェイルオーバーで隠しません。`2xx` ヘッダーを返した後は、その後ストリーミング本文が失敗してもフェイルオーバーしません。Responses アダプターのストリーミング経路はアップストリームのバイトを受信する前にレスポンスをコミットします。`Anthropic`/`Responses` 要素のみで WebSocket トランスポートを使わないチェーンは、コミット済みストリーム内でフェイルオーバーを実行します（ヘッダー前のトランスポート失敗と前進ステータスは合成開始が送られる前に次のアップストリームを試行）が、前進できないルート（終端の非 2xx、Anthropic 種の勝者からの SSE ではない成功ボディ）は失敗を 1 つのターミナル SSE `error` イベントとして通知します。勝者のターミナルフレームが中継された後のストリーミング本文の失敗は、代わりにストリームを静かに終了します — ターンはすでに完了しており、後から付く error イベントは完了済みの応答を壊すためです。TTFB タイムアウトは決して前進しません。設定済みタイムアウトは回答であり、ターミナルの `504 timeout_error` イベントとして通知されます。このコミット済み経路のレスポンスには `content-type` と `x-gateway-model` が載り、`[models.router]` エントリがルーティングしたリクエスト、または `[models.subagents]` オーバーレイが振り向けたリクエストならルーターの 2 つのヘッダー（`x-gateway-routed-model`/`x-gateway-route-source`）も載ります — 最初の試行より前に決まる値なので、どのアップストリームが勝つかには依存しません。勝者に依存する `x-gateway-upstream` と `x-gateway-upstream-model` は省略され — ヘッダーがコミット時に送信される時点では勝者が不明だからです — アップストリームのレスポンスヘッダー（リクエスト id や `anthropic-ratelimit-*` のクォータメタデータを含む）は、Anthropic 種の勝者であってもクライアントに届きません。`x-gateway-model` は残ります（クライアントが要求した id を示します）。リクエストメトリクスは試行ごとに分類済みステータスを記録し、ストリームの帰属はストリームが勝者を知った時点で勝者に従います。

チェーンを使い切ると、`429` → `401`/`403` → `404` → その他の `5xx` の優先順位で、最適な中継済み失敗を返します。ヘッダー前の失敗は最終候補として記憶しません。記憶した中継レスポンスがなければ、`all upstreams failed (N attempted)` というメッセージの `502 api_error` を返します。

Anthropic プロトコルのアップストリームは、リクエストではなくアカウントを拒否した場合にも次のエントリへ進みます（`kimi_oauth` プールはこうした拒否をそのまま中継します）。shunt は `400` または `402` のボディを読み、`400` のメッセージが `You have reached your specified API usage limits` または `You have reached your specified workspace API usage limits` で始まる場合、`400` または `402` のメッセージが `Your credit balance is too low to access the Anthropic API` で始まる場合、および `error.type` が `billing_error` のすべての `402` で進みます。それ以外の `400` と `402` は終端のままで、クライアントにそのまま届きます。拒否した `passthrough` 以外のアップストリームは、`You will regain access on … UTC` に書かれた時刻まで、メッセージに時刻がなければ 1 時間、新しいリクエストでスキップされます。`passthrough` のアップストリームはスキップされません。チェーン内のすべてのアップストリームがスキップ対象なら、設定どおりにチェーンを試行します。スキップ状態はメモリ上にのみあり、再起動で消えます。Claude OAuth プールでは、拒否が該当アカウントを同じ期間クールダウンし、リクエストは次のアカウントへ回ります。チェーンが拒否で尽きた場合、より優先度の高い失敗が記憶されていなければ、クライアントはそのアップストリームのステータスとボディをそのまま受け取ります。ただし、レスポンスヘッダーがすでに `200` で送信済みのコミット済みストリーミングチェーンでは、代わりにそのアップストリームのエラーエンベロープを終端の SSE `error` イベントとして受け取ります。

`passthrough` アップストリームでは、クライアント自身の `authorization` / `x-api-key` がフェイルオーバー試行で転送されるのは、**プライマリ**ルート自体が `passthrough` であり、かつ試行先のオリジンがそのプライマリと一致する場合に限られます。このときの資格情報はプライマリにオリジン固有なクライアント自身のアップストリーム資格情報であるため、**異なる**オリジンへの `passthrough` フェイルオーバー試行ではこれを削除してフェイルクローズし、ホスト固有のトークンを別のオリジンへ再送しません。同一オリジンのフォールバック（例：1 つのホスト上の 2 つの passthrough エントリ）は引き続き資格情報を保持します。プライマリが自前の資格情報を注入する場合、クライアントのヘッダーはアップストリーム資格情報ではなくゲートウェイ／クライアントのシークレットであるため、すべての `passthrough` フォールバックはオリジンに関係なくこれを削除します。`api_key`／OAuth アップストリームは位置に関係なく自前のサーバーサイド資格情報を注入します。

origin に関係なく、保持された各スロットはそのスロットが実際に保持している値でもチェックされます。`authorization` と `x-api-key` は、そのスロット自身の値が shunt 自身が発行した JWT と**形が一致する**場合 — 3 セグメント構造で、ペイロードの `aud` クレームが `"shunt"` であるか、`iss` クレームがこのゲートウェイのアイデンティティと一致するか、`shunt_token_use` クレームが `"gateway-session"`（shunt だけが発行する専用マーカー）である場合 — または設定済みの `[server.auth]` クライアントトークンと一致する場合にのみクリアされます。この JWT チェックは意図的に「今このトークンが認証されるか」ではなく「形が一致するか」で判定します: 期限切れのトークン、別の `public_url` を持つ兄弟インスタンスが発行したトークン、`jwt_secret` のローテーション後に検証できなくなったトークンも、依然として shunt 自身の認証情報であるため引き続きクリアされます。このマーカーは形状チェックに追加された分岐であり、必須条件ではありません: マーカー導入前に発行されたトークンも `aud`/`iss` で引き続き一致し、`verify` 自体もマーカーを要求しないため、古いバージョンの shunt が発行したトークンは TTL 内であれば引き続き認証されます。`apiKeyHelper` は両方のスロットを同じ値で埋めるため、どちらの認証情報も一方または両方のスロットに入り得ます。もう一方のスロットがゲートウェイ JWT や静的なクライアントトークンを保持していても、本物のアップストリーム認証情報を保持しているスロットはそのまま転送されます。クリアされるのはゲート用認証情報を保持しているスロットだけです。`[server.auth] header` には `authorization` 自体を含め任意のヘッダー名を指定でき、そう設定した場合クライアントはプレフィックスなしの `Authorization: <token>` で認証します。そのためこのスロットは `Bearer` ペイロードだけでなく値全体としてもチェックされ、そうしたトークンがアップストリームへ転送されることはありません。 この設定には注意点があります: 推論リクエストでは shunt がルーティング前に設定されたヘッダーを無条件に除去するため、そのスロットは上流へ何も運びません — ゲートトークンだけでなく、呼び出し元自身の認証情報も落ちます。`header` を既定の専用 `x-shunt-token` のままにすればこの衝突を避けられます。

プロキシされた成功レスポンスと最終失敗には、`x-gateway-upstream`（選択したアップストリーム名）、`x-gateway-model`（クライアントが要求した id）、`x-gateway-upstream-model`（マッピング後のバックエンド id）が必ず含まれます — コミット済みストリーミングチェーン経路は例外で、レスポンスには `content-type` と `x-gateway-model`、そしてルーターがルーティングしたリクエスト、またはオーバーレイが振り向けたリクエストなら後述のルーターの 2 つのヘッダーが載り、勝者に依存する `x-gateway-upstream` と `x-gateway-upstream-model` は省略され、アップストリームのレスポンスヘッダーはクライアントに届きません。[`[models.router]`](#modelsrouterオプション) エントリがルーティングしたレスポンスには、さらに `x-gateway-routed-model`（ルーターが選んだターゲット）と `x-gateway-route-source`（それを選んだ理由）が付きます。[ステージルーター](/ja/guides/stage-router/)だけでなくすべてのルーター `type` に付きます。[`[models.subagents]`](#modelssubagentsオプション) オーバーレイが振り向けた委譲ターンにも同じ 2 つが付き、その `x-gateway-route-source` は `subagent_type` または `subagent`、`llm_classifier` 形式では [classifier 自身のソース](/ja/guides/llm-classifier/#クライアントから見えるもの)です。両方とも付かないのは、ルーターもオーバーレイもそのターンを決定しなかった場合だけです。`count_tokens` はチェーンの最初の要素だけを使い、フェイルオーバーせず、この 2 つのヘッダーも付けません。`[server.codex_endpoint]` は `[[server.codex_endpoint.routes]]` のエントリがないモデルについては設定された単一アップストリームに固定され、いずれにせよこのチェーンには参加しません。

### 既存設定の移行

既存設定に**変更は不要です**。レガシー provider のルーティングと名前順の選択動作は維持されます。アップグレード時には、次の 3 つの追加または意図された動作変更があります。

1. 同じ物理 OAuth アカウントへ解決されるレガシー provider は、クォータウィンドウ、health、cooldown、refresh lock、in-flight admission 状態を共有するようになります。プール永続化キーのスキーマバージョンが上がり、バージョン2のクォータキャッシュは使用率と status の鮮度を分離したバージョン3へ一度移行されます。
2. すべてのプロキシレスポンスに、上記 3 つの `x-gateway-*` metadata ヘッダーが追加されます。
3. Anthropic Messages ルート（`/v1/messages`）では、Claude または Codex OAuth プールのサイズにかかわらず、すべての試行がレスポンスヘッダー前に失敗すると、プール固有の `all Claude OAuth accounts failed before receiving an upstream response` または `all Codex OAuth accounts failed before receiving an upstream response` の代わりに `all upstreams failed (N attempted)` を返すようになりました。別の `[server.codex_endpoint]` インバウンド経路は影響を受けず、Codex 固有のメッセージを維持します。

順序付きフェイルオーバーを採用するには、各 `[providers.<name>]` テーブルを同名の `[[upstreams]]` エントリへ書き換え、`api_key_env`、`api_key_header`、OAuth `accounts` を `auth` マップへ移し、優先順に並べ、モデルの `upstream_model` マップへ参加する各名前を追加します。

`kimi` preset は `MOONSHOT_API_KEY` を読み取ります。`api_key_env = "KIMI_API_KEY"` を明示していた古い例はレガシー形式で引き続き動作し、アップストリームでも `auth = { mode = "api_key", env = "KIMI_API_KEY" }` と明示すれば従来の名前を維持できます。preset のデフォルトに依存するユーザーだけが `MOONSHOT_API_KEY` を export する必要があります。

## `[providers.<name>]`（レガシー）

各プロバイダーは、あなたが選んだ名前の下のテーブルです。組み込み（`anthropic`、`openai`、`codex`、`xai`、`grok`、`cursor`、`gemini`、`antigravity`、`antigravity-cli`）は部分的にオーバーライドできます — 設定マップはディープマージします。

| キー | 値 | 意味 |
| :-- | :-- | :-- |
| `kind` | `anthropic` \| `responses` \| `cursor` \| `openai_chat` \| `gemini` \| `antigravity` \| `antigravity_cli` | 上流プロトコル / アダプター。`anthropic` = Messages API（パススルー、オプションで再キー付け）。`responses` = Anthropic Messages を OpenAI Responses API へ変換（Responses API には `stop` パラメーターがないため、`stop_sequences` は黙って捨てられるのではなく、変換内でゲートウェイ側からエミュレートされます）。`cursor` = ネイティブな Cursor ConnectRPC/protobuf AgentService アダプター。`openai_chat` = テキスト専用の Anthropic Messages → OpenAI Chat Completions 変換。`auth = "api_key"` と `api_key_env` が必須で、他の認証モードは受け付けません。ツール変換は未対応のため拒否されます。`gemini` = Anthropic Messages を Google Code Assist バックエンドの Gemini `generateContent`/`streamGenerateContent` へ変換。`antigravity` = Google Antigravity バックエンドに HTTP で接続。`gemini` と同じ Code Assist プロトコルを話しますが、Antigravity のサブスクリプショントークンで認証し、プロジェクト探索では `ideType: ANTIGRAVITY` として自身を識別します。`antigravity_cli` = **非推奨** — 上流を持たず、ローカルの Antigravity CLI バイナリ（`agy`）をサブプロセスとして実行。`agy` が自身のツール呼び出しを解決し、`tool_use` ブロックを返せないため、実際にツール呼び出しを要求するリクエスト（空でない `tools` 配列、または `any`・`tool` の `tool_choice`）は、テキストとして黙って応答するのではなく `400 invalid_request_error` で拒否されます。`tool_choice: none`（`tools` と併用していても）、ツールのない `tool_choice: auto`、空の `tools: []` はいずれもツール呼び出しを強制しないため受け付けられます。 |
| `base_url` | URL | 上流のベース。shunt がエンドポイントパスを追加します。`kind = "cursor"` ではログイン／トークン更新用エンドポイントにのみ使われ、エージェント／推論ホストは選択しません。 |
| `auth` | `passthrough` \| `api_key` \| `chatgpt_oauth` \| `claude_oauth` \| `kimi_oauth` \| `xai_oauth` \| `chatgpt_plan_oauth` \| `cursor_oauth` \| `google_oauth` \| `antigravity_oauth` \| `none` | `passthrough` はクライアント自身の credential を転送。`api_key` は `api_key_env` からキーを注入。`chatgpt_oauth` は `~/.codex/auth.json` を再利用。`claude_oauth` は明示的な Anthropic アカウントから選択。`kimi_oauth` は明示的な Kimi Code アカウント（`shunt login kimi`）から選択し、`kind = "anthropic"` と `kimi.com` の `base_url` の組み合わせでのみ有効。`xai_oauth` は `~/.shunt/accounts/xai/` の名前付きログイン（`shunt login xai --name`）をプールし、それ以外の場合は `shunt login xai` からの `~/.shunt/xai-auth.json` を再利用（HTTPS 上の x.ai/grok.com ホストへのみ送信）。`chatgpt_plan_oauth` は `~/.shunt/accounts/chatgpt-plan/` の名前付き ChatGPT プランのアカウント（`shunt login chatgpt-plan --name`）をプールし、`kind = "responses"` と `api.openai.com` の `base_url` の組み合わせでのみ有効（[ChatGPT プランのガイド](/ja/guides/chatgpt-plan/)を参照）。`cursor_oauth` は `~/.shunt/cursor-auth.json`（`shunt login cursor`）を再利用。`google_oauth` は gemini CLI ログインの `~/.gemini/oauth_creds.json` を再利用し、`kind = "gemini"` でのみ有効。`antigravity_oauth` は `shunt login antigravity` からの `~/.shunt/antigravity-auth.json` を再利用し、`kind = "antigravity"` でのみ有効で、`google_oauth` とは**互換性がありません** — Antigravity は Gemini CLI のトークンには含まれない 2 つのスコープ（`cclog`、`experimentsandconfigs`）を要求します。`none` は認証すべき上流を持たないアダプター（`kind = "antigravity_cli"`）向けに、credential を一切送信しません。 |
| `api_key_env` | 環境変数名 | `auth = "api_key"` のとき、キーを読み取る場所。この値自体も `${VAR}` / `${file:...}` で書けます([Secret 参照](#secret-参照)を参照)。 |
| `api_key_header` | `bearer`（デフォルト） \| `x_api_key` | 注入されたキーを送るヘッダー。 |
| `effort` | `low` … `max` | オプションのデフォルト reasoning エフォート（`responses` プロバイダー）。`kind = "antigravity"` にも適用され、サフィックスのない `gemini-*` の `upstream_model` にカタログの effort サフィックスとして付与されます。 |
| `count_tokens` | `tiktoken`（デフォルト） \| `estimate` | `responses` および `cursor` provider: ローカルの tiktoken カウント vs. `501 not_supported` フォールバック（[詳細](/ja/guides/effort-and-context/#トークンカウントcount_tokens)）。 |
| `classifier_model` | モデル id | `anthropic` provider 専用。Claude Code のオートモード権限分類器リクエストが使う上流モデル。対象はリクエストの形だけで判定され、それ以外のリクエストはクライアントが要求したモデルのままです。**この provider 内での**差し替えであって、別の provider へのルートではありません — このキーは `anthropic` の上流でのみ受け付けられます。デフォルトは未設定。[Anthropic → オートモードの分類器](/ja/providers/anthropic/#オートモードの分類器) を参照。 |
| `tool_search` | 未設定（「auto」、デフォルト） \| `true` \| `false` | gpt-5.4+ モデルかつフレーバーが xAI/Grok でない場合に、Claude Code のツール検索へネイティブなクライアント実行 `tool_search` プロトコルを使う。未設定時は、すでに動作確認済みのホスト — ChatGPT/Codex バックエンドと `api.openai.com` — でのみネイティブがデフォルトになり、LiteLLM・vLLM・OpenRouter・自前ホストのプロキシなど他のすべての OpenAI 互換エンドポイントはテキストベースのシムのまま。検証済みのカスタムエンドポイントをネイティブへオプトインするには `true`、常にシムを強制するには `false` を設定する。[Codex → ツール検索](/ja/guides/codex/#ネイティブプロトコル) を参照。 |

名前だけのエントリーは、`shunt login claude --name <name> --mode oauth|import|setup-token` で作成した `~/.shunt/accounts/claude/<name>.json` を読み取ります。対話型 CLI はこの 3 つの mode を提示し、リフレッシュ可能な OAuth を推奨します。`--long-lived` は `--mode setup-token` の deprecated alias です。`SHUNT_CLAUDE_ACCOUNTS_DIR` でストアディレクトリを上書きできます。リフレッシュ可能な OAuth/import ファイルは provider が refresh token をローテーションすると同じ場所に更新されるため、ファイルごとに稼働中の owner は 1 つだけにしてください。複数の shunt プロセスで共有したり、独立してコピーしたりしないでください。プロセスごとに個別にプロビジョニングするか、適切な場合は静的な setup token を使ってください。

### `[providers.<name>.retry]`

サポートされる単一クレデンシャル呼び出しにおける**一時的な**上流障害に対する有界のリトライです。対象は `passthrough`/`api_key` の Anthropic パスと、単一クレデンシャルの Responses パス（`api_key`、プールされたアカウントを持たない `chatgpt_oauth` provider、そして xAI プールが空の間だけの `xai_oauth` provider。その場合は従来の `~/.shunt/xai-auth.json` を読みます。空でない xAI プールはプールのルールに従ってローテーションします）です。接続レベルのトランスポートエラー（接続の reset/refused、タイムアウト）が起きると、リクエストを再送します（クライアントにレスポンスのバイトが 1 つも届かないうちに、リクエストボディ全体で）。これらは冪等でない生成 POST であり、上流がすでに課金対象の生成を受け付けている可能性があるため、一時的なレスポンスステータスはリトライしません。現在の Cursor アダプターのストリーミングターンはこのリトライ層で包まれていないため、正規化された `retry` テーブルは効果を持たず、レスポンス前の接続障害はそのまま表面化します。サポートされるどのパスも `4xx` レスポンスをリトライせず、レスポンスボディのストリーミングが始まった後にリトライが始まることはありません。

バックオフはランダム化（full）ジッター付きの指数方式で、`max_backoff_ms` が上限です。サーバーが返す `Retry-After` が優先されます（delta-seconds 形式と HTTP-date 形式の両方に従います）。小数の delta-seconds も受け付けて次の整数秒に切り上げ、形式が不正な値や長すぎる値は無視します。`max_backoff_ms` より長い待機を求められた場合は、予算を超えて待機せず、レスポンスを即座に表面化します。この設定にかかわらず、**`count_tokens` にはリトライを適用しません**。`claude_oauth` / `chatgpt_oauth` / `kimi_oauth` / `xai_oauth` のアカウントプールは独自のアカウントローテーションによるフェイルオーバーを行い、このテーブルの影響を受けません。

```toml
[providers.openai.retry]
max_retries = 2          # デフォルト。0 でリトライを完全に無効化
initial_backoff_ms = 500 # デフォルト
max_backoff_ms = 8000    # デフォルト。従う Retry-After の上限も兼ねる
multiplier = 2.0         # デフォルト。指数成長係数（>= 1.0）
```

| キー | 値 | 意味 |
| :-- | :-- | :-- |
| `max_retries` | 整数（デフォルト `2`、最大 `10`） | 最初の試行後の追加試行回数。`0` でリトライを無効化します。 |
| `initial_backoff_ms` | ミリ秒（デフォルト `500`、`max_retries > 0` のときは `> 0` が必須） | 最初のリトライ前のバックオフ上限（ジッターが `[0, この値]` の範囲で適用される）。試行ごとに `multiplier` 倍に増えます。 |
| `max_backoff_ms` | ミリ秒（デフォルト `8000`、`max_retries > 0` のときは `> 0` が必須） | 個々のバックオフと、従う `Retry-After` の上限。 |
| `multiplier` | 1.0 以上の有限数（デフォルト `2.0`） | 試行ごとにバックオフへ適用する指数成長係数。 |

## `[[routes]]`

レガシーな厳密一致ルーティングエントリ — 一致する `[models.upstream_model]` エントリの後にチェックされます。

> **レガシー:** 厳密なモデル id には、`[[models]]` エントリと `[models.upstream_model]` の使用を推奨します。1つの信頼できる情報源で id のルーティングと公開を同時に行えます。`[[routes]]` は今後もサポートされますが、推奨する厳密ルーティング形式ではありません。

| キー | 必須 | 意味 |
| :-- | :-- | :-- |
| `model` | ✅ | Claude Code が送る正確な `model` id |
| `provider` | ✅ | 設定済みアップストリーム名 |
| `upstream_model` | — | 上流へ転送するモデル id を書き換える |
| `effort` | — | ルート単位の reasoning エフォートオーバーライド。`antigravity` のルートでは、サフィックスのない `gemini-*` の `upstream_model` に合成される effort サフィックスを固定します。 |

## `[[route_prefixes]]`

プレフィックス一致のルーティングエントリ — 厳密ルートの後にチェックされます。

| キー | 必須 | 意味 |
| :-- | :-- | :-- |
| `prefix` | ✅ | モデル id のプレフィックス、例 `gpt-` |
| `provider` | ✅ | 設定済みアップストリーム名 |

## `[[models]]`

[model discovery](/ja/guides/model-discovery/) 向けに `GET /v1/models` が返すエントリ。id は `claude` または `anthropic` で始まる必要があります。さもないと Claude Code が無視します。

トップレベルの `auto_include_builtin_models` キーはデフォルトで `true` です。有効な場合、shunt は管理者が選定した `[[models]]` エントリを先に返し、その後に shunt 自身が検出したモデルを追加します。同一 id は選定したエントリを優先して重複を除きます。`[[models]]` リストだけを公開するには `false` に設定してください — 下記のアップストリーム呼び出しも同時に無効になります。

検出されるモデルは、shunt が実際のアップストリーム一覧を取得できる場合はそこから得られます。`server.default_provider` が Anthropic 種別の場合に、そのアップストリームへ `GET /v1/models` を発行し、認証モードに応じた認証情報を使います。`auth = "passthrough"` では呼び出し元が転送した認証情報を使うため、呼び出し元ごとにその認証情報で利用できる一覧が返ります。ただし、あるスロットに実際のアップストリーム認証情報ではなく shunt 自身の `[server.gateway]` JWT または設定済みの `[server.auth]` クライアントトークンが入っている場合、そのスロットは転送されません。`authorization` と `x-api-key` は個別にフィルタされるため、もう一方のスロットにある本物の認証情報はそのまま転送され、両方のスロットに転送できる認証情報が残らない場合にのみ Discovery は組み込みのスナップショットへフォールバックします。`api_key` では設定済みのキーを使います。`claude_oauth` では、推論と同じ実効アカウントセットから、解決可能かつ無効化されていない最初のアカウントを使います。このセットにはストアから検出されたアカウントが含まれ、`account_scope` の順序が適用されます。Discovery はプール選択、クールダウン、クォータの記録を行いません。そのため、ゲートウェイ所有の認証情報を使う後者 2 つのモードでは、すべての呼び出し元がその認証情報にスコープされたカタログを共有します。shunt はキャッシュしません。`server.default_provider` が Anthropic 種別ではない、認証情報がない、あるいは呼び出しが失敗・タイムアウト（2 秒上限）した場合は、組み込みの Claude カタログのスナップショットにフォールバックします。いずれの場合もこれらの id は専用の `[[routes]]` エントリを必要としません。通常のルーティング規則で解決され、`[[routes]]` と `[[route_prefixes]]` のいずれにも一致しない場合は `server.default_provider` にフォールバックします。

選定したエントリに `[models.upstream_model]` を追加すると、1つの宣言で id の公開、ルーティング、上流 id への変換を行えます。厳密な id のルーティングには、`[[routes]]` の代わりにこの形式を推奨します。順序付き `[[upstreams]]` では、マップに 1 つ以上の `upstream = "backend-id"` ペアを含めることができ、`[[upstreams]]` の宣言順でフェイルオーバーチェーンになります。レガシー `[providers.*]` には宣言済み順序がないため、正確に 1 ペアだけを許可します。その id ではマップが `[[routes]]`、`[[route_prefixes]]`、`server.default_provider` より優先され、各アップストリームのデフォルト `effort` がそのチェーン要素に適用されます。空のマップ、空または空白文字のみのアップストリーム名またはバックエンド id、未知のアップストリーム、同じ id の `[[routes]]` エントリ、`[1m]` または `[1M]` で終わるマップ付き id、あるいはいずれか一方がマップ付きである重複 `[[models]]` id は起動エラーです。client はマッチング前に context-window hint を取り除くため、マップ付き id にこの suffix を含めると、そのエントリには到達できません。マップなしエントリ同士の重複は従来の動作を維持しますが、いずれかが `[models.router]` テーブルを持つ場合は例外です — 下記を参照してください。

```toml
[[models]]
id = "claude-opus-4-8"
display_name = "Claude Opus 4.8"

[models.upstream_model]
codex = "gpt-5.2"
```

| キー | 必須 | 意味 |
| :-- | :-- | :-- |
| `id` | ✅ | Claude Code に公開されるモデル id |
| `display_name` | — | `/model` ピッカーに表示されるラベル |
| `upstream_model` | — | 設定済みアップストリーム名からバックエンドモデル id へのマップ。順序付き `[[upstreams]]` は複数エントリのフェイルオーバーチェーンを許可し、レガシー provider は 1 エントリだけを許可 |

### `[models.router]`（オプション）

広告する id ひとつに対するリクエスト単位のルーティングです。宛先をひとつ指定する代わりに
`[models.router]` テーブルを置き、その `type` キーがルーティングアルゴリズムを選び、
アルゴリズムが宛先を選びます。このテーブルと
[`[models.subagents]`](#modelssubagentsオプション) オーバーレイがなければ、`[[models]]`
エントリは従来どおりに動作します。type の選び方は[ルーティングの概要](/ja/guides/routing/)を
参照してください。

shunt が通常使う `kind` や `mode` ではなく `type` を使うのは、**shunt 自身の命名規約に対する
意図的な例外**であり、リファレンスでそう明記するのはこの 1 か所だけです。ルーティング
アルゴリズムは [NVIDIA-NeMo/Switchyard](https://github.com/NVIDIA-NeMo/Switchyard) 由来
で、キー名をそのままにしておけば、上流のスキーマ文書と `type` の値を訳し直さずにそのまま
持ち込めます。

どのルーターが指定するターゲットも通常の公開モデル id で、通常のラダーで 1 ホップで
解決されます。クライアントに返される id は要求された id のままです。

| `type` | 選び方 | リクエストボディを読むか |
| :-- | :-- | :-- |
| `stage_router` | 直近の tool-result メタデータからターンごとに | 読む — `tool_use.name` と `tool_result.is_error` のみ |
| `auto` | 同じルーターを上流のプリセットで | 同上 |
| `random` | 重み付き抽選、既定ではセッション固定 | 読まない |
| `noop` | 選ばない — 空のメッセージを返す | 読まない |
| `prefill_router` | 直近のユーザーターンを読む学習済み分類器（`prefill-router` ビルドが必要） | 読む — ユーザーターンのテキスト |
| `llm_classifier` | LLM ジャッジの判定。いつ尋ねるかは `classify_trigger` が決めます。`mode = "escalation"` では、完成した効率側のターンに対するジャッジの判断 | 読む — パッケージのプロンプト、または自分で書いたプロンプトでトランスクリプトを読みます |
| `composite` | LLM ジャッジがステージルーターの fall-open ティアを決めます | 読む — ジャッジはトランスクリプトを、シグナルは tool-result メタデータを |
| `advisor` | 1 つの実行モデルがすべてのターンを提供し、より強力なレビュアーがその締めくくりのターンを承認するか差し戻します | 読む — レビュアーのためにトランスクリプトを |

`llm_classifier` の [`mode = "escalation"`](#mode--escalation) と
[`type = "advisor"`](#type--advisor) は判定が出るまでターンを留め置くため、クライアントが
ストリーミングを求めた応答を shunt がバッファリングする唯一のルートです —
[留め置くターン](#留め置くターン-escalation-と-advisor)を参照してください。`prefill_router` は、
既定で無効な `prefill-router` カーゴフィーチャーを有効にしてビルドしたバイナリでのみ利用
できます — [後述](#type--prefill_router)。

同じエントリに `[models.router]` と `[models.upstream_model]` を併記することはできません。

#### `type = "stage_router"`

コンテンツ認識のティア選択です。エントリが**2 つ**（強力なティアと効率的なティア）を指定
し、リクエストの直近の tool-result 履歴にターンごとの選択を任せます。シグナルとヒステリ
シスの仕組みは[ステージルーターガイド](/ja/guides/stage-router/)を参照してください。

```toml
[[models]]
id = "claude-auto"
display_name = "Auto (stage router)"

[models.router]
type = "stage_router"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `stage_router` |
| `capable_target` | ✅ 必須 | 難しい推論・調査・エラー復旧を担当するモデル id |
| `efficient_target` | ✅ 必須 | 計画が固まった後の定型作業を担当するモデル id |
| `picker` | `efficient_first` | シグナルが決め手に欠ける場合に使うティア。`efficient_first` または `capable_first` |
| `confidence_threshold` | `0.5` | シグナルに基づいて判断するための最小スコアラー信頼度、`(0.0, 1.0]` |
| `recent_turn_window` | `3` | スコアラーに渡すアシスタントのツール結果ターン数。最小 `1` |
| `min_dwell_turns` | `3` | 下降が発火できるようになるまでティアを保持するターン数。ティアを選んだターンから数えるため、`0` と `1` はどちらも下限なしを意味します |
| `deescalate_threshold` | `0.75` | ティアを*下げる*ために必要な信頼度。既定値は `confidence_threshold` の既定値より高く、下げる方向をより難しくしていますが、2 つの値はそれぞれ独立に範囲検査されるため、`confidence_threshold` より低い値も受け付け、ロード時に警告を出します |
| `session_ttl_seconds` | `3600` | 静かなセッションの固定ティアが維持される時間 |
| `capable_hold_turns` | `0` | シグナルによる上昇のあと強力なティアを保持するターン数。それらのターンはルートソース `capable_hold` として報告され、保持は証拠ではないので固定ティアをどちらの方向にも動かせません。既定値の `0` は固定の挙動を従来どおりに保ちます。上流自身の既定値は `2` です |
| `cache_aware` | `false` | プロンプトキャッシュを失うコストが高すぎる切り替えなら、セッションを現在のティアにとどめます。そのターンはルートソース `cache_stay` として報告されます。[切り替えのキャッシュコストを確認する](/ja/guides/stage-router/#切り替えのキャッシュコストを確認する)を参照 |
| `max_cache_penalty` | `2.5` | そのチェックの上限。切り替えがとどまるより高く、かつキャッシュを失わなかった場合に切り替え先が請求する額のこの倍数を超えるときに止めます。`1` 以上の有限の数でなければならず、`cache_aware = true` なしで設定すると起動エラーです |

`cache_aware` と `max_cache_penalty` は `type = "stage_router"` でのみ受け付けます。`composite`
や `auto` のエントリにどちらかを書くと起動エラーです。

#### `[models.router.tool_semantics]`（オプション）

ルーター 1 つについて、shunt 組み込みの Claude Code ツール語彙を広げる 4 つのリストです。
組み込みテーブルを置き換えるのではなく、その**後に**適用されるため、テーブルが分類せずに
残した名前 — `Bash`、`Skill`、`mcp__*` のサーバーツール — にだけ届きます。組み込みテーブル
がすでに observe、mutate、plan に分類している名前（`Read`、`Edit`、`TodoWrite` など）を
指定すると**起動エラー**です。空白を含む名前（`" Read "`、`"some tool"`）も同様です。
名前は厳密に一致させるため、空白の付いた名前は実行時に何にもマッチしません。

```toml
[models.router.tool_semantics]
observe = ["mcp__jbcontext__code_search"]
mutate = []
plan = []
new = []
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `observe` | `[]` | 何も変えずに読むだけのツール名 |
| `mutate` | `[]` | 状態を変えるツール名。ファイル全体の書き込みとして採点されます |
| `plan` | `[]` | 計画または委譲を行うツール名 |
| `new` | `[]` | スコアラーが新規導入ツールとして数える名前 |

4 つのうちどれかを編集すると、次のロードでそのルーターの既存セッション固定が破棄されます。
しきい値を編集したときと同じです。

#### `[models.router.handoff_notes]`（オプション）

シグナルがティアを動かしたターンに限り、**アップストリームへ送る**リクエストにシステム
ブロックを 1 つ追加して、引き継いだモデルに理由を伝えます。

```toml
[models.router.handoff_notes]
escalation_note = "the previous model was stalling; pick up the diagnosis"
deescalation_note = "routine work resumes"
only_on_wrong_signal_escalation = true
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `escalation_note` | — | シグナルがターンを強力なティアへ上げたときに追加します |
| `deescalation_note` | — | スコアラーが作業を効率的なティアへ戻したときに追加します |
| `only_on_wrong_signal_escalation` | `true` | `escalation_note` をシグナル主導の上昇（ルートソース `override` と `dimensions`）に限定します。`false` にするとスコアラーによるすべての上昇で追加します |

ノートは `system` 配列の**末尾**に新しいブロックとして入ります。Claude Code の attribution
ブロックには触れません。空のノートは起動エラーです。どのターンにノートが付くか、そして
切り替えのたびにプロンプトキャッシュミスを払う理由は、
[ステージルーターガイド](/ja/guides/stage-router/#引き継ぐモデルに理由を伝える)にあります。

#### `[models.router.classifier]`（オプション）

シグナルだけでは決められないターンのための LLM **ジャッジ**です。このテーブルを置くと、
そのエントリはジャッジ呼び出しを行うレーンに移ります。スコアラーが決められなかったターン
— 本来ならルートソース `fall_open` として報告されるターン — のうち、ピンが押さえていない
セッションのターンで、shunt はジャッジに尋ね、その判定でルーティングします。
`type = "stage_router"` でのみ受け付けます。

```toml
[models.router.classifier]
target = "claude-haiku-4-5"
base_threshold = 0.5
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `target` | ✅ 必須 | ジャッジの公開モデル id。尋ねるだけで、クライアントに提供されることはありません |
| `base_threshold` | `0.5` | サポート対象のタスクを効率ティアに留める `p_solve` の下限。`(0.0, 1.0]` |
| `classify_trigger` | `every_request` | ジャッジを呼びうるタイミング。`every_request` は決着しなかったどのターンでも呼びます（ツールの継続ターンを含む）。`user_turn` は直近のメッセージが人間のユーザーターンのとき — `role: user` で、`tool_result` ではないブロックを少なくとも 1 つ持つとき — だけ呼びます。そのためツールの継続ターンは新たなジャッジ呼び出しを払わず、セッションのピンに乗ります。`new_session` はここでは `every_request` とまったく同じ挙動で、これは上流も同じことを述べています — このルーターは決定をすでに shunt 自身のセッションピンに保持しているからです |

ジャッジのターゲットはティアのターゲットと同じ 1 ホップ規則に従い、**passthrough** ルートに
解決されてはいけません — ジャッジ呼び出しからは呼び出し元の資格情報が取り除かれるので、
そうしたターゲットは起動エラーです。`auth = "none"` は受け付けられます。ジャッジが決めた
ターンはルートソース `llm-classifier`（`cache_aware` がその切り替えを止めたときは `cache_stay`）
として報告され、ジャッジの失敗は種類を問わず
`fall_open` に解決されます。ジャッジの資格情報、アドミッション、失敗がどう働くかは
[ステージルーターガイド](/ja/guides/stage-router/#ジャッジのフォールバック)にあります。

#### 呼び出しごとの上限

6 つのキーが、エントリが行うすべての内部呼び出しに上限を課します。これらはその呼び出しを
行うテーブルに置きます — `classifier` を持つ `stage_router`、`llm_classifier`、
`composite`、`advisor` といった driven タイプの `[models.router]` と、classifier 形式の
[`[models.subagents]`](#modelssubagentsオプション) オーバーレイ（自分の分を別に持ちます）
です。上限を超えるとアップストリーム呼び出しはキャンセルされます。各値は最低でも `1` で、
`0` はそのキーを示す起動エラーです。

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `judge_timeout_ms` | `30000` | ストリーミングしないジャッジ呼び出しのエンドツーエンド期限。ヘッダー*と*ボディの両方を覆うので、`200` を返したあと止まった応答もここで打ち切られます |
| `judge_max_response_bytes` | `65536` | 収集するジャッジ応答の最大サイズ。これを超えると `fall_open` に解決されます |
| `gated_max_bytes` | `8388608` | 保持するターンの最大サイズ。SSE フレームのバイト数、または JSON ボディ |
| `gated_idle_ms` | `60000` | 保持するターンで完成したコンテンツフレーム間に許される最大間隔。SSE のキープアライブ(`event: ping` フレームと `:` コメントフレーム)ではリセットされず、チャンク境界で分割されたフレームは分類前に再結合されます |
| `gated_max_duration_ms` | `600000` | 保持するターンの実時間上限。ヘッダーとボディの両方を覆います |
| `max_judge_calls` | `8` | 1 セッションが行えるジャッジ呼び出し数。呼び出しを送る時点で数え、払い戻しはしません。委譲されたエージェント id ごとに専用の予算があり、エージェント id のない委譲ターンはセッションごとに別の予算を 1 つ共有します。ジャッジ呼び出しをしないターンが拒否されることはありません。留め置くターンそのものはジャッジ呼び出しではないので数えません |

`gated_*` の 3 つのキーは、[`escalation`](#mode--escalation) や [`advisor`](#type--advisor)
のエントリで**留め置かれる**ターン、つまり判定が出るまで shunt が手元に留めるターンに上限を
課します。それ以外のエントリには留め置くターンがないので、これらのキーが課す上限もありません。

バイト上限とアイドル上限は、アダプターが非ストリーミングの応答を自分で組み立てる箇所、つまり
shunt が応答を収集する前にも適用されます。バイト上限が数えるものは、そのアダプターが受け取る
ものに従います。Anthropic、Gemini、HTTP 経由の Responses は届いたボディそのもの、Codex
WebSocket はイベントごとのタイプとペイロードの compact JSON、Antigravity は行終端を含む CLI
の stdout、Cursor は保持するテキストとツール呼び出しのフィールドです。アイドル間隔は
WebSocket のイベント間(最初のイベントを待つ間を含む)と、内容を含む Antigravity の出力行の
間で計ります。ツールステップだけではリセットされません。OpenAI Responses の宛先では、
リクエストを送った時点から間隔を計ります。そのため、応答ヘッダーや、WebSocket のハンドシェイク(プール済み接続なら生存確認)と最初のイベントを
待つ時間も間隔に含まれます。shunt がローカルでトークンを数える時間(最大 1 秒)は応答を読むのと
並行して進むので、間隔を過ぎて届いた応答はそのまま打ち切られます。エラー応答の本文も同じ間隔の
中で読みます。`chatgpt_oauth` のアカウントプールのアカウントがすべて失敗したあとに中継する
エラー本文は、最後のアカウントが失敗した時点から計り直した間隔の中で読みます。OpenAI Responses
の宛先では、エラー本文の読み取りは 5 秒で終わります。それまでに 1 バイトも届かない本文は、間隔がそれより長くても停止と
みなして打ち切ります。届き始めたものの読み終わらなかった本文は、そのステータスを示すメッセージに
置き換えて、ステータスとともに中継します。リクエストを送り直すと、間隔も計り直します。こうした呼び出しの途中で Antigravity
のモデルカタログのキャッシュが空で取得が走る場合も、同じ上限で読みます。上限に達したカタログは、
カタログなしで shunt が推測するモデル id にフォールバックし、次のクライアントターンが改めて
取得します。

#### `type = "llm_classifier"`

LLM **ジャッジ**がターン全体を決めます。エントリにはジャッジと、ジャッジが選べる宛先と、
3 つある判定の形のどれかを決める `mode` を書きます。ここでは `capability` と `custom` を
説明します。`escalation` は[別の節](#mode--escalation)で扱います。

`mode` は**必須**で、`capability` を既定値にする上流のスキーマとは異なります。
[LLM 分類器ガイド](/ja/guides/llm-classifier/)を参照してください。

**`mode = "capability"`** — パッケージのジャッジがタスクの解決確率を返します。その値が
`base_threshold` 以上ならターンは `weak_target` へ、下回れば `strong_target` へ行きます。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `llm_classifier` |
| `mode` | ✅ 必須 | `capability` |
| `classifier_target` | ✅ 必須 | ジャッジの公開モデル id、または[決定モデル](#decision_modelsnameオプション)の名前。尋ねるだけで提供はしません |
| `strong_target` | ✅ 必須 | ジャッジが自信を持てなかったタスクが行くモデル id |
| `weak_target` | ✅ 必須 | ジャッジが解けると見たタスクが行くモデル id |
| `base_threshold` | ✅ チャットモデルのジャッジでは必須 | それでも `weak_target` に送る解決確率の下限。`(0.0, 1.0]`。決定モデルのジャッジと併用すると拒否されます |
| `threshold_step` | `0.0` | 有限かつ非負。不確実な判定には 1 回、サポート外の判定には 2 回、一致しない判定には `unmatched_steps` 回（既定値は 1 回）加算されます。`base_threshold + 2 × threshold_step` は `1.0` 以下である必要があります |
| `unmatched_steps` | `1` | 一致しない判定に `threshold_step` を加算する回数。`0`、`1`、`2` のいずれか。`threshold_step` が `0` の間は効果がありません |
| `prompt` | パッケージのプロンプト | パッケージの capability プロンプトを置き換えます。スキーマは構造化出力の設定として別に送られるため、プロンプトに `{{RESPONSE_SCHEMA}}` を含めてはならず、空白だけでもいけません |
| `decision` | — | 決定モデルのジャッジ専用の [`decision` テーブル](#decision-テーブル) |

[決定モデル](#decision_modelsnameオプション)のジャッジでは、`base_threshold`、
`threshold_step`、`unmatched_steps`、`prompt`、`max_output_tokens` は拒否されます。

**`mode = "custom"`** — プロンプトと JSON Schema を自分で与え、JSON Pointer が判定から
**モデルグループ名**を取り出します。そのグループの最初のモデルがターンを処理します。
`any` と `judge` は予約された必須のグループで、それ以外の名前はすべてあなたのものです。
1 つのエントリが 3 つ以上のモデルから選べるのはこのためです。

```toml
[models.router]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
prompt = "このターンのターゲットをちょうど 1 つ選んでください。レスポンススキーマに一致する JSON だけを返してください。"
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `llm_classifier` |
| `mode` | ✅ 必須 | `custom` |
| `models.any` | ✅ 必須 | 選択されうるすべての宛先。他の回答グループのターゲットはすべてここにも現れる必要があり（`judge` は対象外）、欠けていると起動エラーです |
| `models.judge` | ✅ 必須 | 順序付きのジャッジ候補を 1 つ以上。尋ねるだけで提供はしません |
| `models.<名前>` | — | 自分で名付けたグループ。判定がその名前を挙げると、グループの最初のモデルが選ばれます |
| `default_target` | ✅ 必須 | 使える判定が得られなかったときのグループ。`judge` を除く設定済みのグループで、空であってはいけません |
| `prompt` | ✅ 必須 | ジャッジのシステムプロンプト。空白だけではいけず、`{{RESPONSE_SCHEMA}}` を含めてもいけません — スキーマは別に送られます |
| `response_schema` | ✅ 必須 | 内側の JSON Schema を収めた TOML 文字列。JSON オブジェクトとしてパースできる必要があり、プロバイダー側のラッパーは shunt が付けます |
| `policy` | ✅ 必須 | `{ type = "target_selector", selector = "…" }` の形。`selector` は `/target` のような、判定の内部を指す JSON Pointer です |

両モードが共通して持つキーと、6 つの[呼び出しごとの上限](#呼び出しごとの上限)は次のとおり
です。

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `classify_trigger` | `every_request` | ジャッジを走らせるタイミング。`every_request` はツールの継続ターンも含めて毎ターン判定します。`user_turn` は新しい人間のユーザーターンごとに判定し、その間のツール呼び出しではそのターゲットを保持します。`new_session` は一度だけ判定し、セッション中はそのターゲットを使い続けます |
| `message_hash_fallback` | `false` | セッション id を送らないクライアント向けに、最初のユーザーメッセージで保持のキーを取ります。`classify_trigger = "new_session"` が必要で、他のトリガーで設定すると起動エラーです |
| `recent_turn_window` | 未設定 | 設定すると、ジャッジが追加で見る直近のターン数。最低でも `1`。決定モデルのジャッジには常にウィンドウがあり、未設定なら `10` です |
| `judge_max_images` | 未設定（上限なし） | 最新のユーザーメッセージの画像のうち、ジャッジが見られる数。`0` ならテキストと画像ごとのプレースホルダーを送ります。正の上限は画像を切り詰めません。判定するターンが上限を超えると、ジャッジ呼び出しなしで既定のターゲットへ行き、結果は `input_rejected` です。classifier 形式の [`[models.subagents]`](#modelssubagentsオプション) でも使え、`escalation` と `composite` では使えません。[ジャッジが見る画像](/ja/guides/llm-classifier/#ジャッジが見る画像)を参照 |
| `max_output_tokens` | `4096` | ジャッジの判定に対する完了トークンの上限。最低でも `1` |

ジャッジ呼び出しがどのように失敗しても、`max_judge_calls` に拒否されても、あるいは判定するターンが
`judge_max_images` を超えても、ターンは
アルゴリズムの既定値 — `capability` モードなら `strong_target`、`custom` モードなら
`default_target` グループの最初のモデル — へ、ルートソース `classifier_fail_open` で行きます。
`count_tokens` プローブがジャッジを呼ぶことはありません。保持、予算、プローブの挙動は
[LLM 分類器ガイド](/ja/guides/llm-classifier/#ジャッジが走るタイミング)にあります。

[決定モデル](#decision_modelsnameオプション)を除くすべてのターゲットとジャッジは、ステージ
ルーターと同じ 1 ホップ規則に従う通常の公開モデル id で、チャットモデルのジャッジは
**passthrough** ルートに解決されてはいけません。理由は[上](#modelsrouterclassifierオプション)
のとおりです。

#### `mode = "escalation"`

`llm_classifier` の 3 つ目のモードは、各セッションを `weak_target` で始め、各ターンを
留め置いて、**完成した**ターンをジャッジに判定させます。同じ種類の失敗について新しい証拠を
挙げる昇格の判定が `confirmations` 回続くとセッションが固定され、そのターンと以後のすべてのターンを `strong_target` が提供します。復帰ポリシーを置くと、セッションを元に戻せます。
[エスカレーションガイド](/ja/guides/escalation/)を参照してください。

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

# [models.router.escalation.deescalation]   # 任意の復帰ポリシー
# strong_min_calls = 4
# strong_max_calls = 12
# confirmations = 2
# weak_cooldown_calls = 2
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `llm_classifier` |
| `mode` | ✅ 必須 | `escalation` |
| `classifier_target` | ✅ 必須 | 軌跡ジャッジの公開モデル id。尋ねるだけで、提供はしません |
| `strong_target` | ✅ 必須 | セッションが固定されたあとに提供するモデル id |
| `weak_target` | ✅ 必須 | 固定前に提供するモデル id。`classifier_target` と同じ id でも構いません |
| `prompt` | パッケージのプロンプト | パッケージの軌跡ジャッジプロンプトを置き換えます |
| `max_output_tokens` | `4096` | ジャッジ判定の完了トークン上限。最低でも `1` |
| `escalation.confirmations` | `2` | 固定に必要な、連続した昇格判定の数。各判定は同じ種類の失敗について新しい証拠を挙げる必要があります。最低でも `1`。`1` より大きい値にはセッション id が必要です。ないと毎ターンが 0 から始まり、セッションはいつまでも固定されません |
| `escalation.recent_turn_window` | `28` | ジャッジに見せる直近のメッセージ数。最低でも `1` |
| `escalation.window_message_chars` | `500` | そのウィンドウ内のメッセージごとの文字数上限。最低でも `50` |
| `escalation.deescalation` | — | 復帰ポリシー。省くと、固定されたセッションは `strong_target` にとどまります |
| `escalation.deescalation.strong_min_calls` | ✅ 必須 | 強力なターゲットのターンを何回目から留め置いて判定するか。セッションを固定したターンが 1 回目です。最低でも `1`。固定したターンはライブで提供するため、`1` は `2` と同じ動作になります |
| `escalation.deescalation.strong_max_calls` | — | 絶対の上限。強力なターゲットのターンがこの回数に達すると、次のターンは判定なしで `weak_target` から始まります。`strong_min_calls` 以上でなければなりません。省くと上限はありません |
| `escalation.deescalation.confirmations` | ✅ 必須 | 復帰に必要な、連続した復帰判定の数。最低でも `1` |
| `escalation.deescalation.weak_cooldown_calls` | `0` | `strong_max_calls` で強制的に復帰したあと、ジャッジを呼ばずに提供する効率側のターンの数 |

`[models.router.escalation]` テーブルは任意です。省くと 3 つの既定値が使われ、これは上流が
ベンチマークした設定です。6 つの[呼び出しごとの上限](#呼び出しごとの上限)は
`[models.router]` に置きます。classifier 形式の
[`[models.subagents]`](#modelssubagentsオプション) オーバーレイは引き続き
`mode = "custom"` のみです。

復帰ポリシーにはセッション id が必要です。このポリシーのジャッジ呼び出しは、効率側のターンと
同じ `max_judge_calls` を使うので、追加するときはこの上限を引き上げてください。
[効率側のターゲットへの復帰](/ja/guides/escalation/#効率側のターゲットへの復帰)を参照して
ください。

`classifier_target` と違い、`weak_target` は **passthrough** ルートでも構いません。
留め置くターンのルートソースと失敗時の扱いは
[留め置くターン](#留め置くターン-escalation-と-advisor)を参照してください。

#### `type = "composite"`

ジャッジがステージルーターの fall-open ティアを決め、シグナルの採点には手を触れません。
stage テーブルは **`picker` を受け付けません** — そのティアは classifier が供給するから
です。したがってここに `picker` を書くと起動エラーです。
[コンポジットガイド](/ja/guides/composite/)を参照してください。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `composite` |
| `classifier.target` | ✅ 必須 | ティアジャッジの公開モデル id、または[決定モデル](#decision_modelsnameオプション)の名前。尋ねるだけで提供はしません |
| `classifier.base_threshold` | ✅ チャットモデルのジャッジでは必須 | それでも効率ティアに送る `p_solve` の下限。`(0.0, 1.0]`。決定モデルのジャッジと併用すると拒否されます |
| `classifier.classify_trigger` | ✅ 必須 | `user_turn` は人間が話すたびにティアを選び直し、`new_session` は一度選んで保持します。`every_request` はここでは**拒否**されます — ツールの 1 ステップごとにジャッジを呼ぶコストこそ、このタイプが避けようとしているものだからです |
| `classifier.message_hash_fallback` | `false` | セッション id を送らないクライアント向けに、最初のユーザーメッセージをハッシュしてティアを保持します |
| `classifier.decision` | — | 決定モデルのジャッジ専用の [`decision` テーブル](#decision-テーブル) |
| `stage.capable_target` | ✅ 必須 | 強力なティア |
| `stage.efficient_target` | ✅ 必須 | 効率的なティア |
| `stage.confidence_threshold` | ✅ 必須 | 決定的なシグナルに必要な裏付けの度合い。`(0.0, 1.0]` |
| `stage.recent_turn_window` | `3` | シグナルを計算する対象となる直近の tool result 数。最低でも `1` |
| `stage.capable_hold_turns` | `0` | シグナルがティアを切り替えたあと、そのティアを保持するターン数。両方向に働き、上への切り替え後はルートソース `capable_hold`、下への切り替え後は `efficient_hold` として報告されます。`classify_trigger = "user_turn"` では新しいユーザーターンが保持を解除します。shunt の既定は `0`、上流は `2` です |
| `stage.tool_semantics` | — | [`[models.router.tool_semantics]`](#modelsroutertool_semanticsオプション) と同じ 4 つのリストで、規則も同じです。`bash` や `exec` など libsy の組み込み名も拒否されます |

6 つの[呼び出しごとの上限](#呼び出しごとの上限)は、どちらのサブテーブルでもなく
`[models.router]` に置きます。classifier が届かなかったターンは
`stage.efficient_target` に fall-open し、これはボディのない面が報告する値でもあります。

#### `type = "advisor"`

1 つの**実行モデル**（executor）がクライアントに見えるすべてのターンを提供します。より強力な
**アドバイザー**（advisor）が、実行モデルの締めくくりのターンをクライアントが見る前に
レビューし、留め置いたターンを承認するか、実行モデルに作業のやり直しを指示します。
アドバイザーがターンを提供することはありません。
[advisor ゲートガイド](/ja/guides/advisor/)を参照してください。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `advisor` |
| `executor_target` | ✅ 必須 | クライアントに見えるすべてのターンを提供します |
| `advisor_target` | ✅ 必須 | 留め置いたターンをレビューします。提供はしません |
| `gate_trigger` | `no_tool_call` | レビューを起こす条件。`no_tool_call`（実行モデルがツール呼び出しなしで終えた最初のターン）または `pattern` |
| `gate_trigger_pattern` | 未設定 | `pattern` トリガーの正規表現。アンカーなしで検索します。`pattern` では空でない値が必須で、`no_tool_call` で設定すると起動エラーです |
| `max_reviews` | `1` | セッションごとに許されるレビュー数。最低でも `1`。`x-claude-code-session-id` のないリクエストはそれ自体を 1 つのセッションとして数えるため、セッションのない呼び出し元どうしで予算を共有することはありません |
| `gate_stall_turns` | `0` | 会話にこの数のアシスタントターンがたまると、作業途中のチェックポイントとして 1 ターンをレビューします。`0` で無効 |
| `gate_min_tool_results` | `0` | `no_tool_call` のターンをレビュー対象にする前に会話に必要な tool result 数 |
| `advisor_max_tokens` | `2048` | レビュー 1 回あたりの出力トークン上限。最低でも `1` |
| `advisor_temperature` | 未設定 | レビューのサンプリング温度。未設定ならレビューのリクエストから省きます |
| `transcript_max_chars` | `200000` | アドバイザーに送るトランスクリプトの上限。長い場合は中央を削ります。最低でも `256` |
| `fail_open` | `true` | レビューが失敗したら留め置いたターンを提供します。`false` なら代わりにリクエストを `502` で失敗させます — セッションが `max_judge_calls` を使い切ったためレビューを送らなかった場合も同様です。失敗したレビューはやはりその結果（例：`upstream_error`、`timeout`）として数え、`max_judge_calls` が拒否したレビューは `budget_exhausted` として数えます |
| `reviewer_system_prompt` | パッケージのプロンプト | APPROVE/REDO のレビュアープロンプトを置き換えます |
| `redo_feedback_prefix` | パッケージのプロンプト | 実行モデルに差し戻す REDO 計画の前に置く文言を置き換えます |

6 つの[呼び出しごとの上限](#呼び出しごとの上限)は `[models.router]` に置きます。

`advisor_target` と違い、`executor_target` は **passthrough** ルートでも構いません。
セッションにレビューの予算が残っているあいだは、実行モデルのすべてのターンを留め置きます —
[留め置くターン](#留め置くターン-escalation-と-advisor)を参照してください。

#### 留め置くターン: escalation と advisor

**留め置かれる**（gated）ターン — 固定前の escalation の効率側ターン、復帰ポリシーが判定する
強力なターゲットのターン、またはレビュー予算が残るセッションの advisor の実行モデルのターン — は、先に作って留め置き、判定が出てから
はじめて提供します。応答ヘッダーは再生が始まるときにはじめて確定します。ほかのターンは
これまでとまったく同じようにストリーミングされます。呼び出し元のモードをどう保つか、何を
完成したターンとみなすか、留め置くことに何のコストがかかるかは
[ルーティングの概要](/ja/guides/routing/#留め置くターン)にあります。

`x-gateway-route-source` — および `shunt.router.decisions` の `source` ラベル — が何が起きた
かを示します。

| ソース | エントリ | 意味 | 配信 |
| :-- | :-- | :-- | :-- |
| `escalation_weak` | escalation | ジャッジが効率側のターンを通しました。辞退したか、昇格の連続回数がまだ `confirmations` に満たないかのどちらかです。強制的な復帰のあとの、判定しない期間のターンも含みます | 再生 |
| `escalation_latch` | escalation | このターンかそれ以前にセッションが固定され、強力なターゲットがターンを提供しました | ライブ |
| `escalation_strong` | escalation | 復帰ポリシーがあるとき、強力なターゲットのターンを留め置いて判定しました。判定がどうであってもそのターンを提供します | 再生 |
| `escalation_fallback` | escalation | 効率側のターンが失敗したか、終端マーカーの前に切れたか、アップストリームがコンテキストウィンドウに対して長すぎるとして拒否したため、強力なターゲットがターンを提供しました。復帰ポリシーがあれば、留め置いた強力なターゲットのターンが完了前に切れたため、効率側のターゲットが提供したターンも含みます。ジャッジは呼んでいません | ライブ |
| `classifier_fail_open` | escalation | 効率側でも強力なターゲットでも、留め置いたターンが完成したあとでジャッジが失敗したため、そのターンを提供しました | 再生 |
| `advisor_approve` | advisor | 実行モデルのターンをレビューし、承認しました | 再生 |
| `advisor_pass` | advisor | 実行モデルのターンをレビューなしで提供しました。ゲートに該当しなかった（たとえばツール呼び出しで終わるターン）か、レビューを予約できませんでした | 再生 |
| `advisor_fail_open` | advisor | 完成した実行モデルのターンのあとでレビューが失敗したため、そのターンを提供しました | 再生 |
| `advisor_redo` | advisor | レビュアーが REDO と答えました。捨てたターンは送っておらず、これは実行モデルの再実行です | ライブ |
| `advisor_exhausted` | advisor | セッションの `max_reviews` を使い切ったか、レビューモデルの呼び出しが 3 回失敗したため（失敗した呼び出しは `max_reviews` を払い戻します）、実行モデルがバッファリングなしでストリーミングします | ライブ |
| `gated_error` | 両方 | 留め置いたターンを提供できませんでした — 下記を参照 | エラー |

**何かが失敗したとき:**

| 失敗したもの | `escalation` | `advisor` |
| :-- | :-- | :-- |
| 留め置くターンが `gated_*` の上限を超えた、または終端マーカーの前に終わった | ヘッダーを送る前に捨て、強力なターゲットがターンをライブで提供します（`escalation_fallback`）。留め置いた強力なターゲットのターンなら効率側のターゲットが提供し、そのターンは回数に数えず、次のターンは `strong_target` から始まります | ヘッダーを送る前に捨て、リクエストは Anthropic エラー形式のゲートウェイ所有の `502` で失敗します（`gated_error`）。REDO でもフェイルオーバーの試行でもありません — アップストリームはすでに `2xx` で応答しています |
| 留め置く呼び出しのアップストリームがコンテキストウィンドウに対して長すぎるとしてターンを拒否した：`error.message` に — メッセージに該当する文言がなければ JSON かどうかを問わず生の本文全体に — `prompt is too long`、`maximum number of tokens`、`context window`、`context length` のいずれかを含む `400` | 強力なターゲットがターンをライブで提供します（`escalation_fallback`）。留め置いた強力なターゲットのターンなら、そのまま中継します（`gated_error`） | クライアントがコンテキストを圧縮できるよう、そのまま中継します（`gated_error`） |
| 留め置く呼び出しのアップストリームがそれ以外のエラーのステータスで応答した | ライブのターンと同じく、アップストリームの `retry-after` を付けてクライアントにそのまま中継します（`gated_error`）。`chatgpt_oauth` のアカウントプールのアカウントがすべて尽きた場合も同じです | そのまま中継します（`gated_error`） |
| 完成したターンのあとでジャッジやレビューが失敗した — タイムアウト、大きすぎる応答やパースできない応答、アップストリームのエラー、`max_judge_calls` の使い切り | 留め置いたターンを提供します（`classifier_fail_open`）。強力なターゲットのターンなら回数にも数え、復帰の判定は数え直しになります。判定する番になったものの、始まる時点で `max_judge_calls` を使い切っている強力なターゲットのターンは留め置かず、ライブでストリーミングし（`escalation_latch`）、`budget_exhausted` として数えます | `fail_open = true` なら実行モデルのターンを提供し（`advisor_fail_open`）、`fail_open = false` ならリクエストはゲートウェイ所有の `502` で失敗します（`gated_error`）。`max_judge_calls` がレビューを拒否した場合も同様です。失敗したレビューはやはりその結果（例：`upstream_error`、`timeout`）として数え、`max_judge_calls` が拒否したものは `budget_exhausted` として数えます |

#### `type = "auto"`

上流のステージルータープリセットです。`picker = "efficient_first"` と
`confidence_threshold = 0.5` を使い、他のステージキーはすべて shunt の既定値になります。
`type` のほかは 2 つのターゲットしか受け付けないので、他のステージキーを設定したい場合は
`type = "stage_router"` を使ってください。これには `[models.router.classifier]` と
呼び出しごとの上限キーも含まれます — プリセットにジャッジはなく、`auto` エントリに
classifier テーブルを置くと起動エラーです。

```toml
[[models]]
id = "claude-quick"

[models.router]
type = "auto"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
```

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `auto` |
| `capable_target` | ✅ 必須 | `stage_router` と同じ |
| `efficient_target` | ✅ 必須 | `stage_router` と同じ |

#### `type = "random"`

2 つ以上のターゲットに重みを付けてトラフィックを分けます。カナリア用です。既定では
Claude Code のセッション 1 つが同じ枝に留まります。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `random` |
| `targets` | ✅ 必須 | トラフィックを分けるモデル id |
| `weights` | 均等 | ターゲットごとに 0 以上の重みを 1 つ。`0` はそのターゲットを無効にします。各重みは有限でなければならず、その合計も有限である必要があります — 合計が無限大にあふれるリストは読み込み時に拒否されます |
| `seed` | `0` | `session` アフィニティではハッシュのソルト、`request` アフィニティでは抽選のシード |
| `affinity` | `session` | `session` は 1 セッションを 1 つの枝に固定し、`request` はリクエストごとに抽選します |

`affinity = "session"` では、枝は `sha256(seed ‖ model ‖ セッション id)` を重みの範囲に
写した値です。`x-claude-code-session-id` のないリクエストは、そのリクエストだけの重み付き
抽選を行います。セッションアフィニティはアクセス制御ではなく固定（stickiness）です。
リクエストボディのない面は、重みが正の最初のターゲットを報告します。
[ルーティングの概要](/ja/guides/routing/#random)を参照してください。

#### `type = "noop"`

アップストリームをまったく呼ばずに応答します。呼び出し元と同じモードで、空の終端
アシスタントメッセージを合成します。`stream: true` には妥当な SSE シーケンス
（`message_start`、`stop_reason: "end_turn"` を載せた `message_delta`、`message_stop`）を、
そうでなければ Message の JSON オブジェクト 1 つを返します。`count_tokens` は
`input_tokens: 0` と答えます。このルートも他と同じく認証を通るので、認証の穴ではありません
— トークンを 1 つも使わずにインバウンド経路全体を確かめる、クライアント配線のスモーク
テストです。

```toml
[[models]]
id = "claude-noop"

[models.router]
type = "noop"
```

受け付けるキーは `type` だけです。

#### `type = "prefill_router"`

学習済みルーターです。上流の分類器が直近のテキストユーザーターンを採点してエントリの
ターゲットのひとつを選びます。判定のためにアップストリームを呼ぶのではなく、モデルを
このプロセス内で動かします。

**これだけはビルドを選びます。** `prefill_router` は `prefill-router` カーゴフィーチャーを
有効にしたときにのみコンパイルされます。このフィーチャーは**既定で無効**で、リリース
ワークフローが有効にすることもありません。したがってリリースバイナリにも Homebrew の
インストールにも入っていません。ソースからビルドしてください。

```sh
cargo build --release --features prefill-router          # ダッシュボードが必要なら ,ui を足します
```

以下の設定はどのビルドでもパースされます。違うのはロードです。
フィーチャーのないバイナリではロードが失敗するので、設定したアルゴリズムを持たないまま
ゲートウェイが起動してしまう代わりに `shunt check` がそれを報告します。
このフィーチャーのエラーはテーブルに対する他のどの指摘よりも先に報告されるため、
キー単位のルール（空のターゲット、空の `checkpoint`、0 以下の `max_length` や
`batch_size`）はフィーチャーを有効にしたビルドが報告するものです。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | `prefill_router` |
| `targets` | ✅ 必須 | 選択肢となるモデル id。チェックポイントのヘッド順に並べます |
| `checkpoint` | ✅ 必須 | テンソルのみのルーターチェックポイントへのパス。相対パスはプロセスの作業ディレクトリ基準で解決されます |
| `device` | 自動検出 | ルーターを動かす torch デバイス — `cpu`、`cuda`、`cuda:0` |
| `cache_dir` | — | エンコーダーとそのトークナイザー用の Hugging Face キャッシュディレクトリ |
| `max_length` | `2048` | エンコーダー入力の最大トークン長。これを超える入力は切り詰められます。`0` より大きい必要があり、未設定なら上流の既定値がそのまま使われます |
| `batch_size` | `32` | エンコーダーの 1 回の forward に渡すプロンプトの最大数。`0` より大きい必要があり、未設定なら上流の既定値がそのまま使われます |

**運用者が用意するもの。** このフィーチャーは PyO3 で Python を埋め込むため、ビルドは
libpython をリンクし、稼働中のゲートウェイは埋め込んだインタープリターで `torch`、
`transformers`、`numpy`、`accelerate` を import できる必要があります。ビルド時に
`PYO3_PYTHON` をそのインタープリター（3.10 以上、共有 libpython つき）に設定してください。
設定しないと PyO3 は `PATH` で最初に見つけた `python3` を使います。さらにルーター
チェックポイントも必要です。Switchyard v0.5.0 はチェックポイントもエクスポーターも
エンコーダーのアセットも同梱していないので、互換のあるものを入手するか学習させるのは
運用者の仕事です。どちらかが欠けていればゲートウェイは起動を拒否し、ホットリロードで同じ
問題に当たればリロードを拒否して稼働中の設定をそのまま残します。

```text
models entry <id> router type = "prefill_router" failed to load: <upstream error>
```

リロードはルーターを作り直し、セッションごとのアフィニティはその中にあるので、リロードは
どのセッションがどのターゲットにいたかを忘れます。

**アドミッションが先です。** ルーターが駆動されるのは、`[server.auth]` と gateway policy の
`availableModels` がリクエストを通した後だけです。インバウンド認証は、ルーターが選ぶ一つの
ターゲットではなくエントリが名指しするすべてのターゲットを対象とするため、いずれかのターゲットが
クレデンシャルを注入するなら呼び出し元は認証しなければなりません。一方 managed-model ポリシーが
見るのは要求された id だけなので、`availableModels` にはこの id を書き、内部のターゲットは
書きません。したがって、どちらかのゲートが拒否した呼び出し元は推論を走らせられず、送られてきた
セッション id にアフィニティが記録されることもありません。

前半は条件として読んでください。ターゲットが*すべて*パススルーのエントリは、envelope のどこでも
クレデンシャルを注入しないため、インバウンド認証は要求するものがなく、匿名の呼び出し元まで
通してしまい、その呼び出し元がルーターを駆動します。駆動そのものを守りたいなら、クレデンシャルを
注入するターゲットを用意してください。すべてパススルーのエントリは `[server.auth]` でも
gateway ログインでも守られません。

**ターンの決め方。** アルゴリズムに渡されるのは `user` と `assistant` のロール、そして
`text` と `tool_result` のブロックだけです。アルゴリズムは直近のテキストユーザーターンを
採点し、ブロックがすべて `tool_result` のメッセージは新しい人間のターンではなくツールの
継続として扱います。セッションの識別は `x-claude-code-session-id` から、委譲された子で
あれば `x-claude-code-agent-id` も併せて読みます。そのため継続のリクエストは推論を
やり直さずそのターンの判断を再利用します。どちらも送らない呼び出し元は、上流の規則どおり
最初のユーザーメッセージのハッシュにフォールバックします。推論はブロッキングワーカー上で、
エントリごとに 1 件ずつ実行されます。`count_tokens` のプローブも同じ方法で決まり、継続の
場合は推論ではなくアフィニティのヒットになります。

`x-gateway-route-source` と `shunt.router.decisions{algorithm="prefill_router"}` の
`source` ラベルは、3 つのどれが起きたかを示します。

| ソース | 意味 |
| :-- | :-- |
| `prefill` | ルーターがターンを決めた — 推論、またはセッションアフィニティのヒット |
| `prefill_fail_open` | ルーティング呼び出しが失敗し、既定のターゲットへ回しました。上流の規則どおり `targets` の先頭です |
| `prefill_default` | リクエストボディのない面 — `/v1/models` ディスカバリ、`GET /routes`、モデル解決 — は採点するターンがないので先頭のターゲットを報告します |

`GET /routes` はそのエントリを `algorithm: "prefill_router"` とターゲット一覧で示します。
`shunt.stage_router.*` のメトリクスはシグナルのみのルーターのもののままで、prefill の行が
増えることはありません。

#### 検証

ターゲット自身がルーターである場合、空のターゲット、`(0.0, 1.0]` を外れたしきい値、
`recent_turn_window` が `0`、ルーターの **id** が `[1m]` または `[1M]` で終わる場合、いずれか一方が
ルーターテーブルを持つ重複 `[[models]]` id、このビルドが実装していない `type`、同じ
エントリが `[models.upstream_model]` も宣言している場合は起動エラーです。`prefill_router` の
エントリでは、空の `targets`、同じターゲットの重複、空の `checkpoint`、`0` の
`max_length` や `batch_size` も起動エラーです。これらはフィーチャーを**オンにした**
ビルドが報告するものです。フィーチャーのないビルドは、これらのいずれにも達する前に
足りない cargo フィーチャーを挙げてそのエントリを拒否するからです。重複ターゲットは
他のターゲット比較と同じく末尾の `[1m]`/`[1M]`
ヒントを除去してから比較されます。マップなしの
エントリ同士は本来同じ id を共有できますが、ルーターはディスカバリのメタデータではなく
ルーティングポリシーを指定するため、重複すると 1 つの id に 2 つのポリシーが残ります。
ターゲット id はルーティングが照合するのと同じく、末尾の `[1m]` または `[1M]` ヒントを除去
してから比較されます。そのため自前のルーターを持つエントリに解決されるターゲットは、
2 つの `type` が何であっても拒否され、これが解決を 1 ホップに留めています。
[`[models.router.classifier]`](#modelsrouterclassifierオプション) のターゲットも同じ
1 ホップ規則に従い、さらに 2 つの検査が加わります。`classifier.base_threshold` は
`confidence_threshold` とまったく同じく範囲を検査され、ジャッジのターゲットは passthrough
ルートに解決されてはいけません — 実効チェーンに passthrough のアップストリームを含む
ターゲットは、ジャッジ呼び出しで呼び出し元の資格情報が取り除かれたあとに実行するものが
残らないため起動エラーです。`auth = "none"` は受け付けられます。資格情報を必要としない
エンドポイントと、資格情報が失われたエンドポイントは別物です。
[呼び出しごとの上限](#呼び出しごとの上限)の 6 つのうちどれかが `0` であれば、そのキーを
示す起動エラーです。
次の 4 つはロードを失敗させず警告のみです。いずれも運用者が意図しうる設定だからです —
明示的なルートに一致しないターゲット(一致しない他の id と同様に
`server.default_provider` で解決され、この警告はすべてのルーター `type` を対象にします)、
同じ id に解決される `capable_target` と
`efficient_target`(2 つのティアを意図的に 1 つのモデルにまとめた場合)、
`confidence_threshold` より低い `deescalate_threshold`(コストを優先する構成が望みうる、
下げる方向をより簡単にした設定)、そしてルーター自身の id を指定した `[[routes]]`
エントリ(その id の宛先はルーターが決めるため参照されません)。id が単にその接頭辞で
始まるだけの `[[route_prefixes]]` エントリは報告され**ません** — その接頭辞に一致する
他の id は引き続き処理されるからです。
各警告はロードごとに一度出力されます。ホットリロードもロードなので、設定を直さない限り
リロードのたびに再び出力されます。

### `[models.subagents]`（オプション）

任意の `[[models]]` エントリに載せられる、**委譲された作業のためのオーバーレイです。**
`[models.upstream_model]` マップを持つエントリ、`[models.router]` テーブルを持つエントリ、
マップを持たず `[[routes]]` 経由で解決される id のいずれでも構いません。その id を要求した
`Task` サブエージェント、フックエージェント、ワークフローサブエージェントは、オーバー
レイのターゲットへ振り分けられます。親セッション自身のターンはこのテーブルを一切見ません。
[サブエージェントルーティングガイド](/ja/guides/subagents/)を参照してください。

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

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `type` | ✅ 必須 | 上記の固定形式である `passthrough`、またはジャッジが子のターゲットを選ぶ [`llm_classifier`](#subagents-type--llm_classifier) |
| `target` | ✅ 必須（`passthrough`） | 委譲されたターンのエージェントタイプについて `by_type` が何も指定していないときの宛先モデル id — エージェントタイプのヘッダーが送られてこない場合は、委譲されたすべてのターンがここへ行きます |
| `by_type` | `{}` | エージェントタイプ → モデル id。`x-claude-code-agent-type` のリテラル値をキーにします |

**委譲された作業とみなされるもの。** `x-claude-code-request-class` が `subagent` または
`workflow` のリクエストです。そのヘッダーがない場合は、空でない
`x-claude-code-agent-id` を持つリクエストが該当します。`main`、`compaction`、`auxiliary`
がオーバーレイを使うことはなく、`by_type` を使うにはクライアント側で
`CLAUDE_CODE_GATEWAY_HINT_HEADERS=1` を設定する必要があります —
[委譲された作業とみなされるもの](/ja/guides/subagents/#委譲された作業とみなされるもの)を
参照してください。

**`by_type` のキーは厳密に照合され、大文字小文字も区別します。** 照合の相手は
[サブエージェントルーティングガイド](/ja/guides/subagents/#passthrough-形式)に挙げた
`x-claude-code-agent-type` のリテラル値です。空のキーや空白文字を含むキーは、どうやっても
一致しないため起動エラーです。

**ターゲット。** ルーターのターゲットと同じワンホップ規則に従う、通常の公開モデル id です。
`target` と `by_type` のすべての値は、末尾の `[1m]`／`[1M]` ヒントを除去したあとで、自前の
`[models.router]` テーブルや `[models.subagents]` テーブルを持つエントリに解決されては
なりません — そしてルーターのターゲットが、このオーバーレイを持つエントリに解決されるこ
とも許されません。空のターゲット、`[1m]` または `[1M]` で終わるオーバーレイ付きの id、
いずれか一方がこのテーブルを持つ重複 `[[models]]` id は起動エラーです。明示的なルートに
一致しないターゲットは、ルーターのターゲットと同様にロード時に警告を出し、その場合も
`server.default_provider` で解決されます。

**状態を持ちません。** ターゲットは設定とリクエストのヘッダーだけで決まります。セッション
ピンもストアもジャッジ呼び出しもありません。振り分けられたターンは
`x-gateway-route-source` に、`by_type` に一致したときは `subagent_type` を、`target` への
フォールバックなら `subagent` を報告し、`algorithm = "subagents"` として計上されます。
リクエストを伴わないサーフェスが振り分け先のターゲットを解決することはなく、この
オーバーレイが `GET /routes` の `routers` 配列に載ることもありません。

#### subagents `type = "llm_classifier"`

オーバーレイのもうひとつの形式です。固定のターゲットの代わりに、ジャッジが委譲された
タスクを読み、それを処理するグループの名前を挙げます。ここにあるのは `mode = "custom"`
だけで — `mode = "capability"` は起動エラーです — キーは[上](#type--llm_classifier)で
説明した `custom` モードのものです。
[サブエージェントルーティングガイド](/ja/guides/subagents/#llm_classifier-形式)を参照して
ください。

```toml
[models.subagents]
type = "llm_classifier"
mode = "custom"
models = { judge = ["claude-haiku-4-5"], capable = ["claude-opus-4-8"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6", "claude-opus-4-8"] }
default_target = "efficient"
classify_trigger = "new_session"
max_output_tokens = 64
prompt = """
委譲されたタスクに対するターゲットをちょうど 1 つ選んでください。

- コードレビュー、批評、監査、正しさの分析には "capable" を選んでください。
- 実装、調査、説明、その他の委譲作業には "efficient" を選んでください。

レスポンススキーマに一致する JSON だけを返してください。
"""
response_schema = '''
{"type": "object",
 "properties": {"target": {"type": "string", "enum": ["capable", "efficient"]}},
 "required": ["target"],
 "additionalProperties": false}
'''
policy = { type = "target_selector", selector = "/target" }
```

`[models.router]` の形式と異なる規則が 3 つあります。

- **`classify_trigger` の既定値は `new_session`** で、`user_turn` は拒否されます。
- **`message_hash_fallback` は `false` でなければなりません。** 分類は (セッション,
  エージェント) でキーを取ります。
- **親が分類されることはありません。** 委譲された作業ではないターンは、このテーブルがない
  かのようにエントリを解決し、ジャッジ呼び出しも行いません。

6 つの[呼び出しごとの上限](#呼び出しごとの上限)は、呼び出しを行う当事者であるこの
テーブルに置きます。ジャッジは他と同じ規則に従います — 1 ホップ、passthrough ルート禁止。

## `[decision_models.<name>]`（オプション）

**決定モデル**は、固定された選択肢ごとの確率でルーターの質問に答えます。判定するだけで、ターンに
応答することはなく、`/v1/models` にも現れません。この名前を指定できるのは、
[`composite`](#type--composite) ルーターのジャッジと、
[`mode = "capability"` の `llm_classifier`](#type--llm_classifier) のジャッジだけです。ほかで
使うと設定の読み込みに失敗します。どうルーティングし、何を受け取るかは
[LLM 分類器ガイド](/ja/guides/llm-classifier/#決定モデルをジャッジにする)で説明しています。

```toml
[decision_models.decide]
endpoint = "https://openrouter.ai/api/v1/decisions"
api_key_env = "DECISION_API_KEY"
model = "inception/mercury-decide:free"
```

| キー | 必須 | 意味 |
| :-- | :-- | :-- |
| `endpoint` | ✅ | サービスの決定ルートの完全な URL。`https`、またはループバックホストの `http` で、userinfo は不可 |
| `api_key_env` | ✅ | サービスのキーを保持する環境変数。呼び出しごとに読み、`Authorization: Bearer` として送ります。名前に `=` を含めることはできません |
| `model` | ✅ | サービスに送るモデル名 |

ジャッジのキーには `<name>` を書きます。`[1m]` ヒントは付けても付けなくても構いません。名前自体は
空にできず、`[1m]` で終わってはならず、provider 名、`[[models]]` の id、`[[routes]]` の model と
同じにできません。サービスは System One 形式に対応している必要があります。ループバックの `http`
エンドポイントへの呼び出しはホストのプロキシを経由せず、どの呼び出しもリダイレクトに従いません。

[アドミッション](/ja/guides/routing/#ジャッジ呼び出し)では、決定モデルはゲートウェイの資格情報を
使うジャッジとして扱われます。

### `decision` テーブル

`capability` 分類器では `[models.router.decision]`、コンポジットルーターでは
`[models.router.classifier.decision]` です。省略できます。チャットモデルのジャッジと併用すると、
空でも設定の読み込みに失敗します。

| キー | 既定値 | 意味 |
| :-- | :-- | :-- |
| `cutoff` | `capability` は `0.6`、`composite` は `0.92` | `0` から `1`。比較対象の確率がこの値を上回ると、ターンは capable になります |
| `instructions` | パッケージの指示 | 既定の指示を置き換えます |
| `choices` | `capable` と `efficient` | `{ id, description }` の配列。空にできず、id は重複できません |
| `apply_cutoff_to` | `capable` | 確率を `cutoff` と比較する選択肢。選択肢のいずれかを指定します |

既定の質問は、タスクを強力なモデルと効率的なモデルのどちらで始めるべきかを尋ねます。タスク全体の
成功率を第一に、総コストの低さを第二に重視します。`capable` の id を含まない独自の `choices` を
使う場合は `apply_cutoff_to` が必要です。

```toml
# コンポジットルーターでは [models.router.classifier.decision] と書きます。
[models.router.decision]
cutoff = 0.7
instructions = "Pick the kind of model this task needs."
apply_cutoff_to = "hard"
choices = [
  { id = "hard", description = "The task needs the more capable model." },
  { id = "routine", description = "The efficient model can complete the task." },
]
```

[呼び出しごとの上限](#呼び出しごとの上限)のうち `judge_timeout_ms`、`judge_max_response_bytes`、
`max_judge_calls` が決定呼び出しに適用されます。

## `[store]`（オプション）

プールのクォータ、ゲートウェイの refresh token、支出上限とその監査記録を保存する、オプションのトランザクション対応ストアです。SQLite または PostgreSQL を使えます。このテーブルがなければ何も変わらず、3 つのサブシステムはこれまでどおり JSON の `state_path` スナップショットと復元経路を使います。設定すると、ストアがスナップショットを置き換え、既存のスナップショットは一度だけインポートされます。詳しい動作は [`docs/store.md`](https://github.com/pleaseai/shunt/blob/main/docs/store.md)（英語）を参照してください。既存のスナップショットをストアへ移す手順は [ストアへの移行](/ja/guides/store-migration/) を参照してください。`[store]` は再起動が必要な設定です。設定のリロードで変更すると警告をログに出し、再起動後に反映されます。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `backend` | —（必須） | `"sqlite"` または `"postgres"`。`"postgres"` には `store-postgres` Cargo feature 付きのビルドが必要です。ビルド済みのリリースバイナリには含まれ、`cargo build` と `cargo install` には含まれません（`--features store-postgres` でビルドします）。feature がないと設定の読み込みが失敗し、エラーに feature 名が表示されます |
| `url` | —（必須） | SQLite: ファイルパス（記述どおりに使用）、または `sqlite:` / `sqlite://` URL（パスはパーセントデコードされるため、`sqlite:///data/my%20store.db` は `/data/my store.db` を開きます）。SQLite の `file:` URI、URL クエリオプション（`?...`）、インメモリデータベースは設定の読み込み時に拒否されます。PostgreSQL: `postgres://` URL。Redacting secret — 診断出力では `[redacted]` と表示されます（[Secret 参照](#secret-参照)を参照） |
| `max_connections` | `4` | PostgreSQL のプールサイズで、`1` 以上。常に 1 接続を使う SQLite では拒否されます |
| `password_env` | 未設定 | PostgreSQL のみ: パスワードを保持する環境変数の名前。URL にパスワードがない場合（userinfo にも `?password=` にもない場合）だけ使います。必要なのに変数が未設定または空なら起動に失敗します |
| `allow_insecure_remote_tls` | `false` | `localhost`、ループバック IP、unix ソケット以外の PostgreSQL ホストを `sslmode=verify-full` なしで許可します。警告をログに出します |
| `hold_stale_seconds` | `30` | ハートビートのないままこの秒数が過ぎると、インスタンスホールドは stale になり、次のプロセスが引き継げます。`3` 以上。保持しているプロセスは `hold_stale_seconds / 3` 秒ごとにホールドを更新します |

**TLS ルール。** ループバック以外の PostgreSQL ホストでは、`allow_insecure_remote_tls = true` でない限り URL に `sslmode=verify-full` が必要で、ないと設定の読み込み（と `shunt check`）が失敗します。このルールは sqlx が URL から解析したホストと `sslmode` で判定するため、`?host=` や `?hostaddr=` では回避できません。TLS クライアントは OS の証明書ストアではなく、同梱の Mozilla ルート証明書で検証します。プライベート CA を使う場合は URL に `sslrootcert=/path/ca.pem` を追加してください。

**SQLite ファイル。** ファイルがなければ起動時にモード `0600` で作成し（`-wal` と `-shm` の補助ファイルも同じモードを引き継ぎます）、既存ファイルのモードは変更しません。shunt は WAL モードで 1 接続を開きます。

**永続性。** 支出上限とゲートウェイの refresh token は、admin API 呼び出しやトークンレスポンスが返る前に同期的に書き込みます。プールのクォータは write-behind で 15 秒ごとと正常終了時に一度書き込むため、クラッシュすると最大で直近 15 秒分のクォータが失われることがあります。クォータはアップストリームのレスポンスから再取得されます。

**一度だけのインポート。** 初回起動時に、プール、ゲートウェイ（`[server.gateway]` 設定時）、支出（`[server.spend]` 設定時）のスナップショットを各 `state_path`（ゲートウェイと支出はデフォルトパスも対象）から、サブシステムごとに 1 つのトランザクションでストアへコピーし、その記録も残します。記録のあるサブシステムは、その後データを削除しても再インポートせず、後から現れたスナップショットも無視します。shunt はスナップショットを変更せず、インポートしたスナップショットの隣に `<state_path>.imported` サイドカーを書きます。不正な形式やバージョン不一致のスナップショットは起動を失敗させ、エラーにサブシステムとファイルを示し、そのサブシステムには何もインポートしません。ストアを使っている間、`state_path` はインポート元としてだけ使われます。

**ロールバック。** インポートは同期ではなくコピーです。後で `[store]` を外すと、インポート時点のスナップショットから起動するため、その後ストアで失効させたセッションが戻ったり、変更した支出上限が元に戻ったりすることがあります。インポートしたものと同一のスナップショットを読むストアなしの起動は、その旨の警告をログに出します。その起動がファイルを書き直すと警告は止まります。

**ストアごとに 1 プロセス。** ストアにはインスタンスホールドがあります。生きているホールドのあるストアに対して 2 つ目の `shunt run` を起動すると、保持しているプロセス（`{HOSTNAME}:{pid}`）と最後の更新からの経過時間を示して異常終了します。PostgreSQL では、開いたまま残ったトランザクション（多くはクライアントが消えたバックエンド）がホールド行を保持していて 5 秒以内にその行のロックを取得できなかった 2 つ目のプロセスは、代わりに lock timeout エラーで終了します。`hold_stale_seconds` のあいだ更新されなかったホールドは引き継がれ、そのことがログに出ます。そのため、クラッシュ後の再起動は最大でその時間拒否されることがあります。実行中のプロセスがホールドを奪われたことを検出すると、以後のストアへの書き込みを拒否しますが、プロキシリクエストは処理し続けます。正常終了時にホールドを解放します。

**ストアへの書き込みが失敗したとき。** プロキシ経路はストアを待ちません。書き込めなかった admin の支出上限変更は従来どおり Anthropic 形式の `500` を返し、何も変わりません。ゲートウェイの `/oauth/token` エンドポイントでは、トークンの発行（device grant）や refresh token のローテーションを書き込めないと `Cache-Control: no-store` 付きで `503` `{"error":"temporarily_unavailable"}` を返し、ローテーションはロールバックされるので、クライアントの再試行は成功します。grant を消費した後に device grant の発行が失敗した場合、そのユーザーはログインをやり直す必要があります。ローテーション済みトークンの再利用（replay）は従来どおり `401` `invalid_grant` を返し、そのファミリーは失効したままです。ストアがこの失効を書き込めない場合は、次に成功したストア書き込みか次の 15 秒ごとのフラッシュで書き込まれ、それより前にプロセスがクラッシュすると失われます。失敗した書き込みごとに `shunt.store.write_failures` カウンター（`subsystem` = `pool`、`spend`、`gateway`）が増えます。

**`shunt check`。** `[store]` があると、[`shunt check`](/ja/reference/cli/#shunt-check) はストアを読み取り専用で開き、スキーマバージョンを報告します。マイグレーションの実行、データベースの変更、存在しない SQLite ファイルの作成は行いません（WAL モードのデータベースを検査する間、SQLite が `-wal` / `-shm` の補助ファイルを作成または削除することがあります）。

**セキュリティ。** ストアには refresh token のハッシュ（SHA-256。生のトークンは保存しません）と、各トークンの発行先のアイデンティティ、支出の監査記録が入っています。データベースへのアクセスとバックアップを制限してください。

```toml
# SQLite（常に利用可能）
[store]
backend = "sqlite"
url = "/var/lib/shunt/shunt.db"

# PostgreSQL（store-postgres feature が必要）
# [store]
# backend = "postgres"
# url = "postgres://shunt@db.example.com:5432/shunt?sslmode=verify-full"
# password_env = "SHUNT_STORE_PASSWORD"
# max_connections = 4
```

## `[sentry]`(任意)

自分の Sentry プロジェクトへのオプトインのエラーレポーティング。`dsn` を設定しない限りオフで、`[otel]` とは独立しています。ゲートウェイ自身の診断情報を報告します — 致命的なゲートウェイの起動/サーブエラー、パニック、`error` レベルのログイベント(`warn`/`info` はブレッドクラムとして、メッセージのみ)— さらに `dsn` が設定されていれば、アップストリームのプロバイダーが失敗レスポンスを返すたびに無条件でエラー/警告イベントを送信します: 5xx レスポンスは `error`、429/529(レート制限/過負荷)は `warning` で、それぞれ `model`、`provider`、`upstream_status` のみをタグ付けします。リクエスト/レスポンスの本文、ヘッダー、認証情報は決して送信されません。メトリクスとトレーシングはそれぞれ別個の追加オプトインです。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `dsn` | — | Sentry プロジェクトの DSN。空で無効化、不正な DSN は起動エラー。Redacting secret — 診断出力では `[redacted]` と表示される([Secret 参照](#secret-参照)を参照)。 |
| `environment` | — | 報告イベントに付く任意の environment タグ |
| `metrics` | `false` | 使用量メトリクスも送信 — OpenTelemetry ガイドに記載された gateway メトリクス系列(集計値のみ) |
| `traces_sample_rate` | `0.0` | パフォーマンストレースも送信: リクエストごとのスパンが Sentry トランザクションになり、`[0.0, 1.0]` のこのレートでヘッドサンプリング。`0.0` はスパンを一切送らず、範囲外は起動エラー。 |
| `include_session_id` | `false` | Sentry へ送るリクエストスパンにクライアントのセッション id を付与 |

## `[otel]`(任意)

トレース・メトリクス・ログを自分のコレクターへ送るオプトインの OpenTelemetry(OTLP/HTTP)エクスポート([詳細](/ja/guides/opentelemetry/))。`endpoint` を設定しない限りオフで、Sentry とは独立しています。

| キー | デフォルト | 意味 |
| :-- | :-- | :-- |
| `endpoint` | — | OTLP/HTTP のベース URL(例: `http://localhost:4318`)。shunt が `/v1/{traces,metrics,logs}` を付加。空で無効化、`http(s)` 以外の URL は起動エラー。 |
| `service_name` | `shunt` | `service.name` リソース属性(`OTEL_SERVICE_NAME` より優先) |
| `environment` | — | 任意: `deployment.environment.name` |
| `sample_ratio` | `1.0` | `[0.0, 1.0]` のヘッドベースのトレースサンプリング。範囲外は起動エラー |
| `traces` | `true` | リクエストごとの `proxy_request` スパンをエクスポート |
| `metrics` | `true` | OpenTelemetry ガイドに記載された gateway メトリクス系列をエクスポート |
| `logs` | `true` | `tracing` ログイベントをエクスポート(stderr ログには影響なし) |
| `include_session_id` | `false` | リクエストスパンにクライアントのセッション id を付与 |

## `[otel.headers]`(任意)

すべての OTLP リクエストに付くヘッダー(例: ホスト型コレクターのトークン)。標準の `OTEL_EXPORTER_OTLP_HEADERS` の下にマージされます。各ヘッダー値は redacting secret 型として扱われ、診断出力では `[redacted]` と表示されます([Secret 参照](#secret-参照)を参照)。

| キー | 意味 |
| :-- | :-- |
| 任意 | ヘッダー名 → 値、例: `authorization = "Bearer <token>"` |

## ルーティング優先順位

委譲されたターンでは、一致する `[models.subagents]` オーバーレイ → 一致する `[models.router]` エントリ → 一致する `[models.upstream_model]` エントリ → 厳密な `[[routes]]` マッチ → `[[route_prefixes]]` プレフィックスマッチ → `server.default_provider`。

オーバーレイが先頭に来るのは委譲された作業に限られます。オーバーレイを持つ id への `Task` の
子要求は、そのエントリ自身のルーターやマップが参照される前にオーバーレイのターゲットへ
振り向けられ、親自身のターンと `compaction`・`auxiliary` のターンは、そのテーブルが無いものと
してエントリを解決します。以下のラダーは、そうしたターンとオーバーレイを持たないすべての id
が解決していく経路です。

ルーターが次に来るのは、`[[models]]` エントリ自体で一致するからです。ルーターを持つ id
への要求はルーターが応答し、ルーターはティアを選んだうえで**そのターゲット**を残りのラダーで
解決します。したがって `[[routes]]` のエントリが指定すべきなのはルーター id ではなく
ターゲットです。ルーター id を指定した厳密一致のエントリは参照されず、ロード時に警告が
出ます。`[[route_prefixes]]` のエントリは影響を受けません。ルーターがその接頭辞から
取り去るのは自身の id だけです。
