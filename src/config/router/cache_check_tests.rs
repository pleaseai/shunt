//! `cache_aware` and `max_cache_penalty`: where they load and what is refused.

use crate::config::{
    test_env_lock, Config, ConfigError, RouterConfig, StageRouterConfig, DEFAULT_MAX_CACHE_PENALTY,
};

const STAGE: &str = r#"
[models.router]
type = "stage_router"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
"#;

const AUTO: &str = r#"
[models.router]
type = "auto"
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
"#;

const COMPOSITE: &str = r#"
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
"#;

/// `Config::load` of a written file, which is what `shunt check` runs.
fn load(entry: &str) -> Result<Config, ConfigError> {
    static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "shunt-cache-check-{}-{}.toml",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let toml = format!(
        "[server]\ndefault_provider = \"anthropic\"\n\
         [providers.anthropic]\nauth = \"api_key\"\napi_key_env = \"JUDGE_KEY\"\n\
         [[models]]\nid = \"claude-router\"\n{entry}"
    );
    std::fs::write(&path, toml).expect("write config");
    let _env = test_env_lock();
    let loaded = Config::load(Some(&path));
    let _ = std::fs::remove_file(&path);
    loaded
}

fn stage_table(entry: &str) -> StageRouterConfig {
    let config = load(entry).expect("the config must load");
    config.models[0]
        .router
        .as_ref()
        .and_then(RouterConfig::stage)
        .expect("a stage table")
        .clone()
}

/// The message of a refused load, which is all an operator sees.
fn refusal(entry: &str) -> String {
    load(entry)
        .expect_err("the config must be refused")
        .to_string()
}

#[test]
fn both_keys_load_on_a_stage_router() {
    let router = stage_table(&format!(
        "{STAGE}cache_aware = true\nmax_cache_penalty = 4.0\n"
    ));
    assert!(router.cache_aware);
    assert_eq!(router.max_cache_penalty(), 4.0);

    let defaulted = stage_table(&format!("{STAGE}cache_aware = true\n"));
    assert!(defaulted.cache_aware);
    assert_eq!(defaulted.max_cache_penalty, None);
    assert_eq!(defaulted.max_cache_penalty(), DEFAULT_MAX_CACHE_PENALTY);
    assert_eq!(DEFAULT_MAX_CACHE_PENALTY, 2.5);

    // `1.0` is the lowest accepted limit.
    let lowest = stage_table(&format!(
        "{STAGE}cache_aware = true\nmax_cache_penalty = 1.0\n"
    ));
    assert_eq!(lowest.max_cache_penalty(), 1.0);
}

/// AC-014.
#[test]
fn a_limit_below_one_or_not_finite_is_refused_by_name() {
    for value in ["0.999", "0.0", "-3.0", "nan", "inf", "-inf"] {
        let entry = format!("{STAGE}cache_aware = true\nmax_cache_penalty = {value}\n");
        let error = load(&entry).expect_err("an invalid limit must be refused");
        assert!(
            matches!(
                &error,
                ConfigError::InvalidMaxCachePenalty { model, .. } if model == "claude-router"
            ),
            "{value}: {error}"
        );
        assert!(error.to_string().contains("max_cache_penalty"), "{error}");
    }
}

/// AC-016.
#[test]
fn a_limit_without_the_check_is_refused_by_name() {
    for switch in ["", "cache_aware = false\n"] {
        let error = load(&format!("{STAGE}{switch}max_cache_penalty = 2.5\n"))
            .expect_err("a limit that does nothing must be refused");
        assert!(
            matches!(
                &error,
                ConfigError::MaxCachePenaltyWithoutCacheAware { model } if model == "claude-router"
            ),
            "{error}"
        );
        assert!(error.to_string().contains("max_cache_penalty"), "{error}");
    }
}

/// AC-015. Each fixture loads as it stands, so the added key is what is refused.
#[test]
fn either_key_on_an_auto_or_composite_router_is_refused_by_name() {
    load(AUTO).expect("the auto fixture loads");
    load(COMPOSITE).expect("the composite fixture loads");
    let composite_router =
        COMPOSITE.replace("type = \"composite\"\n", "type = \"composite\"\n{line}\n");
    for (key, line) in [
        ("cache_aware", "cache_aware = true"),
        ("max_cache_penalty", "max_cache_penalty = 2.5"),
    ] {
        for (form, entry) in [
            ("auto", format!("{AUTO}{line}\n")),
            // The fixture ends in `[models.router.stage]`.
            ("composite stage", format!("{COMPOSITE}{line}\n")),
            ("composite router", composite_router.replace("{line}", line)),
        ] {
            let message = refusal(&entry);
            assert!(message.contains(key), "{form} {key}: {message}");
        }
    }
}

#[test]
fn a_value_of_the_wrong_type_is_refused_by_name() {
    for (key, lines) in [
        ("cache_aware", "cache_aware = \"yes\""),
        (
            "max_cache_penalty",
            "cache_aware = true\nmax_cache_penalty = \"two\"",
        ),
    ] {
        let message = refusal(&format!("{STAGE}{lines}\n"));
        assert!(
            message.contains(&format!("invalid `{key}`")),
            "{key}: {message}"
        );
    }
}

#[test]
fn absent_keys_are_not_written_back() {
    let plain = toml::to_string(&stage_table(STAGE)).expect("serialize");
    assert!(!plain.contains("cache_aware"), "{plain}");
    assert!(!plain.contains("max_cache_penalty"), "{plain}");

    let set = stage_table(&format!(
        "{STAGE}cache_aware = true\nmax_cache_penalty = 4.0\n"
    ));
    let written = toml::to_string(&set).expect("serialize");
    assert!(written.contains("cache_aware = true"), "{written}");
    assert!(written.contains("max_cache_penalty = 4.0"), "{written}");
}
