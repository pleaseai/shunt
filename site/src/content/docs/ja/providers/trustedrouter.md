---
title: TrustedRouter
description: TRUSTEDROUTER_API_KEY でマッピングしたモデルを TrustedRouter の Responses エンドポイントへルーティングする。
---

**TrustedRouter** は OpenAI 互換の LLM ゲートウェイです。1 つの API キーで多数のベンダーのモデルを
利用できます。組み込みの `trustedrouter` preset は `kind = "responses"`、
`base_url = "https://api.trustedrouter.com/v1"`（shunt が `/responses` を付加）、および
`TRUSTEDROUTER_API_KEY` からの API キー認証を提供します。shunt は Claude Code の Messages
リクエストを Responses API に変換し、応答を元の形式に変換して返します。Claude モデルでは、変換なしで
TrustedRouter の **Anthropic Messages** エンドポイントも使えます — [Claude モデル](#claude-モデル) を参照。

## クイックスタート

コーディングエージェントに任せる —— `shunt add` は組み込みのセットアップブループリントを表示します(オフライン・読み取り専用。設定を編集するのはエージェントで、コマンドは何も変更しません):

```bash
shunt add upstream trustedrouter --print | claude
```

または以下の手動手順に従ってください。

## アップストリームの設定

```toml
[[upstreams]]
name = "anthropic"
provider = "anthropic"   # ルート未指定のモデル（例: claude-*）の既定として Anthropic を維持

[[upstreams]]
name = "trustedrouter"
provider = "trustedrouter"

[[routes]]
model = "openai/gpt-5.4"
provider = "trustedrouter"
```

順序付き `[[upstreams]]` は shunt の組み込み provider を置き換えるため、設定はフォールバック先の
`anthropic` 既定も宣言する必要があります（`server.default_provider` の既定は `anthropic`）。

## 認証情報

```bash
export TRUSTEDROUTER_API_KEY='...'
```

[trustedrouter.com](https://trustedrouter.com/console/api-keys?utm_source=shunt) でキーを作成してください。キーを設定ファイルに
書き込まないでください。`shunt check` は設定構造のみを検証し、キーの値は読み取りません。
`TRUSTEDROUTER_API_KEY` が未設定の場合、`trustedrouter` へルーティングされた最初の
リクエストは認証エラーを返します。

## モデル

モデル ID は `vendor/model` 形式です。[モデル一覧](https://api.trustedrouter.com/v1/models) は公開されており
キーは不要で、一覧にあるチャットモデルはすべて利用できます。ID の例:

| モデル ID | 備考 |
| :-- | :-- |
| `openai/gpt-5.4` | OpenAI のモデル |
| `deepseek/deepseek-v4-flash` | DeepSeek のモデル |
| `z-ai/glm-5.3` | Z.ai のモデル |
| `moonshotai/kimi-k3` | Moonshot AI のモデル |

新しい ID をルーティングする前に最新のリストを確認してください。Claude Code では
`ANTHROPIC_MODEL`、`ANTHROPIC_CUSTOM_MODEL_OPTION`、またはサブエージェントの `model:`
frontmatter でルーティングされた ID を選択します。代わりに `/model` ピッカーへ表示するには、
`[models.upstream_model]` マップとともに `claude` プレフィックス付きのエイリアスを広告してください —
[Model Discovery](/ja/guides/model-discovery/) を参照。

## Claude モデル

TrustedRouter の Messages エンドポイント（`/v1/messages`）は Claude モデルのみに対応します。shunt は
このリクエストをそのまま転送します。Claude モデルをこちらへルーティングするには、同じキーで 2 つ目の
アップストリームを追加してください:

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

## 検証

```bash
shunt check    # -> config ok
shunt run
curl -sSi http://127.0.0.1:3001/v1/messages \
  -H 'anthropic-version: 2023-06-01' \
  -H 'content-type: application/json' \
  -d '{"model":"openai/gpt-5.4","max_tokens":16,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

レスポンスの `x-gateway-upstream` ヘッダーが `trustedrouter` であることを確認し、
[Claude Code を shunt へ向けてください](/ja/guides/connect-claude-code/)。
