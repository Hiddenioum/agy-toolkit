use super::oauth::{self, AuthError};
use super::proto::email_key;
use super::{
    discover_accounts, is_false, load_cache, mark_session_expired, write_cache, AccountSource,
    ERROR_COOLDOWN, QUOTA_COOLDOWN,
};
use crate::net;
use reqwest::blocking::Client;
use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CLOUDCODE_HOST: &str = "https://daily-cloudcode-pa.googleapis.com";
const AGE_VERIFICATION_URL: &str = "https://myaccount.google.com/age-verification";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerificationInfo {
    pub message: String,
    pub url: String,
    pub label: Option<String>,
    pub learn_more_url: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct ProfileQuota {
    pub email: String,
    pub plan: Option<String>,
    pub description: Option<String>,
    pub groups: Vec<QuotaGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationInfo>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub session_expired: bool,
}

#[derive(Clone, Serialize)]
pub struct QuotaGroup {
    pub display_name: String,
    pub description: Option<String>,
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Serialize)]
pub struct QuotaBucket {
    pub bucket_id: Option<String>,
    pub display_name: String,
    pub description: Option<String>,
    pub window: Option<String>,
    pub remaining_fraction: Option<f64>,
    pub remaining_amount: Option<String>,
    pub reset_time: Option<String>,
    pub disabled: bool,
}

struct CachedQuota {
    fetched_at: Instant,
    result: Result<ProfileQuota, String>,
}

#[derive(Debug)]
enum CloudCodeError {
    Verification(VerificationInfo),
    SessionExpired(String),
    Message(String),
}

struct LoadCodeAssistInfo {
    project_id: Option<String>,
    plan: Option<String>,
    verification: Option<VerificationInfo>,
}

static QUOTA_CACHE: OnceLock<Mutex<HashMap<String, CachedQuota>>> = OnceLock::new();
static QUOTA_REQUEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn quota_cache() -> &'static Mutex<HashMap<String, CachedQuota>> {
    QUOTA_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn quota_request_lock() -> &'static Mutex<()> {
    QUOTA_REQUEST_LOCK.get_or_init(|| Mutex::new(()))
}

pub(super) fn clear_cached_quota(email: &str) {
    if let Ok(mut guard) = quota_cache().lock() {
        guard.remove(email);
    }
}

fn cache_quota_result(email: &str, result: Result<ProfileQuota, String>) {
    if let Ok(mut guard) = quota_cache().lock() {
        guard.insert(
            email.to_owned(),
            CachedQuota {
                fetched_at: Instant::now(),
                result,
            },
        );
    }
}

pub fn fetch_quota(
    cache_dir: &Path,
    data_dir: &Path,
    email: &str,
    force: bool,
) -> Result<ProfileQuota, String> {
    let normalized = email_key(email).ok_or("Invalid account email")?;

    if let Ok(guard) = quota_cache().lock() {
        if let Some(cached) = guard.get(&normalized) {
            match &cached.result {
                Ok(quota) => {
                    let min_age = if force {
                        Duration::from_secs(5)
                    } else if quota.verification.is_some() || quota.session_expired {
                        ERROR_COOLDOWN
                    } else {
                        QUOTA_COOLDOWN
                    };
                    if cached.fetched_at.elapsed() < min_age {
                        return Ok(quota.clone());
                    }
                }
                Err(error) => {
                    if !force && cached.fetched_at.elapsed() < ERROR_COOLDOWN {
                        return Err(error.clone());
                    }
                }
            }
        }
    }

    let _serial = quota_request_lock()
        .lock()
        .map_err(|_| "Quota request lock poisoned")?;

    let (_, accounts, _) = discover_accounts(data_dir);
    let source = accounts
        .get(&normalized)
        .ok_or("Account not found in local Antigravity storage")?;

    let client = net::http_client()?;
    let lca = match fetch_load_code_assist(&client, source) {
        Ok(info) => {
            mark_session_expired(&normalized, false);
            info
        }
        Err(CloudCodeError::Verification(info)) => {
            mark_session_expired(&normalized, false);
            let result = ProfileQuota {
                email: normalized.clone(),
                plan: source.plan.clone(),
                description: None,
                groups: Vec::new(),
                verification: Some(info),
                session_expired: false,
            };
            cache_quota_result(&normalized, Ok(result.clone()));
            return Ok(result);
        }
        Err(CloudCodeError::SessionExpired(msg)) => {
            mark_session_expired(&normalized, true);
            let result = ProfileQuota {
                email: normalized.clone(),
                plan: source.plan.clone(),
                description: Some(msg),
                groups: Vec::new(),
                verification: None,
                session_expired: true,
            };
            cache_quota_result(&normalized, Ok(result.clone()));
            return Ok(result);
        }
        Err(CloudCodeError::Message(error)) => {
            cache_quota_result(&normalized, Err(error.clone()));
            return Err(error);
        }
    };
    let plan = lca.plan.clone().or_else(|| source.plan.clone());

    if let Some(plan_name) = &plan {
        let mut cache = load_cache(cache_dir);
        cache.entry(normalized.clone()).or_default().plan = Some(plan_name.clone());
        let identities = cache.iter().collect::<BTreeMap<_, _>>();
        let _ = write_cache(cache_dir, &identities);
    }

    let mut body = serde_json::Map::new();
    if let Some(project) = &lca.project_id {
        body.insert("project".into(), Value::String(project.clone()));
    }

    let raw = match post_cloudcode(
        &client,
        source,
        "/v1internal:retrieveUserQuotaSummary",
        &Value::Object(body),
    ) {
        Ok(data) => data,
        Err(CloudCodeError::Verification(mut info)) => {
            if info.url.is_empty() {
                if let Some(fallback) = lca.verification.as_ref() {
                    info.url = fallback.url.clone();
                    if info.learn_more_url.is_none() {
                        info.learn_more_url = fallback.learn_more_url.clone();
                    }
                    if info.label.is_none() {
                        info.label = fallback.label.clone();
                    }
                }
            }
            let result = ProfileQuota {
                email: normalized.clone(),
                plan,
                description: None,
                groups: Vec::new(),
                verification: Some(info),
                session_expired: false,
            };
            cache_quota_result(&normalized, Ok(result.clone()));
            return Ok(result);
        }
        Err(CloudCodeError::SessionExpired(msg)) => {
            mark_session_expired(&normalized, true);
            let result = ProfileQuota {
                email: normalized.clone(),
                plan,
                description: Some(msg),
                groups: Vec::new(),
                verification: None,
                session_expired: true,
            };
            cache_quota_result(&normalized, Ok(result.clone()));
            return Ok(result);
        }
        Err(CloudCodeError::Message(error)) => {
            cache_quota_result(&normalized, Err(error.clone()));
            return Err(error);
        }
    };

    let description = raw
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    let mut groups = Vec::new();
    if let Some(items) = raw.get("groups").and_then(Value::as_array) {
        for item in items {
            let display_name = item
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("Model Quota")
                .trim()
                .to_owned();
            let group_desc = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let buckets = item
                .get("buckets")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().map(parse_bucket).collect())
                .unwrap_or_default();
            groups.push(QuotaGroup {
                display_name,
                description: group_desc,
                buckets,
            });
        }
    } else if let Some(raw_buckets) = raw.get("buckets").and_then(Value::as_array) {
        groups.push(QuotaGroup {
            display_name: "Model Quota".into(),
            description: None,
            buckets: raw_buckets.iter().map(parse_bucket).collect(),
        });
    }

    let result = ProfileQuota {
        email: normalized.clone(),
        plan,
        description,
        groups,
        verification: None,
        session_expired: false,
    };

    cache_quota_result(&normalized, Ok(result.clone()));
    Ok(result)
}

fn parse_bucket(bucket: &Value) -> QuotaBucket {
    let bucket_id = bucket
        .get("bucketId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let window = bucket
        .get("window")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let display_name = bucket
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| window.clone())
        .unwrap_or_else(|| "Quota".into());
    let description = bucket
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let remaining_fraction = bucket.get("remainingFraction").and_then(Value::as_f64);
    let remaining_amount = bucket
        .get("remainingAmount")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reset_time = bucket
        .get("resetTime")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let disabled = bucket
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    QuotaBucket {
        bucket_id,
        display_name,
        description,
        window,
        remaining_fraction,
        remaining_amount,
        reset_time,
        disabled,
    }
}

fn fetch_load_code_assist(
    client: &Client,
    source: &AccountSource,
) -> Result<LoadCodeAssistInfo, CloudCodeError> {
    if let Ok(guard) = oauth::sessions().lock() {
        if let Some(session) = guard.get(&source.email) {
            if session.expires_at > Instant::now() + Duration::from_secs(60)
                && session.project_id.is_some()
            {
                return Ok(LoadCodeAssistInfo {
                    project_id: session.project_id.clone(),
                    plan: session.plan.clone(),
                    verification: None,
                });
            }
        }
    }

    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "WINDOWS_AMD64",
        ("windows", "aarch64") => "WINDOWS_ARM64",
        ("linux", "aarch64") => "LINUX_ARM64",
        _ => "LINUX_AMD64",
    };
    let payload = json!({
        "metadata": {
            "ideType": "ANTIGRAVITY",
            "ideVersion": oauth::installed_antigravity_version(),
            "platform": platform,
            "pluginType": "GEMINI"
        }
    });

    let body = post_cloudcode(client, source, "/v1internal:loadCodeAssist", &payload)?;
    let project_id = body
        .get("cloudaicompanionProject")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let has_active_tier = body.get("paidTier").is_some_and(|v| !v.is_null())
        || body.get("currentTier").is_some_and(|v| !v.is_null());
    let plan = body
        .pointer("/paidTier/name")
        .and_then(Value::as_str)
        .or_else(|| body.pointer("/currentTier/name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let verification = extract_verification_from_lca(&body);

    if !has_active_tier && project_id.is_none() {
        if let Some(ver) = verification {
            return Err(CloudCodeError::Verification(ver));
        }
        if let Some(blocking_msg) = extract_blocking_ineligible_reason(&body) {
            return Err(CloudCodeError::Message(blocking_msg));
        }
    }

    if let Ok(mut guard) = oauth::sessions().lock() {
        if let Some(session) = guard.get_mut(&source.email) {
            session.project_id = project_id.clone();
            if plan.is_some() {
                session.plan = plan.clone();
            }
        }
    }

    Ok(LoadCodeAssistInfo {
        project_id,
        plan,
        verification,
    })
}

fn map_auth_to_cloudcode(error: AuthError) -> CloudCodeError {
    match error {
        AuthError::SessionExpired(msg) => CloudCodeError::SessionExpired(msg),
        other => CloudCodeError::Message(other.message().to_owned()),
    }
}

fn post_cloudcode(
    client: &Client,
    source: &AccountSource,
    path: &str,
    payload: &Value,
) -> Result<Value, CloudCodeError> {
    let mut token = oauth::obtain_access_token(
        client,
        &source.email,
        source.access_token.as_deref(),
        source.refresh_token.as_deref(),
        false,
    )
    .map_err(map_auth_to_cloudcode)?;
    let url = format!("{CLOUDCODE_HOST}{path}");

    for attempt in 0..2 {
        let response = client
            .post(&url)
            .bearer_auth(&token)
            .header("User-Agent", oauth::antigravity_user_agent())
            .json(payload)
            .send()
            .map_err(|error| map_auth_to_cloudcode(oauth::classify_reqwest_error(&error)))?;

        if response.status() == StatusCode::UNAUTHORIZED && attempt == 0 {
            token = oauth::obtain_access_token(
                client,
                &source.email,
                source.access_token.as_deref(),
                source.refresh_token.as_deref(),
                true,
            )
            .map_err(map_auth_to_cloudcode)?;
            continue;
        }

        if response.status().is_success() {
            return response
                .json::<Value>()
                .map_err(|error| CloudCodeError::Message(format!("Invalid JSON response: {error}")));
        }

        let status = response.status();
        let detail = response.text().unwrap_or_default();
        return Err(parse_cloudcode_error(status, &detail));
    }

    Err(CloudCodeError::SessionExpired(
        "Sign in to this account again in Antigravity.".into(),
    ))
}

fn allowed_verification_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    crate::installs::is_allowed_google_url(trimmed).then(|| trimmed.to_owned())
}

fn humanize_ineligible_reason(code: &str, server_message: Option<&str>) -> Option<String> {
    let clean_msg = server_message.map(str::trim).filter(|s| !s.is_empty());
    match code {
        "UNSUPPORTED_LOCATION" | "UNKNOWN_LOCATION" | "LOCATION_NOT_ELIGIBLE" | "REGION_NOT_SUPPORTED" => {
            Some(oauth::region_blocked_message())
        }
        "RESTRICTED_NETWORK" => Some(oauth::restricted_network_message()),
        "DASHER_USER" | "RESTRICTED_DASHER_USER" | "BYOID_USER" | "NON_USER_ACCOUNT" => Some(
            clean_msg
                .unwrap_or("This organization account is restricted by administrator policy.")
                .to_owned(),
        ),
        "INELIGIBLE_ACCOUNT" => Some(
            clean_msg
                .unwrap_or("This account is not eligible for Antigravity.")
                .to_owned(),
        ),
        "GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT" | "UNSUPPORTED_CLIENT" => Some(
            "Antigravity is outdated. Update your installation and try again.".into(),
        ),
        _ => None,
    }
}

fn extract_blocking_ineligible_reason(body: &Value) -> Option<String> {
    let tiers = body.get("ineligibleTiers")?.as_array()?;
    for tier in tiers {
        let Some(code) = tier.get("reasonCode").and_then(Value::as_str) else {
            continue;
        };
        let msg = tier.get("reasonMessage").and_then(Value::as_str);
        if let Some(human) = humanize_ineligible_reason(code, msg) {
            return Some(human);
        }
    }
    None
}

fn extract_verification_from_lca(body: &Value) -> Option<VerificationInfo> {
    let tiers = body.get("ineligibleTiers").and_then(Value::as_array)?;
    for tier in tiers {
        let code = tier.get("reasonCode").and_then(Value::as_str).unwrap_or_default();
        if code != "VALIDATION_REQUIRED" && code != "RESTRICTED_AGE" {
            continue;
        }
        let url = match allowed_verification_url(tier.get("validationUrl").and_then(Value::as_str)) {
            Some(valid) => valid,
            None if code == "RESTRICTED_AGE" => AGE_VERIFICATION_URL.to_owned(),
            None => continue,
        };
        let fallback_msg = if code == "RESTRICTED_AGE" {
            "This Google account does not meet Antigravity's age requirements."
        } else {
            "Verify your account to continue."
        };
        let message = tier
            .get("validationErrorMessage")
            .or_else(|| tier.get("reasonMessage"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_msg)
            .to_owned();
        let label = tier
            .get("validationUrlLinkText")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let learn_more_url = allowed_verification_url(
            tier.get("validationLearnMoreUrl").and_then(Value::as_str),
        );
        return Some(VerificationInfo {
            message,
            url,
            label,
            learn_more_url,
        });
    }
    None
}

fn parse_cloudcode_error(status: StatusCode, body: &str) -> CloudCodeError {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return CloudCodeError::Message(oauth::RATE_LIMITED_MSG.into());
    }
    if status.is_server_error() {
        return CloudCodeError::Message(format!(
            "Google service is temporarily unavailable (HTTP {status}). Try again later."
        ));
    }
    if oauth::looks_like_google_html_block(status, body) {
        return CloudCodeError::Message(oauth::forbidden_access_message());
    }
    if status == StatusCode::UNAUTHORIZED {
        return CloudCodeError::SessionExpired(
            "Sign in to this account again in Antigravity.".into(),
        );
    }

    if let Ok(json) = serde_json::from_str::<Value>(body) {
        let message = json.pointer("/error/message").and_then(Value::as_str);
        let status_code_str = json.pointer("/error/status").and_then(Value::as_str);

        if status_code_str == Some("RESOURCE_EXHAUSTED") {
            return CloudCodeError::Message(oauth::RATE_LIMITED_MSG.into());
        }
        if status_code_str == Some("UNAUTHENTICATED") {
            return CloudCodeError::SessionExpired(
                "Sign in to this account again in Antigravity.".into(),
            );
        }

        if let Some(details) = json.pointer("/error/details").and_then(Value::as_array) {
            for item in details {
                let Some(reason) = item.get("reason").and_then(Value::as_str) else {
                    continue;
                };
                if reason == "VALIDATION_REQUIRED" || reason == "RESTRICTED_AGE" {
                    let meta = item.get("metadata");
                    let url = allowed_verification_url(
                        meta.and_then(|m| m.get("validation_url").or_else(|| m.get("validationUrl")))
                            .and_then(Value::as_str),
                    )
                    .unwrap_or_else(|| {
                        if reason == "RESTRICTED_AGE" {
                            AGE_VERIFICATION_URL.to_owned()
                        } else {
                            String::new()
                        }
                    });
                    let label = meta
                        .and_then(|m| {
                            m.get("validation_url_link_text")
                                .or_else(|| m.get("validationUrlLinkText"))
                        })
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let learn_more_url = allowed_verification_url(
                        meta.and_then(|m| {
                            m.get("validation_learn_more_url")
                                .or_else(|| m.get("validationLearnMoreUrl"))
                        })
                        .and_then(Value::as_str),
                    );
                    let fallback_msg = if reason == "RESTRICTED_AGE" {
                        "This Google account does not meet Antigravity's age requirements."
                    } else {
                        "Verify your account to continue."
                    };
                    let text = message
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(fallback_msg)
                        .to_owned();
                    return CloudCodeError::Verification(VerificationInfo {
                        message: text,
                        url,
                        label,
                        learn_more_url,
                    });
                }
                if let Some(human) = humanize_ineligible_reason(reason, message) {
                    return CloudCodeError::Message(human);
                }
            }
            let reason = details
                .iter()
                .find_map(|item| item.get("reason").and_then(Value::as_str));
            if let Some(msg) = message {
                let lower = msg.to_ascii_lowercase();
                if status == StatusCode::FORBIDDEN
                    && (lower.contains("country")
                        || lower.contains("region")
                        || lower.contains("location not supported"))
                {
                    return CloudCodeError::Message(oauth::region_blocked_message());
                }
                if let Some(code) = reason {
                    return CloudCodeError::Message(format!("{msg} ({code})"));
                }
                return CloudCodeError::Message(format!("HTTP {status}: {msg}"));
            }
        } else if let Some(msg) = message {
            let lower = msg.to_ascii_lowercase();
            if status == StatusCode::FORBIDDEN
                && (lower.contains("country")
                    || lower.contains("region")
                    || lower.contains("location")
                    || lower.contains("caller does not have permission"))
            {
                return CloudCodeError::Message(oauth::region_blocked_message());
            }
            return CloudCodeError::Message(format!("HTTP {status}: {msg}"));
        }
    }

    if status == StatusCode::FORBIDDEN {
        return CloudCodeError::Message(oauth::forbidden_access_message());
    }

    let snippet: String = body.trim().chars().take(180).collect();
    CloudCodeError::Message(format!("Antigravity API returned HTTP {status}: {snippet}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_validation_required_and_filters_non_google_urls() {
        let payload = r#"{
            "error": {
                "code": 403,
                "message": "Verify your account to continue.",
                "details": [{
                    "reason": "VALIDATION_REQUIRED",
                    "metadata": {
                        "validation_url": "https://accounts.google.com/verify?token=abc",
                        "validation_url_link_text": "Verify Account",
                        "validation_learn_more_url": "https://evil.example.com/phish"
                    }
                }]
            }
        }"#;
        match parse_cloudcode_error(StatusCode::FORBIDDEN, payload) {
            CloudCodeError::Verification(info) => {
                assert_eq!(info.message, "Verify your account to continue.");
                assert_eq!(info.url, "https://accounts.google.com/verify?token=abc");
                assert_eq!(info.label.as_deref(), Some("Verify Account"));
                assert!(info.learn_more_url.is_none());
            }
            other => panic!("Expected Verification, got: {other:?}"),
        }
    }

    #[test]
    fn restricted_age_returns_verification_button_with_google_age_url() {
        let lca = serde_json::json!({
            "ineligibleTiers": [{
                "reasonCode": "RESTRICTED_AGE"
            }]
        });
        let ver = extract_verification_from_lca(&lca).expect("age verification");
        assert_eq!(ver.url, "https://myaccount.google.com/age-verification");
        assert!(ver.message.contains("age requirements"));

        let err_json = r#"{
            "error": {
                "code": 403,
                "message": "This Google account does not meet Antigravity's age requirements.",
                "details": [{"reason": "RESTRICTED_AGE"}]
            }
        }"#;
        match parse_cloudcode_error(StatusCode::FORBIDDEN, err_json) {
            CloudCodeError::Verification(info) => {
                assert_eq!(info.url, "https://myaccount.google.com/age-verification");
            }
            other => panic!("Expected age Verification, got: {other:?}"),
        }
    }

    #[test]
    fn distinguishes_region_blocks_proxy_mode_and_session_expiry() {
        let html_403 = "<!DOCTYPE html><html><title>Error 403 (Forbidden)!!1</title><p>Your client does not have permission to get URL</p></html>";
        let oauth_403 = oauth::parse_oauth_token_error(StatusCode::FORBIDDEN, html_403);
        assert!(matches!(oauth_403, AuthError::RegionBlocked(_)));
        assert!(!oauth_403.is_session_expired());

        let invalid_grant = r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#;
        let oauth_expired = oauth::parse_oauth_token_error(StatusCode::BAD_REQUEST, invalid_grant);
        assert!(oauth_expired.is_session_expired());

        assert_eq!(
            oauth::region_blocked_message_for(false),
            "Antigravity is not available in your current region."
        );
        assert!(oauth::region_blocked_message_for(true).contains("Change your proxy IP"));
        assert_eq!(
            oauth::restricted_network_message_for(false),
            "Access is restricted from your current network."
        );
        assert!(oauth::restricted_network_message_for(true).contains("Change your proxy IP"));
        assert!(!oauth::forbidden_access_message_for(false).contains("proxy"));
        assert!(oauth::forbidden_access_message_for(true).contains("Change your proxy IP"));
    }
}
