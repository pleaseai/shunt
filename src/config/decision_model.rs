//! `[decision_models.<name>]`: a model that only answers a router's question.
//!
//! It is not a route, a provider, or a `[[models]]` entry. Only the judge of a
//! composite router or of a capability classifier may name it.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use switchyard_libsy::{DecisionChoice, DecisionJudgeConfig};

use super::{url_uses_safe_transport, Config, ConfigError, LlmClassifierConfig, RouterConfig};
use crate::routing::strip_context_window_hint;

/// One `[decision_models.<name>]` table. It names the variable holding the
/// key, never the key itself.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionModelConfig {
    /// HTTPS, or HTTP on loopback, without credentials in the URL.
    pub endpoint: String,
    /// Environment variable holding the service's key.
    pub api_key_env: String,
    /// Model name sent to the service.
    pub model: String,
}

/// The `decision` table beside a decision model judge. An unset key keeps the
/// router's default.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionSettings {
    /// The turn is capable when the compared probability is above this.
    #[serde(
        default,
        deserialize_with = "super::router::cutoff",
        skip_serializing_if = "Option::is_none"
    )]
    pub cutoff: Option<f64>,
    /// Replaces the default instructions.
    #[serde(
        default,
        deserialize_with = "super::router::instructions",
        skip_serializing_if = "Option::is_none"
    )]
    pub instructions: Option<String>,
    /// The choice whose probability is compared with `cutoff`.
    #[serde(
        default,
        deserialize_with = "super::router::apply_cutoff_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub apply_cutoff_to: Option<String>,
    /// Replaces the default choices. Tables, so last.
    #[serde(
        default,
        deserialize_with = "super::router::choices",
        skip_serializing_if = "Option::is_none"
    )]
    pub choices: Option<Vec<DecisionChoiceSetting>>,
}

/// One entry of `decision.choices`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionChoiceSetting {
    pub id: String,
    pub description: String,
}

impl DecisionSettings {
    /// libsy's judge settings, with `default_cutoff` for an unset `cutoff`.
    /// `None` there keeps libsy's own.
    pub(crate) fn to_libsy(&self, default_cutoff: Option<f64>) -> DecisionJudgeConfig {
        let mut config = DecisionJudgeConfig {
            cutoff: self.cutoff.or(default_cutoff),
            instructions: self.instructions.clone(),
            ..DecisionJudgeConfig::default()
        };
        if let Some(choices) = &self.choices {
            config.choices = choices
                .iter()
                .map(|choice| DecisionChoice {
                    id: choice.id.clone(),
                    description: choice.description.clone(),
                })
                .collect();
        }
        if let Some(id) = &self.apply_cutoff_to {
            config.apply_cutoff_to.clone_from(id);
        }
        config
    }

    /// The key at fault and why. These are libsy's rules, spelled here so the
    /// error names shunt's setting.
    pub(crate) fn problem(&self) -> Option<(&'static str, String)> {
        let config = self.to_libsy(None);
        // NaN is in no range, so it is refused too.
        if config.cutoff.is_some_and(|v| !(0.0..=1.0).contains(&v)) {
            return Some(("cutoff", "must be between 0 and 1".to_string()));
        }
        if config.choices.is_empty() {
            return Some(("choices", "must not be empty".to_string()));
        }
        let mut ids = BTreeSet::new();
        for choice in &config.choices {
            if !ids.insert(choice.id.as_str()) {
                return Some(("choices", format!("repeats the id {:?}", choice.id)));
            }
        }
        if !ids.contains(config.apply_cutoff_to.as_str()) {
            let reason = format!("{:?} names no choice", config.apply_cutoff_to);
            return Some(("apply_cutoff_to", reason));
        }
        None
    }
}

impl Config {
    /// The decision model a written id names, `[1m]` hint or not.
    pub fn decision_model(&self, id: &str) -> Option<&DecisionModelConfig> {
        self.decision_models.get(strip_context_window_hint(id))
    }

    /// The decision model this router consults, by its registered name.
    /// Validation allows one only where the router has a single judge.
    pub(crate) fn decision_judge(
        &self,
        router: &RouterConfig,
    ) -> Option<(&str, &DecisionModelConfig)> {
        router.judges().into_iter().find_map(|judge| {
            self.decision_models
                .get_key_value(strip_context_window_hint(judge))
                .map(|(name, decision)| (name.as_str(), decision))
        })
    }

    pub(crate) fn has_decision_judge(&self, router: &RouterConfig) -> bool {
        self.decision_judge(router).is_some()
    }

    pub(crate) fn validate_decision_models(&self) -> Result<(), ConfigError> {
        for (name, decision) in &self.decision_models {
            if name.trim().is_empty() {
                return Err(ConfigError::EmptyDecisionModelName);
            }
            if strip_context_window_hint(name) != name {
                return Err(ConfigError::DecisionModelContextWindowHint { name: name.clone() });
            }
            for (key, value) in [
                ("endpoint", &decision.endpoint),
                ("api_key_env", &decision.api_key_env),
                ("model", &decision.model),
            ] {
                if value.trim().is_empty() {
                    return Err(ConfigError::EmptyDecisionModelKey {
                        name: name.clone(),
                        key,
                    });
                }
            }
            // The value is left out of the error: it may be a pasted `NAME=key`.
            if decision.api_key_env.contains(['=', '\0']) {
                return Err(ConfigError::InvalidDecisionModelKeyEnv { name: name.clone() });
            }
            // The URL is left out of the error: it may carry a credential.
            let safe = reqwest::Url::parse(&decision.endpoint).is_ok_and(|url| {
                url_uses_safe_transport(&url)
                    && url.username().is_empty()
                    && url.password().is_none()
            });
            if !safe {
                return Err(ConfigError::InvalidDecisionModelEndpoint { name: name.clone() });
            }
            let used_by = if self.providers.contains_key(name) {
                Some("a provider")
            } else if self
                .models
                .iter()
                .any(|model| strip_context_window_hint(&model.id) == name)
            {
                Some("a [[models]] id")
            } else if self
                .routes
                .iter()
                .any(|route| strip_context_window_hint(&route.model) == name)
            {
                Some("a [[routes]] model")
            } else {
                None
            };
            if let Some(used_by) = used_by {
                return Err(ConfigError::DecisionModelNameInUse {
                    name: name.clone(),
                    used_by,
                });
            }
        }
        Ok(())
    }

    /// A decision model never answers, and judges only the two router forms
    /// that can read its probability.
    pub(crate) fn validate_router_decision_models(
        &self,
        model_id: &str,
        router: &RouterConfig,
    ) -> Result<(), ConfigError> {
        for (key, target) in router.named_targets() {
            self.reject_decision_target(model_id, "router", &key, target)?;
        }
        let supported = matches!(
            router,
            RouterConfig::Composite(_)
                | RouterConfig::LlmClassifier(LlmClassifierConfig::Capability(_))
        );
        if !supported {
            for (key, judge) in router.named_judges() {
                self.reject_decision_judge(model_id, "router", &key, judge)?;
            }
        }
        Ok(())
    }

    pub(crate) fn reject_decision_target(
        &self,
        model_id: &str,
        table: &str,
        key: &str,
        target: &str,
    ) -> Result<(), ConfigError> {
        if self.decision_model(target).is_some() {
            return Err(ConfigError::DecisionModelAsTarget {
                model: model_id.to_string(),
                key: format!("{table}.{key}"),
                target: target.to_string(),
            });
        }
        Ok(())
    }

    pub(crate) fn reject_decision_judge(
        &self,
        model_id: &str,
        table: &str,
        key: &str,
        judge: &str,
    ) -> Result<(), ConfigError> {
        if self.decision_model(judge).is_some() {
            return Err(ConfigError::UnsupportedDecisionJudge {
                model: model_id.to_string(),
                key: format!("{table}.{key}"),
                target: judge.to_string(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
