//! Which keys each kind of judge accepts, and the `decision` table's rules.

use crate::config::{test_env_lock, Config, ConfigError, RouterConfig};

const CAPABILITY: &str = r#"
[models.router]
type = "llm_classifier"
mode = "capability"
classifier_target = "decide"
strong_target = "claude-opus-4-8"
weak_target = "claude-sonnet-4-6"
"#;

const COMPOSITE: &str = r#"
[models.router]
type = "composite"
[models.router.stage]
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
confidence_threshold = 0.5
[models.router.classifier]
target = "decide"
classify_trigger = "user_turn"
"#;

/// Each router form with the header of its `decision` table, its path in an
/// error, and the path of the table the judge is named in.
const FORMS: [(&str, &str, &str); 2] = [
    (CAPABILITY, "[models.router.decision]", "router"),
    (
        COMPOSITE,
        "[models.router.classifier.decision]",
        "router.classifier",
    ),
];

/// `Config::load` of a written file, which is what `shunt check` runs. A keyed
/// default provider makes a chat-model judge acceptable.
fn load(entry: &str) -> Result<Config, ConfigError> {
    static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "shunt-decision-settings-{}-{}.toml",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let toml = format!(
        "[server]\ndefault_provider = \"anthropic\"\n\
         [providers.anthropic]\nauth = \"api_key\"\napi_key_env = \"JUDGE_KEY\"\n\
         [decision_models.decide]\nendpoint = \"https://decide.example/v1\"\n\
         api_key_env = \"DECISION_API_KEY\"\nmodel = \"vendor/decide\"\n\
         [[models]]\nid = \"claude-router\"\n{entry}"
    );
    std::fs::write(&path, toml).expect("write config");
    let _env = test_env_lock();
    let loaded = Config::load(Some(&path));
    let _ = std::fs::remove_file(&path);
    loaded
}

fn load_error(entry: &str) -> ConfigError {
    load(entry).expect_err("the config must be refused")
}

fn chat(entry: &str) -> String {
    entry.replace("\"decide\"", "\"claude-haiku-4-5\"")
}

/// AC-014. Every value but the last two is the chat-model default or otherwise
/// legal; the out-of-range ones must still report the conflict.
#[test]
fn a_chat_model_key_beside_a_decision_judge_is_refused_by_name() {
    let capability = [
        "base_threshold = 0.5",
        "threshold_step = 0.0",
        "unmatched_steps = 1",
        "prompt = \"Judge.\"",
        "max_output_tokens = 4096",
        "base_threshold = 7.0",
        "max_output_tokens = 0",
    ];
    let composite = ["base_threshold = 0.5", "base_threshold = 7.0"];
    for (entry, table, lines) in [
        (CAPABILITY, "router", &capability[..]),
        (COMPOSITE, "router.classifier", &composite[..]),
    ] {
        for line in lines {
            // Both fixtures end in the table that holds the judge.
            let error = load_error(&format!("{entry}{line}\n"));
            let name = line.split(' ').next().expect("a key");
            let expected = format!("{table}.{name}");
            assert!(
                matches!(&error, ConfigError::DecisionJudgeSettingConflict { key, .. }
                    if *key == expected),
                "{line}: {error}"
            );
            assert!(error.to_string().contains(&expected), "{error}");
        }
    }
}

/// AC-015, including a table that sets nothing.
#[test]
fn a_decision_table_beside_a_chat_judge_is_refused_by_name() {
    for (entry, header, table) in FORMS {
        for keys in ["cutoff = 0.5", "instructions = \"Pick.\"", ""] {
            let entry = chat(entry);
            let error = load_error(&format!("{entry}base_threshold = 0.5\n{header}\n{keys}\n"));
            let expected = format!("{table}.decision");
            assert!(
                matches!(&error, ConfigError::DecisionSettingsForChatJudge { key, judge, .. }
                    if *key == expected && judge == "claude-haiku-4-5"),
                "{keys}: {error}"
            );
            assert!(error.to_string().contains(&expected), "{error}");
        }
    }
}

/// AC-016.
#[test]
fn an_invalid_decision_setting_is_refused_by_name() {
    let choice = "{ id = \"a\", description = \"A.\" }";
    let repeated = format!("apply_cutoff_to = \"a\"\nchoices = [{choice}, {choice}]");
    // The default `apply_cutoff_to` names none of the custom choices.
    let orphaned = format!("choices = [{choice}]");
    for (keys, name) in [
        ("cutoff = -0.1", "cutoff"),
        ("cutoff = 1.1", "cutoff"),
        ("cutoff = nan", "cutoff"),
        ("cutoff = inf", "cutoff"),
        ("cutoff = -inf", "cutoff"),
        (repeated.as_str(), "choices"),
        ("choices = []", "choices"),
        ("apply_cutoff_to = \"a\"", "apply_cutoff_to"),
        (orphaned.as_str(), "apply_cutoff_to"),
    ] {
        for (entry, header, table) in FORMS {
            let error = load_error(&format!("{entry}{header}\n{keys}\n"));
            let expected = format!("{table}.decision.{name}");
            assert!(
                matches!(&error, ConfigError::InvalidDecisionSetting { key, .. }
                    if *key == expected),
                "{keys}: {error}"
            );
            assert!(error.to_string().contains(&expected), "{error}");
        }
    }
}

#[test]
fn a_malformed_decision_setting_is_named_at_load() {
    for (keys, name) in [
        ("cutoff = \"high\"", ".cutoff`"),
        ("instructions = 1", ".instructions`"),
        ("apply_cutoff_to = 1", ".apply_cutoff_to`"),
        ("choices = \"a\"", ".choices`"),
        ("choices = [{ id = \"a\" }]", ".choices`"),
        ("cutof = 0.5", "`: unknown field: found `cutof`"),
    ] {
        for (entry, header, table) in FORMS {
            let error = load_error(&format!("{entry}{header}\n{keys}\n")).to_string();
            let expected = format!("invalid `{table}.decision{name}");
            assert!(error.contains(&expected), "{keys}: {error}");
        }
    }
}

#[test]
fn decision_settings_load_and_round_trip() {
    let keys = "cutoff = 1\ninstructions = \"Pick.\"\napply_cutoff_to = \"a\"\n\
                choices = [{ id = \"a\", description = \"A.\" }]";
    for (entry, header, _) in FORMS {
        for keys in [keys, "cutoff = 0.0", ""] {
            let config = load(&format!("{entry}{header}\n{keys}\n")).expect("loads");
            let router = config.models[0].router.as_ref().expect("a router");
            let emitted = toml::to_string(router).expect("serializes");
            let reread: RouterConfig = toml::from_str(&emitted).expect("parses back");
            assert_eq!(&reread, router, "{emitted}");
            assert!(emitted.contains("decision]"), "{emitted}");
        }
    }
}

/// The keys that became optional stay absent, and resolve to the old defaults.
#[test]
fn a_chat_judge_config_loads_to_the_same_values() {
    let entry = chat(CAPABILITY);
    let config = load(&format!("{entry}base_threshold = 0.5\n")).expect("loads");
    let Some(RouterConfig::LlmClassifier(crate::config::LlmClassifierConfig::Capability(
        capability,
    ))) = &config.models[0].router
    else {
        panic!("capability mode");
    };
    assert_eq!(capability.base_threshold, Some(0.5));
    assert_eq!(capability.threshold_step(), 0.0);
    assert_eq!(capability.max_output_tokens(), 4096);
    assert_eq!(capability.decision, None);
    let emitted = toml::to_string(&config.models[0]).expect("serializes");
    for key in ["threshold_step", "max_output_tokens", "decision"] {
        assert!(!emitted.contains(key), "{emitted}");
    }
}
