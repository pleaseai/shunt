use super::{AuthMode, ProviderKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderPresetView {
    pub name: &'static str,
    pub auth: AuthMode,
    pub api_key_env: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ProviderPreset {
    pub name: &'static str,
    pub kind: ProviderKind,
    pub base_url: &'static str,
    pub auth: AuthMode,
    pub api_key_env: Option<&'static str>,
    /// Header the injected API key is sent in. `None` keeps the
    /// [`ApiKeyHeader`](super::ApiKeyHeader) default (bearer), which is what
    /// every existing preset uses; an `api_key` preset whose upstream reads
    /// Anthropic's `x-api-key` instead sets it here so a preset reference
    /// alone yields a working credential.
    pub api_key_header: Option<super::ApiKeyHeader>,
}

pub(super) const PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        name: "anthropic",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        auth: AuthMode::Passthrough,
        api_key_env: None,
        api_key_header: None,
    },
    ProviderPreset {
        name: "codex",
        kind: ProviderKind::Responses,
        base_url: "https://chatgpt.com/backend-api",
        auth: AuthMode::ChatgptOauth,
        api_key_env: None,
        api_key_header: None,
    },
    ProviderPreset {
        name: "openai",
        kind: ProviderKind::Responses,
        base_url: "https://api.openai.com/v1",
        auth: AuthMode::ApiKey,
        api_key_env: Some("OPENAI_API_KEY"),
        api_key_header: None,
    },
    ProviderPreset {
        name: "xai",
        kind: ProviderKind::Responses,
        base_url: "https://api.x.ai/v1",
        auth: AuthMode::ApiKey,
        api_key_env: Some("XAI_API_KEY"),
        api_key_header: None,
    },
    ProviderPreset {
        name: "grok",
        kind: ProviderKind::Responses,
        base_url: "https://cli-chat-proxy.grok.com/v1",
        auth: AuthMode::XaiOauth,
        api_key_env: None,
        api_key_header: None,
    },
    ProviderPreset {
        name: "kimi",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.moonshot.ai/anthropic",
        auth: AuthMode::ApiKey,
        api_key_env: Some("MOONSHOT_API_KEY"),
        api_key_header: None,
    },
    ProviderPreset {
        name: "cursor",
        kind: ProviderKind::Cursor,
        base_url: "https://api2.cursor.sh",
        auth: AuthMode::CursorOauth,
        api_key_env: None,
        api_key_header: None,
    },
    ProviderPreset {
        name: "kimi-code",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.kimi.com/coding",
        auth: AuthMode::KimiOauth,
        api_key_env: None,
        api_key_header: None,
    },
    ProviderPreset {
        name: "zhipu",
        kind: ProviderKind::Anthropic,
        base_url: "https://open.bigmodel.cn/api/anthropic",
        auth: AuthMode::ApiKey,
        api_key_env: Some("ZHIPUAI_API_KEY"),
        api_key_header: None,
    },
    ProviderPreset {
        name: "minimax-cn",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.minimax.cn/anthropic",
        auth: AuthMode::ApiKey,
        api_key_env: Some("MINIMAX_API_KEY"),
        api_key_header: None,
    },
    ProviderPreset {
        name: "opencode",
        kind: ProviderKind::Anthropic,
        base_url: "https://opencode.ai/zen",
        auth: AuthMode::ApiKey,
        api_key_env: Some("OPENCODE_API_KEY"),
        // Zen reads Anthropic-style `x-api-key` only; a bearer token is
        // rejected as a missing key (measured against the live endpoint).
        api_key_header: Some(super::ApiKeyHeader::XApiKey),
    },
    ProviderPreset {
        name: "cheaperinference",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.cheaperinference.com",
        auth: AuthMode::ApiKey,
        api_key_env: Some("CHEAPER_INFERENCE_API_KEY"),
        api_key_header: None,
    },
    ProviderPreset {
        name: "chatgpt-plan",
        kind: ProviderKind::Responses,
        base_url: "https://api.openai.com/v1",
        auth: AuthMode::ChatgptPlanOauth,
        api_key_env: None,
        api_key_header: None,
    },
    ProviderPreset {
        name: "trustedrouter",
        // TrustedRouter's Messages endpoint takes only Claude models; its
        // Responses endpoint takes every chat model in the catalog.
        kind: ProviderKind::Responses,
        base_url: "https://api.trustedrouter.com/v1",
        auth: AuthMode::ApiKey,
        api_key_env: Some("TRUSTEDROUTER_API_KEY"),
        api_key_header: None,
    },
];

pub(super) fn find(name: &str) -> Option<&'static ProviderPreset> {
    PRESETS.iter().find(|preset| preset.name == name)
}

pub(super) fn available_names() -> String {
    PRESETS
        .iter()
        .map(|preset| preset.name)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn provider_presets() -> impl ExactSizeIterator<Item = ProviderPresetView> {
    PRESETS.iter().map(|preset| ProviderPresetView {
        name: preset.name,
        auth: preset.auth,
        api_key_env: preset.api_key_env,
    })
}

#[cfg(test)]
mod tests {
    use super::{available_names, find, provider_presets, PRESETS};
    use crate::config::{AuthMode, ProviderKind};

    #[test]
    fn preset_table_contains_the_supported_backends_in_documented_order() {
        assert_eq!(
            PRESETS.iter().map(|preset| preset.name).collect::<Vec<_>>(),
            [
                "anthropic",
                "codex",
                "openai",
                "xai",
                "grok",
                "kimi",
                "cursor",
                "kimi-code",
                "zhipu",
                "minimax-cn",
                "opencode",
                "cheaperinference",
                "chatgpt-plan",
                "trustedrouter"
            ]
        );
        assert_eq!(
            available_names(),
            "anthropic, codex, openai, xai, grok, kimi, cursor, kimi-code, zhipu, minimax-cn, opencode, cheaperinference, chatgpt-plan, trustedrouter"
        );
    }

    #[test]
    fn public_view_exposes_only_init_scaffolding_metadata() {
        let views = provider_presets().collect::<Vec<_>>();
        assert_eq!(views.len(), PRESETS.len());
        assert_eq!(views[0].name, "anthropic");
        assert_eq!(views[0].auth, AuthMode::Passthrough);
        assert_eq!(views[0].api_key_env, None);
        assert_eq!(views[2].name, "openai");
        assert_eq!(views[2].auth, AuthMode::ApiKey);
        assert_eq!(views[2].api_key_env, Some("OPENAI_API_KEY"));
    }

    #[test]
    fn kimi_preset_uses_the_moonshot_anthropic_surface() {
        let kimi = find("kimi").unwrap();
        assert_eq!(kimi.kind, ProviderKind::Anthropic);
        assert_eq!(kimi.base_url, "https://api.moonshot.ai/anthropic");
        assert_eq!(kimi.auth, AuthMode::ApiKey);
        assert_eq!(kimi.api_key_env, Some("MOONSHOT_API_KEY"));
    }

    #[test]
    fn kimi_code_preset_uses_the_kimi_oauth_surface_and_leaves_kimi_untouched() {
        let kimi_code = find("kimi-code").unwrap();
        assert_eq!(kimi_code.kind, ProviderKind::Anthropic);
        assert_eq!(kimi_code.base_url, "https://api.kimi.com/coding");
        assert_eq!(kimi_code.auth, AuthMode::KimiOauth);
        assert_eq!(kimi_code.api_key_env, None);

        // The pre-existing Moonshot API-key preset must be unaffected by the
        // new subscription-OAuth preset sharing the "kimi" name prefix.
        let kimi = find("kimi").unwrap();
        assert_eq!(kimi.base_url, "https://api.moonshot.ai/anthropic");
        assert_eq!(kimi.auth, AuthMode::ApiKey);
    }

    #[test]
    fn zhipu_preset_uses_the_bigmodel_anthropic_surface() {
        let zhipu = find("zhipu").unwrap();
        assert_eq!(zhipu.kind, ProviderKind::Anthropic);
        assert_eq!(zhipu.base_url, "https://open.bigmodel.cn/api/anthropic");
        assert_eq!(zhipu.auth, AuthMode::ApiKey);
        assert_eq!(zhipu.api_key_env, Some("ZHIPUAI_API_KEY"));
    }

    #[test]
    fn minimax_cn_preset_uses_the_china_anthropic_surface() {
        let minimax_cn = find("minimax-cn").unwrap();
        assert_eq!(minimax_cn.kind, ProviderKind::Anthropic);
        assert_eq!(minimax_cn.base_url, "https://api.minimax.cn/anthropic");
        assert_eq!(minimax_cn.auth, AuthMode::ApiKey);
        assert_eq!(minimax_cn.api_key_env, Some("MINIMAX_API_KEY"));
    }

    #[test]
    fn opencode_preset_uses_the_zen_anthropic_surface_with_x_api_key() {
        let opencode = find("opencode").unwrap();
        assert_eq!(opencode.kind, ProviderKind::Anthropic);
        assert_eq!(opencode.base_url, "https://opencode.ai/zen");
        assert_eq!(opencode.auth, AuthMode::ApiKey);
        assert_eq!(opencode.api_key_env, Some("OPENCODE_API_KEY"));
        // The only preset carrying an explicit header: every other api_key
        // preset sends a bearer, zen reads `x-api-key` only.
        assert_eq!(
            opencode.api_key_header,
            Some(crate::config::ApiKeyHeader::XApiKey)
        );
        // Every other preset keeps the bearer default.
        for preset in PRESETS.iter().filter(|preset| preset.name != "opencode") {
            assert_eq!(preset.api_key_header, None);
        }
    }

    #[test]
    fn cheaperinference_preset_uses_the_anthropic_surface_with_a_bearer_key() {
        let cheaperinference = find("cheaperinference").unwrap();
        assert_eq!(cheaperinference.kind, ProviderKind::Anthropic);
        assert_eq!(
            cheaperinference.base_url,
            "https://api.cheaperinference.com"
        );
        assert_eq!(cheaperinference.auth, AuthMode::ApiKey);
        assert_eq!(
            cheaperinference.api_key_env,
            Some("CHEAPER_INFERENCE_API_KEY")
        );
        assert_eq!(cheaperinference.api_key_header, None);
    }

    #[test]
    fn trustedrouter_preset_uses_the_responses_surface_with_a_bearer_key() {
        let trustedrouter = find("trustedrouter").unwrap();
        assert_eq!(trustedrouter.kind, ProviderKind::Responses);
        assert_eq!(trustedrouter.base_url, "https://api.trustedrouter.com/v1");
        assert_eq!(trustedrouter.auth, AuthMode::ApiKey);
        assert_eq!(trustedrouter.api_key_env, Some("TRUSTEDROUTER_API_KEY"));
        assert_eq!(trustedrouter.api_key_header, None);
    }
}
