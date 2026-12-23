//! Registration and placement rules for `[decision_models.<name>]`.

use super::*;
use crate::testutil::log_capture::capture_logs;

const COMPOSITE: &str = r#"
[models.router]
type = "composite"
[models.router.classifier]
target = "decide"
classify_trigger = "user_turn"
[models.router.stage]
capable_target = "claude-opus-4-8"
efficient_target = "claude-sonnet-4-6"
confidence_threshold = 0.5
"#;

const CAPABILITY: &str = r#"
[models.router]
type = "llm_classifier"
mode = "capability"
classifier_target = "decide"
strong_target = "claude-opus-4-8"
weak_target = "claude-sonnet-4-6"
"#;

const ENDPOINT: &str = "https://decide.example/v1/decisions";

fn registration(name: &str, endpoint: &str) -> String {
    format!(
        "[decision_models.\"{name}\"]\nendpoint = \"{endpoint}\"\n\
         api_key_env = \"DECISION_API_KEY\"\nmodel = \"vendor/decide\"\n"
    )
}

/// `Config::load` of a written file, which is what `shunt check` runs.
fn load(entry: &str, registrations: &str) -> Result<Config, ConfigError> {
    static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "shunt-decision-model-{}-{}.toml",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let toml = format!(
        "[server]\ndefault_provider = \"anthropic\"\n{registrations}\n\
         [[models]]\nid = \"claude-router\"\n{entry}"
    );
    std::fs::write(&path, toml).expect("write config");
    let _env = crate::config::test_env_lock();
    let loaded = Config::load(Some(&path));
    let _ = std::fs::remove_file(&path);
    loaded
}

fn load_error(entry: &str, registrations: &str) -> ConfigError {
    load(entry, registrations).expect_err("the config must be refused")
}

#[test]
fn a_decision_judge_loads_without_a_base_threshold() {
    for entry in [COMPOSITE, CAPABILITY] {
        let config = load(entry, &registration("decide", ENDPOINT)).expect("loads");
        // The round trip `Config::load` depends on.
        let emitted = toml::to_string(&config).expect("serializes");
        assert!(!emitted.contains("base_threshold"), "{emitted}");
        assert!(emitted.contains("[decision_models.decide]"), "{emitted}");
    }
}

#[test]
fn a_chat_judge_still_requires_a_base_threshold() {
    for (entry, expected) in [
        (COMPOSITE, "classifier.base_threshold"),
        (CAPABILITY, "base_threshold"),
    ] {
        let entry = entry.replace("\"decide\"", "\"claude-haiku-4-5\"");
        // A keyed default provider, so the judge is otherwise acceptable.
        let keyed = "[providers.anthropic]\nauth = \"api_key\"\napi_key_env = \"JUDGE_KEY\"\n";
        let error = load_error(&entry, keyed);
        assert!(
            matches!(&error, ConfigError::MissingBaseThreshold { key, judge, .. }
                if *key == expected && judge == "claude-haiku-4-5"),
            "{error}"
        );
    }
}

#[test]
fn a_suffixed_judge_is_recognized_without_a_default_provider_warning() {
    for entry in [COMPOSITE, CAPABILITY] {
        let entry = entry.replace("\"decide\"", "\"decide[1m]\"");
        let config = load(&entry, &registration("decide", ENDPOINT)).expect("loads");
        assert!(config.decision_model("decide[1M]").is_some());
        let (_, logs) = capture_logs(|| config.warn_router_targets_unresolvable());
        // The two answer targets warn here; the judge must not.
        assert!(logs.contains("claude-opus-4-8"), "{logs}");
        assert!(!logs.contains("decide"), "{logs}");
    }
}

#[test]
fn a_decision_model_cannot_answer() {
    let cases = [
        (
            COMPOSITE.replace("\"claude-opus-4-8\"", "\"decide\""),
            "router.stage.capable_target",
        ),
        (
            CAPABILITY.replace("\"claude-sonnet-4-6\"", "\"decide[1m]\""),
            "router.weak_target",
        ),
        (
            "[models.subagents]\ntype = \"passthrough\"\ntarget = \"decide\"\n".to_string(),
            "subagents.target",
        ),
    ];
    for (entry, expected) in cases {
        let error = load_error(&entry, &registration("decide", ENDPOINT));
        assert!(
            matches!(&error, ConfigError::DecisionModelAsTarget { key, .. } if key == expected),
            "{expected}: {error}"
        );
    }
}

#[test]
fn no_other_judge_may_name_a_decision_model() {
    let groups = r#"default_target = "efficient"
prompt = "Pick a group."
response_schema = '{"type":"object"}'
policy = { type = "target_selector", selector = "/target" }
models = { judge = ["decide"], efficient = ["claude-sonnet-4-6"], any = ["claude-sonnet-4-6"] }
"#;
    let cases = [
        (
            format!("[models.router]\ntype = \"llm_classifier\"\nmode = \"custom\"\n{groups}"),
            "router.models.judge",
        ),
        (
            "[models.router]\ntype = \"llm_classifier\"\nmode = \"escalation\"\n\
             classifier_target = \"decide\"\nstrong_target = \"claude-opus-4-8\"\n\
             weak_target = \"claude-sonnet-4-6\"\n"
                .to_string(),
            "router.classifier_target",
        ),
        (
            "[models.router]\ntype = \"stage_router\"\ncapable_target = \"claude-opus-4-8\"\n\
             efficient_target = \"claude-sonnet-4-6\"\nconfidence_threshold = 0.5\n\
             [models.router.classifier]\ntarget = \"decide\"\n"
                .to_string(),
            "router.classifier.target",
        ),
        (
            "[models.router]\ntype = \"advisor\"\nexecutor_target = \"claude-sonnet-4-6\"\n\
             advisor_target = \"decide\"\n"
                .to_string(),
            "router.advisor_target",
        ),
        (
            format!("[models.subagents]\ntype = \"llm_classifier\"\nmode = \"custom\"\n{groups}"),
            "subagents.models.judge",
        ),
    ];
    for (entry, expected) in cases {
        let error = load_error(&entry, &registration("decide", ENDPOINT));
        assert!(
            matches!(&error, ConfigError::UnsupportedDecisionJudge { key, .. } if key == expected),
            "{expected}: {error}"
        );
    }
}

#[test]
fn an_unsafe_endpoint_is_refused_without_echoing_it() {
    for endpoint in [
        "http://decide.example/v1",
        "ftp://decide.example/v1",
        "https://user:hunter2@decide.example/v1",
        "https://user@decide.example/v1",
        "not a url",
    ] {
        let error = load_error(CAPABILITY, &registration("decide", endpoint));
        assert!(
            matches!(&error, ConfigError::InvalidDecisionModelEndpoint { name } if name == "decide"),
            "{endpoint}: {error}"
        );
        let message = error.to_string();
        assert!(
            message.contains("[decision_models.decide] endpoint"),
            "{message}"
        );
        assert!(!message.contains("hunter2"), "{message}");
    }
    load(CAPABILITY, &registration("decide", "http://127.0.0.1:9/v1")).expect("loopback http");
}

#[test]
fn a_name_already_in_use_is_refused() {
    let route = "[[routes]]\nmodel = \"routed\"\nprovider = \"anthropic\"\n";
    for (name, extra, expected) in [
        ("openai", "", "a provider"),
        ("claude-router", "", "a [[models]] id"),
        ("routed", route, "a [[routes]] model"),
    ] {
        let registrations = format!("{}{extra}", registration(name, ENDPOINT));
        let error = load_error("", &registrations);
        assert!(
            matches!(&error, ConfigError::DecisionModelNameInUse { used_by, .. }
                if *used_by == expected),
            "{name}: {error}"
        );
        assert!(error
            .to_string()
            .contains(&format!("[decision_models.{name}]")));
    }
}

#[test]
fn blank_and_suffixed_registrations_are_refused() {
    let error = load_error("", &registration(" ", ENDPOINT));
    assert!(
        matches!(error, ConfigError::EmptyDecisionModelName),
        "{error}"
    );

    let error = load_error("", &registration("decide[1m]", ENDPOINT));
    assert!(
        matches!(error, ConfigError::DecisionModelContextWindowHint { .. }),
        "{error}"
    );

    for key in ["endpoint", "api_key_env", "model"] {
        let registrations = registration("decide", ENDPOINT)
            .lines()
            .map(|line| {
                if line.starts_with(&format!("{key} =")) {
                    format!("{key} = \" \"\n")
                } else {
                    format!("{line}\n")
                }
            })
            .collect::<String>();
        let error = load_error("", &registrations);
        assert!(
            matches!(&error, ConfigError::EmptyDecisionModelKey { key: found, .. } if *found == key),
            "{key}: {error}"
        );
    }
}

#[test]
fn a_key_env_that_cannot_be_a_variable_name_is_refused_without_echoing_it() {
    for key_env in ["DECISION_API_KEY=hunter2", "hunter2\\u0000"] {
        let registrations = registration("decide", ENDPOINT).replace("DECISION_API_KEY", key_env);
        let error = load_error(CAPABILITY, &registrations);
        assert!(
            matches!(&error, ConfigError::InvalidDecisionModelKeyEnv { name } if name == "decide"),
            "{error}"
        );
        let message = error.to_string();
        assert!(message.contains("api_key_env"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
    }
}

/// The unused-row warnings of one pricing row, on a loaded config.
fn unused_row_warnings(config: &Config, upstream: &str, model: &str) -> usize {
    let mut config = config.clone();
    config.server.spend = Some(crate::config::SpendConfig {
        pricing: Some(crate::config::PricingConfig {
            multiplier: 1.0,
            overrides: vec![crate::config::PricingOverride {
                upstream: upstream.to_string(),
                model: model.to_string(),
                input: 1.0,
                output: 1.0,
                cache_read: 1.0,
                cache_write: 1.0,
            }],
        }),
        ..Default::default()
    });
    let (checked, logs) = capture_logs(|| config.validate_pricing());
    checked.expect("the row names a known upstream");
    logs.matches("will never price anything").count()
}

#[test]
fn a_pricing_row_may_name_the_decision_model_as_its_upstream() {
    let registrations = [
        registration("decide", ENDPOINT),
        registration("spare", ENDPOINT),
    ]
    .concat();
    for entry in [COMPOSITE, CAPABILITY] {
        let config = load(entry, &registrations).expect("the config loads");
        for (upstream, model, warnings) in [
            ("decide", "vendor/decide", 0),
            ("decide", "Vendor/Decide[1m]", 0),
            // The router's own id prices its judge call, as for a chat judge.
            ("decide", "claude-router", 0),
            ("decide", "vendor/other", 1),
            ("decide", "claude-opus-4-8", 1),
            // Registered, but no router asks it.
            ("spare", "vendor/decide", 1),
        ] {
            assert_eq!(
                unused_row_warnings(&config, upstream, model),
                warnings,
                "{upstream} {model}"
            );
        }
    }
}

/// A chat judge's id routes by prefix, a decision model's name does not.
#[test]
fn a_decision_judge_makes_no_other_upstreams_pricing_row_usable() {
    let registrations = format!(
        "{}[[route_prefixes]]\nprefix = \"decide\"\nprovider = \"codex\"\n",
        registration("decide", ENDPOINT)
    );
    let chat = CAPABILITY.replace("\"decide\"", "\"decide-chat\"") + "base_threshold = 0.5\n";
    for (entry, warnings) in [(CAPABILITY, 1), (chat.as_str(), 0)] {
        let config = load(entry, &registrations).expect("the config loads");
        assert_eq!(
            unused_row_warnings(&config, "codex", "claude-router"),
            warnings,
            "{entry}"
        );
    }
}
