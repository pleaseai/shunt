//! The judge settings each router form hands to libsy.

use super::*;

const CAPABILITY: &str = r#"
type = "llm_classifier"
mode = "capability"
classifier_target = "judge"
strong_target = "strong"
weak_target = "weak"
"#;

const COMPOSITE: &str = r#"
type = "composite"
[stage]
capable_target = "strong"
efficient_target = "weak"
confidence_threshold = 0.5
[classifier]
target = "judge"
classify_trigger = "user_turn"
"#;

/// Libsy's settings for a router table with `keys` appended to it.
fn judge(router: &str, keys: &str, decision_judge: bool) -> TaskClassifierConfig {
    match toml::from_str(&format!("{router}{keys}")).expect("the table parses") {
        RouterConfig::LlmClassifier(ShuntClassifierConfig::Capability(capability)) => {
            capability_config(&capability, decision_judge)
        }
        RouterConfig::Composite(composite) => composite_judge(&composite, decision_judge),
        other => panic!("unexpected router {other:?}"),
    }
    .expect("the settings build")
}

/// The expected text was captured before the decision settings were added.
#[test]
fn a_chat_judge_gets_the_values_it_always_had() {
    let written = "base_threshold = 0.5\nthreshold_step = 0.2\nunmatched_steps = 2\n\
                   max_output_tokens = 64\nprompt = \"Judge.\"\n";
    for (router, keys, expected) in [
        (
            CAPABILITY,
            "base_threshold = 0.5\n",
            r#"TaskClassifierConfig { judge: Llm(LlmCapabilityConfig { base_threshold: 0.5, threshold_step: 0.0, unmatched_steps: 1, contract: ClassifierContractConfig { prompt: None, response_format_type: JsonSchema }, max_output_tokens: 4096, judge_deadline_ms: None }), fail_open: true, classify_trigger: EveryRequest, message_hash_fallback: false, recent_turn_window: None, judge_max_images: None }"#,
        ),
        (
            CAPABILITY,
            written,
            r#"TaskClassifierConfig { judge: Llm(LlmCapabilityConfig { base_threshold: 0.5, threshold_step: 0.2, unmatched_steps: 2, contract: ClassifierContractConfig { prompt: Some("Judge."), response_format_type: JsonSchema }, max_output_tokens: 64, judge_deadline_ms: None }), fail_open: true, classify_trigger: EveryRequest, message_hash_fallback: false, recent_turn_window: None, judge_max_images: None }"#,
        ),
        (
            COMPOSITE,
            "base_threshold = 0.5\n",
            r#"TaskClassifierConfig { judge: Llm(LlmCapabilityConfig { base_threshold: 0.5, threshold_step: 0.0, unmatched_steps: 1, contract: ClassifierContractConfig { prompt: None, response_format_type: JsonSchema }, max_output_tokens: 4096, judge_deadline_ms: None }), fail_open: true, classify_trigger: UserTurn, message_hash_fallback: false, recent_turn_window: None, judge_max_images: None }"#,
        ),
    ] {
        assert_eq!(format!("{:?}", judge(router, keys, false)), expected);
    }
}

fn decision(router: &str, keys: &str) -> switchyard_libsy::DecisionJudgeConfig {
    match judge(router, keys, true).judge {
        CapabilityJudgeConfig::Decision(config) => config,
        other => panic!("expected a decision judge, got {other:?}"),
    }
}

#[test]
fn an_unset_decision_key_keeps_the_routers_default() {
    let libsy = switchyard_libsy::DecisionJudgeConfig::default();
    for (router, table, cutoff) in [
        (CAPABILITY, "[decision]\n", None),
        (COMPOSITE, "[classifier.decision]\n", Some(0.92)),
    ] {
        for keys in ["", table] {
            let config = decision(router, keys);
            assert_eq!(config.cutoff, cutoff);
            assert_eq!(config.instructions, None);
            assert_eq!(config.choices, libsy.choices);
            assert_eq!(config.apply_cutoff_to, libsy.apply_cutoff_to);
        }
    }
}

#[test]
fn written_decision_keys_reach_libsy() {
    for (router, table) in [(CAPABILITY, "decision"), (COMPOSITE, "classifier.decision")] {
        let config = decision(
            router,
            &format!(
                "[{table}]\ncutoff = 0.25\ninstructions = \"Pick.\"\napply_cutoff_to = \"hard\"\n\
                 choices = [{{ id = \"hard\", description = \"Hard.\" }}]\n"
            ),
        );
        assert_eq!(config.cutoff, Some(0.25));
        assert_eq!(config.instructions.as_deref(), Some("Pick."));
        assert_eq!(config.apply_cutoff_to, "hard");
        assert_eq!(
            config.choices,
            [switchyard_libsy::DecisionChoice {
                id: "hard".to_string(),
                description: "Hard.".to_string(),
            }]
        );
    }
}
