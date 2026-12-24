//! Deserializers for the router options that name their key in the error.
//!
//! The router tables are internally tagged enums, and serde drops the field key
//! when it replays one from its buffer: a bad value would otherwise be reported
//! against the whole table, leaving the operator to guess the setting.

use serde::de::Error;
use serde::{Deserialize, Deserializer};

use crate::config::{DecisionChoiceSetting, DecisionSettings};

pub(crate) fn judge_max_images<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: Deserializer<'de>,
{
    named("judge_max_images", deserializer)
}

pub(crate) fn unmatched_steps<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    named("unmatched_steps", deserializer)
}

pub(crate) fn router_decision<'de, D>(deserializer: D) -> Result<Option<DecisionSettings>, D::Error>
where
    D: Deserializer<'de>,
{
    decision_table("router.decision", deserializer)
}

pub(crate) fn classifier_decision<'de, D>(
    deserializer: D,
) -> Result<Option<DecisionSettings>, D::Error>
where
    D: Deserializer<'de>,
{
    decision_table("router.classifier.decision", deserializer)
}

/// Prefixes a `decision` table's errors with its full path, joining it to the
/// key when one of the deserializers below already named it.
fn decision_table<'de, D>(path: &str, deserializer: D) -> Result<Option<DecisionSettings>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::deserialize(deserializer).map_err(|error| {
        let message = error.to_string();
        match message.strip_prefix("invalid `") {
            Some(rest) => D::Error::custom(format_args!("invalid `{path}.{rest}")),
            None => D::Error::custom(format_args!("invalid `{path}`: {message}")),
        }
    })
}

pub(crate) fn cutoff<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    named("cutoff", deserializer)
}

pub(crate) fn instructions<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    named("instructions", deserializer)
}

pub(crate) fn apply_cutoff_to<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    named("apply_cutoff_to", deserializer)
}

pub(crate) fn choices<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<DecisionChoiceSetting>>, D::Error>
where
    D: Deserializer<'de>,
{
    named("choices", deserializer)
}

pub(crate) fn cache_aware<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    named("cache_aware", deserializer)
}

pub(crate) fn max_cache_penalty<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    named("max_cache_penalty", deserializer)
}

fn named<'de, T, D>(key: &str, deserializer: D) -> Result<T, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(deserializer)
        .map_err(|error| D::Error::custom(format_args!("invalid `{key}`: {error}")))
}

#[cfg(test)]
mod tests {
    use crate::config::{test_env_lock, Config};

    const CAPABILITY: &str = r#"
[[models]]
id = "claude-classified"
[models.router]
type = "llm_classifier"
mode = "capability"
classifier_target = "judge"
strong_target = "strong"
weak_target = "weak"
base_threshold = 0.5
"#;

    const CUSTOM: &str = r#"
[[models]]
id = "claude-classified"
[models.router]
type = "llm_classifier"
mode = "custom"
default_target = "efficient"
prompt = "Select one."
response_schema = "{}"
policy = { type = "target_selector", selector = "/target" }
models = { judge = ["judge"], efficient = ["weak"], any = ["weak"] }
"#;

    const OVERLAY: &str = r#"
[[models]]
id = "claude-main"
[models.subagents]
type = "llm_classifier"
mode = "custom"
default_target = "efficient"
prompt = "Select one."
response_schema = "{}"
policy = { type = "target_selector", selector = "/target" }
models = { judge = ["judge"], efficient = ["weak"], any = ["weak"] }
"#;

    /// Appends `line` to the router or overlay table and loads the file.
    fn load_error(table: &str, line: &str) -> String {
        let path =
            std::env::temp_dir().join(format!("shunt-judge-keys-test-{}.toml", std::process::id()));
        std::fs::write(&path, format!("{table}{line}\n")).expect("the config is written");
        let _env = test_env_lock();
        let loaded = Config::load(Some(&path));
        let _ = std::fs::remove_file(&path);
        loaded
            .expect_err("a malformed value fails the load")
            .to_string()
    }

    #[test]
    fn a_malformed_judge_option_names_its_key_at_load() {
        for (table, key, values) in [
            (
                CAPABILITY,
                "judge_max_images",
                &["-1", "\"two\""] as &[&str],
            ),
            (CAPABILITY, "unmatched_steps", &["-1", "256", "\"one\""]),
            (CUSTOM, "judge_max_images", &["-1", "\"two\""]),
            (OVERLAY, "judge_max_images", &["-1", "\"two\""]),
        ] {
            for value in values {
                let error = load_error(table, &format!("{key} = {value}"));
                assert!(
                    error.contains(&format!("invalid `{key}`")),
                    "{key} = {value}: {error}"
                );
            }
        }
    }
}
