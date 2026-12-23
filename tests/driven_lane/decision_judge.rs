//! A `[decision_models.<name>]` judge, seen from outside the gateway: what it
//! is asked and where its probability sends the turn. `decision_fallback` holds
//! the turns it must not decide.

use reqwest::StatusCode;
use serde_json::{json, Value};
use shunt::config::{Config, DecisionModelConfig};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

use crate::decision_composite::{composite, DECISION};
use crate::judge_harness::driven::{lane_config_with, only_request_body, Entry, Judge};
use crate::judge_harness::{
    can_bind_loopback, client, env, start_gateway, tier_reply, TestGateway, CAPABLE_UPSTREAM_MODEL,
    CLIENT_TOKEN, EFFICIENT_UPSTREAM_MODEL, ROUTER_ID, SESSION,
};
use crate::{post_with, source, user_turn};

pub(crate) const KEY_ENV: &str = "SHUNT_TEST_DECISION_KEY";
pub(crate) const KEY: &str = "decision-service-key";

/// Tiers that answer anything, and the decision service under test.
pub(crate) struct Deployment {
    pub(crate) capable: MockServer,
    pub(crate) efficient: MockServer,
    pub(crate) service: MockServer,
}

impl Deployment {
    pub(crate) async fn new(reply: ResponseTemplate) -> Self {
        let (capable, efficient, service) = (
            MockServer::start().await,
            MockServer::start().await,
            MockServer::start().await,
        );
        for (server, model) in [
            (&capable, CAPABLE_UPSTREAM_MODEL),
            (&efficient, EFFICIENT_UPSTREAM_MODEL),
        ] {
            Mock::given(method("POST"))
                .respond_with(tier_reply(model))
                .mount(server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/v1/decisions"))
            .respond_with(reply)
            .mount(&service)
            .await;
        Self {
            capable,
            efficient,
            service,
        }
    }

    /// A capability classifier judged by `decide`; `decision` is the body of
    /// its `[decision]` table.
    pub(crate) async fn gateway(&self, key_env: &str, decision: &str) -> TestGateway {
        self.gateway_with(key_env, decision, |_| {}).await
    }

    pub(crate) async fn gateway_with(
        &self,
        key_env: &str,
        decision: &str,
        tweak: impl FnOnce(&mut Config),
    ) -> TestGateway {
        start_gateway(self.classifier_config(key_env, decision, tweak)).await
    }

    pub(crate) fn classifier_config(
        &self,
        key_env: &str,
        decision: &str,
        tweak: impl FnOnce(&mut Config),
    ) -> Config {
        let router = format!(
            r#"
type = "llm_classifier"
mode = "capability"
classifier_target = "decide"
strong_target = "capable-alias"
weak_target = "efficient-alias"
judge_timeout_ms = 2000
[decision]
{decision}
"#
        );
        self.config(&router, &[], key_env, tweak)
    }

    /// Any `[models.router]`, on these tiers and with `decide` registered.
    pub(crate) fn config(
        &self,
        router: &str,
        judges: &[Judge],
        key_env: &str,
        tweak: impl FnOnce(&mut Config),
    ) -> Config {
        let endpoint = format!("{}/v1/decisions", self.service.uri());
        lane_config_with(
            &self.capable,
            &self.efficient,
            judges,
            Entry::Router(router),
            |config| {
                config.decision_models.insert(
                    "decide".to_string(),
                    DecisionModelConfig {
                        endpoint,
                        api_key_env: key_env.to_string(),
                        model: "vendor/decide".to_string(),
                    },
                );
                tweak(config);
            },
        )
    }

    pub(crate) async fn calls(&self) -> usize {
        self.service.received_requests().await.unwrap().len()
    }
}

pub(crate) fn answer(route: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "dec_1",
        "model": "vendor/decide",
        "answers": {"route": route},
        "usage": {"input_tokens": 40, "output_tokens": 1},
    }))
}

pub(crate) fn choice(selected: &str, probabilities: Value) -> Value {
    json!({"type": "choice", "choice": selected, "probabilities": probabilities, "confidence": 0.9})
}

/// One turn that also carries credentials of the caller's own.
pub(crate) async fn turn(gateway: &TestGateway) -> reqwest::Response {
    turn_of(gateway, user_turn()).await
}

pub(crate) async fn turn_of(gateway: &TestGateway, messages: Value) -> reqwest::Response {
    post_with(
        gateway,
        messages,
        &[
            ("x-claude-code-session-id", SESSION),
            ("authorization", "Bearer caller-oauth"),
            ("x-api-key", "caller-key"),
        ],
    )
    .await
}

pub(crate) fn assert_routed(
    response: &reqwest::Response,
    tier: &str,
    expected_source: &str,
    case: &str,
) {
    assert_eq!(response.status(), StatusCode::OK, "{case}");
    assert_eq!(response.headers()["x-gateway-routed-model"], tier, "{case}");
    assert_eq!(source(response), expected_source, "{case}");
}

/// AC-001 to AC-004. The service always selects the efficient choice, so only
/// the capable probability can make a turn capable.
#[tokio::test]
async fn the_capable_probability_against_the_cutoff_picks_the_tier() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);

    for (cutoff, probability, tier) in [
        ("cutoff = 0.7", 0.71, "capable-alias"),
        ("cutoff = 0.7", 0.7, "efficient-alias"),
        ("", 0.8, "capable-alias"),
        ("", 0.6, "efficient-alias"),
    ] {
        let deployment = Deployment::new(answer(choice(
            "efficient",
            json!({"capable": probability, "efficient": 1.0 - probability}),
        )))
        .await;
        let gateway = deployment.gateway(KEY_ENV, cutoff).await;

        let response = turn(&gateway).await;

        let case = format!("{cutoff:?} probability={probability}");
        assert_routed(&response, tier, "llm-classifier", &case);
        assert_eq!(deployment.calls().await, 1, "{case}");
    }
}

#[tokio::test]
async fn the_service_receives_the_question_and_only_its_own_key() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let deployment = Deployment::new(answer(choice("capable", json!({"capable": 0.9})))).await;
    let gateway = deployment.gateway(KEY_ENV, "").await;

    turn(&gateway).await;

    let body = only_request_body(&deployment.service).await;
    assert_eq!(body["model"], "vendor/decide");
    assert!(body["state"].to_string().contains("add a --json flag"));
    let question = &body["questions"]["route"];
    assert_eq!(question["type"], "choice");
    assert!(question["instructions"].is_string(), "{question}");
    let criteria = question["criteria"].as_object().unwrap();
    assert_eq!(criteria.len(), 2, "{question}");
    assert!(criteria["capable"].is_string() && criteria["efficient"].is_string());

    let request = &deployment.service.received_requests().await.unwrap()[0];
    let mut names: Vec<&str> = request.headers.keys().map(|name| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "accept",
            "authorization",
            "content-length",
            "content-type",
            "host"
        ]
    );
    assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
    let sent = String::from_utf8_lossy(&request.body);
    let caller_values = ["caller-oauth", "caller-key", CLIENT_TOKEN];
    for (index, value) in caller_values.into_iter().enumerate() {
        assert!(!sent.contains(value), "caller value {index} was sent");
    }
}

#[tokio::test]
async fn the_service_receives_inline_system_messages_and_whole_tool_pairs() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let tool = |id: &str| {
        [
            json!({"role": "assistant", "content": [
                {"type": "tool_use", "id": id, "name": "Read", "input": {}}]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": "ok"}]}),
        ]
    };
    let mut history = vec![
        json!({"role": "user", "content": "opening task"}),
        json!({"role": "system", "content": "inline hook output"}),
    ];
    history.extend(tool("first"));
    history.extend(tool("second"));

    // The capability classifier with a window of 3, then with the default.
    for (window, after_task) in [("recent_turn_window = 3", 4), ("", 5)] {
        let deployment = Deployment::new(answer(choice("capable", json!({"capable": 0.9})))).await;
        let router = format!(
            "type = \"llm_classifier\"\nmode = \"capability\"\nclassifier_target = \"decide\"\n\
             strong_target = \"capable-alias\"\nweak_target = \"efficient-alias\"\n{window}\n"
        );
        let sent = sent_for(&deployment, &router, &history).await;

        assert_eq!(sent.matches("opening task").count(), 1, "{sent}");
        assert!(!sent.contains("top-level prompt"), "{sent}");
        assert_eq!(
            sent.contains("inline hook output"),
            after_task == 5,
            "{sent}"
        );
        let body = only_request_body(&deployment.service).await;
        let messages = body["state"].as_array().unwrap();
        assert_eq!(messages.len(), 1 + after_task, "{window}: {sent}");
    }

    // A composite consults its judge only when a user turn opens.
    history.push(json!({"role": "assistant", "content": "done"}));
    history.push(json!({"role": "user", "content": "next task"}));
    let deployment = Deployment::new(answer(choice("capable", json!({"capable": 0.9})))).await;
    let sent = sent_for(&deployment, &composite(DECISION), &history).await;
    assert!(sent.contains("inline hook output"), "{sent}");
    assert!(!sent.contains("top-level prompt"), "{sent}");
}

/// What the decision service is sent for one turn that has a system prompt.
async fn sent_for(deployment: &Deployment, router: &str, messages: &[Value]) -> String {
    let gateway = start_gateway(deployment.config(router, &[], KEY_ENV, |_| {})).await;
    let body = json!({
        "model": ROUTER_ID, "max_tokens": 16,
        "system": "top-level prompt", "messages": messages,
    });
    let response = client()
        .post(format!("{}/v1/messages", gateway.base_url))
        .header("content-type", "application/json")
        .header("x-shunt-token", CLIENT_TOKEN)
        .header("x-claude-code-session-id", SESSION)
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    only_request_body(&deployment.service).await.to_string()
}

/// AC-007.
#[tokio::test]
async fn custom_choices_compare_the_probability_of_the_named_one() {
    if !can_bind_loopback() {
        return;
    }
    let mut vars = env().await;
    vars.set(KEY_ENV, KEY);
    let decision = r#"
apply_cutoff_to = "hard"
choices = [{ id = "easy", description = "simple work" }, { id = "hard", description = "deep work" }]
"#;

    for (hard, tier) in [(0.9, "capable-alias"), (0.1, "efficient-alias")] {
        let deployment = Deployment::new(answer(choice(
            "easy",
            json!({"easy": 1.0 - hard, "hard": hard}),
        )))
        .await;
        let gateway = deployment.gateway(KEY_ENV, decision).await;

        let response = turn(&gateway).await;

        assert_routed(&response, tier, "llm-classifier", tier);
        let body = only_request_body(&deployment.service).await;
        assert_eq!(
            body["questions"]["route"]["criteria"],
            json!({"easy": "simple work", "hard": "deep work"})
        );
    }
}

#[tokio::test]
async fn a_decision_model_is_not_listed_as_a_model() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let path = std::env::temp_dir().join(format!(
        "shunt-decision-models-list-{}.toml",
        std::process::id()
    ));
    std::fs::write(
        &path,
        r#"
[decision_models.decide]
endpoint = "https://decide.example/v1/decisions"
api_key_env = "DECISION_API_KEY"
model = "vendor/decide"

[[models]]
id = "claude-decided"
[models.router]
type = "llm_classifier"
mode = "capability"
classifier_target = "decide"
strong_target = "claude-opus-4-8"
weak_target = "claude-sonnet-4-6"
"#,
    )
    .unwrap();
    let config = Config::load(Some(&path));
    std::fs::remove_file(&path).unwrap();
    let gateway = start_gateway(config.expect("the decision judge config loads")).await;

    let response = client()
        .get(format!("{}/v1/models", gateway.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let list: Value = response.json().await.unwrap();
    let ids: Vec<&str> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|model| model["id"].as_str())
        .collect();
    assert!(ids.contains(&"claude-decided"), "{ids:?}");
    assert!(
        !ids.iter()
            .any(|id| id.contains("decide") && *id != "claude-decided"),
        "{ids:?}"
    );
}
