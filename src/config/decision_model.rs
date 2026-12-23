//! `[decision_models.<name>]`: a model that only answers a router's question.
//!
//! It is not a route, a provider, or a `[[models]]` entry. Only the judge of a
//! composite router or of a capability classifier may name it.

use serde::{Deserialize, Serialize};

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

impl Config {
    /// The decision model a written id names, `[1m]` hint or not.
    pub fn decision_model(&self, id: &str) -> Option<&DecisionModelConfig> {
        self.decision_models.get(strip_context_window_hint(id))
    }

    /// Whether this router consults a decision model. Validation allows one
    /// only where the router has a single judge.
    pub(crate) fn has_decision_judge(&self, router: &RouterConfig) -> bool {
        router
            .named_judges()
            .iter()
            .any(|(_, judge)| self.decision_model(judge).is_some())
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
