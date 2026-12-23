//! A `[decision_models.<name>]` judge, seen from outside the gateway.

use reqwest::StatusCode;
use serde_json::Value;
use shunt::config::Config;

use crate::judge_harness::{can_bind_loopback, client, env, start_gateway};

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
