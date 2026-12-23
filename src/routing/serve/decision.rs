//! One decision-service call, in the System One format (issue #943).
//!
//! The endpoint is an operator-configured URL outside the provider table, so
//! the call shares nothing with client traffic: headers are built from
//! scratch, the key comes only from the named variable, and redirects are not
//! followed, because one would carry the key and the conversation elsewhere.

use std::collections::BTreeMap;
use std::future::ready;
use std::sync::Mutex;

use axum::body::{Body, Bytes};
use axum::http::{
    header::{AUTHORIZATION, CONTENT_TYPE},
    HeaderMap, HeaderValue,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use switchyard_libsy::{CallDecision, LibsyError};
use switchyard_protocol::{
    DecisionAnswer, DecisionKind, DecisionRequest, DecisionResponse, DecisionValue, LlmClientError,
    ModelId, Probability, ProviderConfidence, Usage,
};

use super::{bounds, client_call, AdmittedContext, JudgeFailure};
use crate::config::{CallBounds, DecisionModelConfig};
use crate::proxy::spend_gate::ServedTarget;
use crate::server::AppState;
use crate::stream_metrics::SpendTap;

type Failed = (JudgeFailure, LlmClientError);

/// The decision model one driven entry consults, rebuilt with the entry on a
/// config reload.
pub(crate) struct DecisionService {
    /// The registered name, which a pricing row names as its upstream.
    name: String,
    config: DecisionModelConfig,
    client: reqwest::Client,
}

impl DecisionService {
    pub(crate) fn new(name: &str, config: &DecisionModelConfig) -> Result<Self, String> {
        let mut client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        // `http` is accepted on loopback only. A host proxy would carry the
        // call off the machine in clear text, key included.
        if reqwest::Url::parse(&config.endpoint).is_ok_and(|url| url.scheme() == "http") {
            client = client.no_proxy();
        }
        let client = client.build().map_err(|error| error.to_string())?;
        Ok(Self {
            name: name.to_string(),
            config: config.clone(),
            client,
        })
    }

    /// The headers of one call and the key they carry. Read per call, like a
    /// provider's key, but never through the provider lookup: that one can
    /// fall back to a stored Codex login.
    fn credentials(&self) -> Result<(HeaderMap, String), Failed> {
        let name = &self.config.api_key_env;
        let refused = |problem: &'static str| {
            tracing::warn!(variable = %name, problem, "decision service not called");
            (
                JudgeFailure::UpstreamStatus,
                LlmClientError::Configuration {
                    message: format!("{name} {problem}"),
                },
            )
        };
        let key = std::env::var(name).unwrap_or_default();
        if key.trim().is_empty() {
            return Err(refused("is not set"));
        }
        let mut bearer = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| refused("cannot be sent as a header"))?;
        bearer.set_sensitive(true);
        let headers = HeaderMap::from_iter([
            (AUTHORIZATION, bearer),
            (CONTENT_TYPE, HeaderValue::from_static("application/json")),
        ]);
        Ok((headers, key))
    }

    /// Where a call for `admitted` is billed: the caller whose turn it judges.
    fn spend(&self, state: &AppState, admitted: &AdmittedContext<'_>) -> Option<SpendTap> {
        let tap = SpendTap::for_request(state, admitted.spend_principal())?;
        tap.set_target(&ServedTarget {
            provider: self.name.clone(),
            model: admitted.router_id().to_string(),
            upstream_model: self.config.model.clone(),
            meters: true,
        });
        Some(tap)
    }

    async fn ask(
        &self,
        request: &DecisionRequest,
        bounds: CallBounds,
        spend: Option<&SpendTap>,
    ) -> Result<DecisionResponse, Failed> {
        let body = encode(&self.config.model, request).map_err(|message| {
            (
                JudgeFailure::Translation,
                LlmClientError::RequestTranslation(message),
            )
        })?;
        let (headers, key) = self.credentials()?;
        // Awaited in place: dropping it is what cancels the request.
        let bytes = tokio::time::timeout(bounds.judge_timeout, async {
            let response = self
                .client
                .post(&self.config.endpoint)
                .headers(headers)
                .body(body)
                .send()
                .await
                .map_err(|error| transport(error.without_url()))?;
            let status = response.status();
            let bytes = bounds::collect_bounded(
                Body::from_stream(response.bytes_stream()),
                bounds.judge_max_response_bytes,
            )
            .await
            .map_err(|error| match error {
                bounds::CollectError::Oversized(oversized) => (
                    JudgeFailure::Oversized,
                    LlmClientError::InvalidResponse {
                        source: Box::new(oversized),
                    },
                ),
                bounds::CollectError::Transport(source) => transport(source),
            })?;
            // Before the reply is read: an answer that proves unusable still
            // cost what it reports.
            if let Some(tap) = spend {
                tap.bill_json(status, &bytes);
            }
            if !status.is_success() {
                return Err((
                    JudgeFailure::UpstreamStatus,
                    LlmClientError::UpstreamHttp {
                        status,
                        body: String::from_utf8_lossy(&bytes).replace(&key, "[REDACTED]"),
                        headers: Box::default(),
                    },
                ));
            }
            Ok::<Bytes, Failed>(bytes)
        })
        .await
        .map_err(|elapsed| {
            (
                JudgeFailure::Timeout,
                LlmClientError::Timeout {
                    source: Box::new(elapsed),
                },
            )
        })??;
        decode(&bytes, request).map_err(|error| (JudgeFailure::InvalidReply, error))
    }
}

/// Serve one `Step::CallDecision`, always answering it: with the service's
/// reply, or with the typed failure the algorithm falls back on.
pub(crate) async fn decision_call(
    state: &AppState,
    admitted: &AdmittedContext<'_>,
    service: Option<&DecisionService>,
    call: CallDecision,
    bounds: CallBounds,
    failure: &Mutex<Option<JudgeFailure>>,
) -> switchyard_libsy::Result<()> {
    let Some(service) = service else {
        // An entry is built with its service, so this is defensive.
        return call.respond(ready(Err(LibsyError::NoTargets))).await;
    };
    let spend = service.spend(state, admitted);
    let result = service
        .ask(&call.request, bounds, spend.as_ref())
        .await
        .map_err(|(kind, error)| client_call(&call.model, failure, kind, error));
    call.respond(ready(result)).await
}

fn transport(source: impl std::error::Error + Send + Sync + 'static) -> Failed {
    (
        JudgeFailure::UpstreamStatus,
        LlmClientError::Transport {
            source: Box::new(source),
        },
    )
}

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    state: &'a Value,
    questions: BTreeMap<&'a str, WireQuestion<'a>>,
}

#[derive(Serialize)]
struct WireQuestion<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    instructions: &'a Value,
    criteria: BTreeMap<&'a str, Option<&'a Value>>,
}

fn encode(model: &str, request: &DecisionRequest) -> Result<Vec<u8>, String> {
    let mut questions = BTreeMap::new();
    for (id, question) in &request.questions {
        let DecisionKind::Choice { options } = &question.kind else {
            return Err(format!("question {id:?} is not a choice"));
        };
        let criteria = options
            .iter()
            .map(|option| (option.id.as_str(), option.description.as_ref()))
            .collect();
        questions.insert(
            id.as_str(),
            WireQuestion {
                kind: "choice",
                instructions: &question.instructions,
                criteria,
            },
        );
    }
    serde_json::to_vec(&WireRequest {
        model,
        state: &request.input,
        questions,
    })
    .map_err(|error| error.to_string())
}

#[derive(Deserialize)]
struct WireResponse {
    id: Option<String>,
    model: Option<ModelId>,
    answers: BTreeMap<String, WireAnswer>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct WireAnswer {
    #[serde(flatten)]
    value: WireValue,
    confidence: Option<ProviderConfidence>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireValue {
    Refusal,
    Choice {
        choice: String,
        probabilities: Option<BTreeMap<String, Probability>>,
    },
}

/// A refusal and an unusable probability are valid replies: libsy reads them
/// as no verdict.
fn decode(bytes: &[u8], request: &DecisionRequest) -> Result<DecisionResponse, LlmClientError> {
    let reply: WireResponse =
        serde_json::from_slice(bytes).map_err(|error| LlmClientError::InvalidResponse {
            source: Box::new(error),
        })?;
    if !reply.answers.keys().eq(request.questions.keys()) {
        return Err(LlmClientError::ResponseTranslation(
            "the answers do not match the questions".to_string(),
        ));
    }
    let mut answers = BTreeMap::new();
    for ((id, answer), question) in reply.answers.into_iter().zip(request.questions.values()) {
        let value = match (answer.value, &question.kind) {
            (WireValue::Refusal, _) => DecisionValue::Refusal,
            (
                WireValue::Choice {
                    choice,
                    probabilities,
                },
                DecisionKind::Choice { options },
            ) if options.iter().any(|option| option.id == choice) => DecisionValue::Choice {
                selected: choice,
                probabilities,
            },
            _ => {
                return Err(LlmClientError::ResponseTranslation(
                    "an answer is not one of the declared options".to_string(),
                ))
            }
        };
        answers.insert(
            id,
            DecisionAnswer {
                value,
                provider_confidence: answer.confidence,
            },
        );
    }
    Ok(DecisionResponse {
        id: reply.id,
        model: reply.model,
        answers,
        usage: reply.usage.unwrap_or_default(),
    })
}
