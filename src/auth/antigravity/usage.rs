//! Antigravity pool quota client: Google's Code Assist `retrieveUserQuotaSummary` RPC.
//!
//! Antigravity presents two shared model-family quota pools: Gemini models and
//! Claude/GPT models. The summary RPC reports the provider-native windows for
//! those pools (currently 5-hour and weekly buckets) with independent remaining
//! fractions and reset times. This module flattens those grouped buckets into
//! the dashboard's existing `QuotaBucketSnapshot` shape without pretending that
//! every catalog model owns an independent quota.
//!
//! Some account tiers get a summary with no Gemini group. For those, the
//! Gemini pool is read from the per-model `quotaInfo` of
//! `fetchAvailableModels` and shown as one window-less `Gemini Models` bucket.
//!
//! The endpoint is private/undocumented. Keep this display-only: unlike Claude
//! and Codex, Antigravity has no reactive quota headers that can be reconciled
//! into the pool's generic 5h/7d selection state.

use anyhow::Context;
use serde::Deserialize;

use crate::accounts::QuotaBucketSnapshot;

/// The Gemini pool read from per-model catalog quota, which names no window.
const GEMINI_LABEL: &str = "Gemini Models";
const GEMINI_5H_LABEL: &str = "Gemini Models · 5h";
const GEMINI_WEEKLY_LABEL: &str = "Gemini Models · weekly";
const OTHER_5H_LABEL: &str = "Claude + GPT Models · 5h";
const OTHER_WEEKLY_LABEL: &str = "Claude + GPT Models · weekly";

#[derive(Debug, Deserialize)]
struct QuotaSummaryResponse {
    #[serde(default)]
    groups: Vec<QuotaSummaryGroup>,
}

#[derive(Debug, Deserialize)]
struct QuotaSummaryGroup {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(default)]
    buckets: Vec<QuotaSummaryBucket>,
}

#[derive(Debug, Deserialize)]
struct QuotaSummaryBucket {
    #[serde(rename = "bucketId")]
    bucket_id: Option<String>,
    window: Option<String>,
    #[serde(rename = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "resetTime")]
    reset_time: Option<String>,
}

/// Fetch one Antigravity account's grouped model-family quota windows.
///
/// Production `cloudcode-pa.googleapis.com` configurations are normalized
/// through the same daily-host resolver used by Antigravity inference/catalog
/// traffic. Loopback/custom hosts remain untouched so tests and operator
/// proxies keep working.
pub async fn fetch_usage(
    client: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    project_id: &str,
) -> anyhow::Result<Vec<QuotaBucketSnapshot>> {
    let text = post_control_plane(
        client,
        &quota_summary_url(base_url),
        access_token,
        project_id,
        "quota-summary",
    )
    .await?;
    let summary: QuotaSummaryResponse = serde_json::from_str(&text)
        .map_err(|error| anyhow::anyhow!("invalid quota-summary response: {error}"))?;
    let mut buckets = parse_usage(summary)?;

    // Some account tiers get a summary with no Gemini group at all, although
    // the Gemini models do consume a shared quota (issue #920). The model
    // catalog still carries that quota per model, so read it from there. The
    // fallback is best-effort: its failure keeps the summary windows.
    if !buckets.iter().any(|bucket| is_gemini_label(&bucket.label)) {
        match fetch_model_gemini_bucket(client, base_url, access_token, project_id).await {
            Ok(Some(bucket)) => {
                buckets.push(bucket);
                sort_buckets(&mut buckets);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "antigravity model-quota fallback failed; keeping summary windows");
            }
        }
    }
    Ok(buckets)
}

/// POST one Code Assist control-plane method and return the success body.
async fn post_control_plane(
    client: &reqwest::Client,
    url: &str,
    access_token: &str,
    project_id: &str,
    what: &str,
) -> anyhow::Result<String> {
    let response = client
        .post(url)
        .bearer_auth(access_token)
        .header("User-Agent", super::version::user_agent())
        .json(&serde_json::json!({ "project": project_id }))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?;
    let status = response.status();
    let text = response
        .text()
        .await
        .with_context(|| format!("Antigravity {what} response body read failed"))?;
    if !status.is_success() {
        let detail: String = text.chars().take(200).collect();
        anyhow::bail!("{what} request failed ({status}): {detail}");
    }
    Ok(text)
}

fn quota_summary_url(base_url: &str) -> String {
    control_plane_url(base_url, "retrieveUserQuotaSummary")
}

fn available_models_url(base_url: &str) -> String {
    control_plane_url(base_url, "fetchAvailableModels")
}

fn control_plane_url(base_url: &str, method: &str) -> String {
    let base = super::auth::inference_base_url(base_url);
    format!(
        "{}/{API_VERSION}:{method}",
        base.trim_end_matches('/'),
        API_VERSION = super::auth::API_VERSION,
    )
}

#[derive(Debug, Deserialize)]
struct AvailableModelsResponse {
    #[serde(default)]
    models: std::collections::HashMap<String, AvailableModel>,
}

#[derive(Debug, Deserialize)]
struct AvailableModel {
    #[serde(rename = "quotaInfo")]
    quota_info: Option<ModelQuotaInfo>,
}

#[derive(Debug, Deserialize)]
struct ModelQuotaInfo {
    #[serde(rename = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "resetTime")]
    reset_time: Option<String>,
}

async fn fetch_model_gemini_bucket(
    client: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    project_id: &str,
) -> anyhow::Result<Option<QuotaBucketSnapshot>> {
    let text = post_control_plane(
        client,
        &available_models_url(base_url),
        access_token,
        project_id,
        "available-models",
    )
    .await?;
    let catalog: AvailableModelsResponse = serde_json::from_str(&text)
        .map_err(|error| anyhow::anyhow!("invalid available-models response: {error}"))?;
    Ok(gemini_bucket_from_models(catalog))
}

/// Derive one Gemini window from the per-model `quotaInfo` of the catalog.
///
/// The Gemini models share one pool, so each of them reports the same
/// fraction. The lowest fraction is used so that a partial disagreement never
/// overstates the remaining quota. Only `gemini-*` models with a `resetTime`
/// count: the `tab_*` completion models report a fraction with no reset and
/// are not part of the metered pool. The JSON omits a zero fraction (proto3
/// default), so a model with a `resetTime` and no fraction is exhausted. The
/// data does not name its window, so the label has no `5h` or `weekly` suffix.
fn gemini_bucket_from_models(catalog: AvailableModelsResponse) -> Option<QuotaBucketSnapshot> {
    catalog
        .models
        .into_iter()
        .filter(|(id, _)| id.starts_with("gemini-"))
        .filter_map(|(_, model)| {
            let quota = model.quota_info?;
            let reset_time = quota.reset_time?;
            Some((quota.remaining_fraction.unwrap_or(0.0), reset_time))
        })
        .min_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
        })
        .map(|(remaining, reset_time)| QuotaBucketSnapshot {
            label: GEMINI_LABEL.to_string(),
            remaining: Some(remaining),
            reset_time: Some(reset_time),
        })
}

fn is_gemini_label(label: &str) -> bool {
    matches!(label, GEMINI_LABEL | GEMINI_5H_LABEL | GEMINI_WEEKLY_LABEL)
}

fn sort_buckets(buckets: &mut [QuotaBucketSnapshot]) {
    buckets.sort_by_key(|bucket| match bucket.label.as_str() {
        GEMINI_LABEL => 0,
        GEMINI_5H_LABEL => 1,
        GEMINI_WEEKLY_LABEL => 2,
        OTHER_5H_LABEL => 3,
        OTHER_WEEKLY_LABEL => 4,
        _ => 5,
    });
}

/// Flatten the two provider-native quota groups into at most four dashboard
/// windows. Unknown groups/windows are ignored rather than exposed as fake
/// independent quotas. A response with no numeric recognized bucket is rejected
/// so a malformed payload cannot replace the last good dashboard snapshot.
fn parse_usage(summary: QuotaSummaryResponse) -> anyhow::Result<Vec<QuotaBucketSnapshot>> {
    let mut out = Vec::new();

    for group in summary.groups {
        let group_name = group.display_name.as_deref().unwrap_or_default();
        for bucket in group.buckets {
            let Some(remaining) = bucket.remaining_fraction else {
                continue;
            };
            let Some(label) = canonical_label(
                group_name,
                bucket.bucket_id.as_deref(),
                bucket.window.as_deref(),
            ) else {
                continue;
            };
            if out
                .iter()
                .any(|existing: &QuotaBucketSnapshot| existing.label == label)
            {
                continue;
            }
            out.push(QuotaBucketSnapshot {
                label: label.to_string(),
                remaining: Some(remaining),
                reset_time: bucket.reset_time,
            });
        }
    }

    sort_buckets(&mut out);

    if out.is_empty() {
        anyhow::bail!("quota-summary response carries no usable grouped quota buckets");
    }
    Ok(out)
}

fn canonical_label(
    group_name: &str,
    bucket_id: Option<&str>,
    window: Option<&str>,
) -> Option<&'static str> {
    let bucket_id = bucket_id.unwrap_or_default().to_ascii_lowercase();
    match bucket_id.as_str() {
        "gemini-5h" => return Some(GEMINI_5H_LABEL),
        "gemini-weekly" => return Some(GEMINI_WEEKLY_LABEL),
        "3p-5h" => return Some(OTHER_5H_LABEL),
        "3p-weekly" => return Some(OTHER_WEEKLY_LABEL),
        _ => {}
    }

    // Fail-soft fallback for cosmetic upstream id changes: preserve the two
    // model-family groups and only accept the two windows Antigravity exposes.
    let group = group_name.to_ascii_lowercase();
    let is_gemini = group.contains("gemini");
    let is_other = group.contains("claude") || group.contains("gpt") || group.contains("3p");
    let window = window
        .unwrap_or_default()
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| !matches!(ch, ' ' | '-' | '_'))
        .collect::<String>();

    let is_5h = window == "5h" || window.contains("fivehour");
    let is_weekly = window == "weekly" || window.contains("week");

    match (is_gemini, is_other, is_5h, is_weekly) {
        (true, false, true, false) => Some(GEMINI_5H_LABEL),
        (true, false, false, true) => Some(GEMINI_WEEKLY_LABEL),
        (false, true, true, false) => Some(OTHER_5H_LABEL),
        (false, true, false, true) => Some(OTHER_WEEKLY_LABEL),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grouped_fixture() -> QuotaSummaryResponse {
        serde_json::from_value(serde_json::json!({
            "groups": [
                {
                    "displayName": "Gemini Models",
                    "buckets": [
                        {
                            "bucketId": "gemini-weekly",
                            "displayName": "Weekly Limit",
                            "window": "weekly",
                            "remainingFraction": 0.41,
                            "resetTime": "2026-09-30T12:00:00Z"
                        },
                        {
                            "bucketId": "gemini-5h",
                            "displayName": "Five Hour Limit",
                            "window": "5h",
                            "remainingFraction": 0.70,
                            "resetTime": "2026-09-24T22:00:00Z"
                        }
                    ]
                },
                {
                    "displayName": "Claude and GPT models",
                    "buckets": [
                        {
                            "bucketId": "3p-weekly",
                            "window": "weekly",
                            "remainingFraction": 0.63,
                            "resetTime": "2026-09-29T08:00:00Z"
                        },
                        {
                            "bucketId": "3p-5h",
                            "window": "5h",
                            "remainingFraction": 0.92,
                            "resetTime": "2026-09-24T23:00:00Z"
                        }
                    ]
                }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn parses_two_shared_model_pools_and_orders_their_windows() {
        let buckets = parse_usage(grouped_fixture()).expect("grouped summary parses");
        assert_eq!(buckets.len(), 4);
        assert_eq!(buckets[0].label, GEMINI_5H_LABEL);
        assert_eq!(buckets[0].remaining, Some(0.70));
        assert_eq!(buckets[1].label, GEMINI_WEEKLY_LABEL);
        assert_eq!(buckets[1].remaining, Some(0.41));
        assert_eq!(buckets[2].label, OTHER_5H_LABEL);
        assert_eq!(buckets[2].remaining, Some(0.92));
        assert_eq!(buckets[3].label, OTHER_WEEKLY_LABEL);
        assert_eq!(buckets[3].remaining, Some(0.63));
    }

    #[test]
    fn accepts_known_group_and_window_when_bucket_id_is_absent() {
        let summary: QuotaSummaryResponse = serde_json::from_value(serde_json::json!({
            "groups": [{
                "displayName": "Claude and GPT models",
                "buckets": [{
                    "window": "5h",
                    "remainingFraction": 0.5
                }]
            }]
        }))
        .unwrap();
        let buckets = parse_usage(summary).unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].label, OTHER_5H_LABEL);
    }

    #[test]
    fn rejects_summary_without_any_usable_bucket() {
        let summary: QuotaSummaryResponse = serde_json::from_value(serde_json::json!({
            "groups": [{
                "displayName": "Gemini Models",
                "buckets": [{
                    "bucketId": "gemini-5h",
                    "resetTime": "2026-09-24T22:00:00Z"
                }]
            }]
        }))
        .unwrap();
        assert!(parse_usage(summary).is_err());
    }

    #[test]
    fn quota_summary_url_uses_daily_host_for_production() {
        assert_eq!(
            quota_summary_url("https://cloudcode-pa.googleapis.com"),
            "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary"
        );
        assert_eq!(
            quota_summary_url("https://daily-cloudcode-pa.googleapis.com"),
            "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary"
        );
    }

    #[tokio::test]
    async fn fetch_usage_sends_hub_user_agent() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1internal:retrieveUserQuotaSummary"))
            .and(header("user-agent", super::super::version::user_agent()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "groups": [{
                    "displayName": "Gemini Models",
                    "buckets": [{
                        "bucketId": "gemini-5h",
                        "window": "5h",
                        "remainingFraction": 0.7
                    }]
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let buckets = fetch_usage(&reqwest::Client::new(), &server.uri(), "token", "project")
            .await
            .expect("quota-summary fetch succeeds");
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].label, GEMINI_5H_LABEL);
        assert_eq!(buckets[0].remaining, Some(0.7));
    }

    fn catalog_fixture() -> serde_json::Value {
        serde_json::json!({
            "models": {
                "gemini-3-flash": {
                    "quotaInfo": {"remainingFraction": 0.69, "resetTime": "2026-11-30T07:25:10Z"}
                },
                "gemini-4-hydrogen-sonar": {
                    "quotaInfo": {"remainingFraction": 0.69, "resetTime": "2026-11-30T07:25:10Z"}
                },
                "claude-opus-5-5-high": {
                    "quotaInfo": {"remainingFraction": 0.2, "resetTime": "2026-11-30T11:08:01Z"}
                },
                "tab_flash_lite_preview": {"quotaInfo": {"remainingFraction": 0.1}},
                "gemini-no-quota": {}
            }
        })
    }

    fn summary_without_gemini() -> serde_json::Value {
        serde_json::json!({
            "groups": [{
                "displayName": "Claude and GPT models",
                "buckets": [
                    {"bucketId": "3p-weekly", "window": "weekly", "remainingFraction": 1},
                    {"bucketId": "3p-5h", "window": "5h", "remainingFraction": 1}
                ]
            }]
        })
    }

    #[test]
    fn gemini_bucket_uses_only_metered_gemini_models() {
        let catalog: AvailableModelsResponse = serde_json::from_value(catalog_fixture()).unwrap();
        let bucket = gemini_bucket_from_models(catalog).expect("gemini models carry quota");
        assert_eq!(bucket.label, GEMINI_LABEL);
        assert_eq!(bucket.remaining, Some(0.69));
        assert_eq!(bucket.reset_time.as_deref(), Some("2026-11-30T07:25:10Z"));
    }

    #[test]
    fn gemini_bucket_takes_lowest_fraction_and_reads_omitted_zero() {
        let catalog: AvailableModelsResponse = serde_json::from_value(serde_json::json!({
            "models": {
                "gemini-3-flash": {
                    "quotaInfo": {"remainingFraction": 0.5, "resetTime": "2026-11-30T07:25:10Z"}
                },
                "gemini-3.1-flash-lite": {
                    "quotaInfo": {"resetTime": "2026-11-30T08:00:00Z"}
                }
            }
        }))
        .unwrap();
        let bucket = gemini_bucket_from_models(catalog).unwrap();
        assert_eq!(bucket.remaining, Some(0.0));
        assert_eq!(bucket.reset_time.as_deref(), Some("2026-11-30T08:00:00Z"));
    }

    #[test]
    fn gemini_bucket_is_none_without_metered_gemini_model() {
        let catalog: AvailableModelsResponse = serde_json::from_value(serde_json::json!({
            "models": {
                "claude-opus-5-5-high": {
                    "quotaInfo": {"remainingFraction": 1, "resetTime": "2026-11-30T11:08:01Z"}
                },
                "gemini-3-flash": {"quotaInfo": {"remainingFraction": 1}}
            }
        }))
        .unwrap();
        assert!(gemini_bucket_from_models(catalog).is_none());
    }

    #[tokio::test]
    async fn fetch_usage_fills_missing_gemini_group_from_model_catalog() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1internal:retrieveUserQuotaSummary"))
            .respond_with(ResponseTemplate::new(200).set_body_json(summary_without_gemini()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1internal:fetchAvailableModels"))
            .and(header("user-agent", super::super::version::user_agent()))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog_fixture()))
            .expect(1)
            .mount(&server)
            .await;

        let buckets = fetch_usage(&reqwest::Client::new(), &server.uri(), "token", "project")
            .await
            .expect("summary plus fallback succeeds");
        let labels: Vec<_> = buckets.iter().map(|bucket| bucket.label.as_str()).collect();
        assert_eq!(labels, [GEMINI_LABEL, OTHER_5H_LABEL, OTHER_WEEKLY_LABEL]);
        assert_eq!(buckets[0].remaining, Some(0.69));
    }

    #[tokio::test]
    async fn fetch_usage_skips_model_catalog_when_summary_has_gemini() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1internal:retrieveUserQuotaSummary"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "groups": [{
                    "displayName": "Gemini Models",
                    "buckets": [{"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.7}]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1internal:fetchAvailableModels"))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog_fixture()))
            .expect(0)
            .mount(&server)
            .await;

        let buckets = fetch_usage(&reqwest::Client::new(), &server.uri(), "token", "project")
            .await
            .unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].label, GEMINI_5H_LABEL);
    }

    #[tokio::test]
    async fn fetch_usage_keeps_summary_windows_when_fallback_fails() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1internal:retrieveUserQuotaSummary"))
            .respond_with(ResponseTemplate::new(200).set_body_json(summary_without_gemini()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1internal:fetchAvailableModels"))
            .respond_with(ResponseTemplate::new(500).set_body_string("INTERNAL"))
            .expect(1)
            .mount(&server)
            .await;

        let buckets = fetch_usage(&reqwest::Client::new(), &server.uri(), "token", "project")
            .await
            .expect("a fallback failure keeps the summary windows");
        let labels: Vec<_> = buckets.iter().map(|bucket| bucket.label.as_str()).collect();
        assert_eq!(labels, [OTHER_5H_LABEL, OTHER_WEEKLY_LABEL]);
    }

    #[tokio::test]
    async fn fetch_usage_errors_on_non_success() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string("PERMISSION_DENIED"))
            .mount(&server)
            .await;

        let error = fetch_usage(&reqwest::Client::new(), &server.uri(), "token", "project")
            .await
            .expect_err("a 403 must surface as an error");
        assert!(error.to_string().contains("403"), "got: {error}");
    }
}
