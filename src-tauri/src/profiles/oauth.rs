use crate::discovery::{self, Target};
use crate::net;
use reqwest::blocking::Client;
use reqwest::StatusCode;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthError {
    SessionExpired(String),
    RegionBlocked(String),
    Network(String),
    RateLimited(String),
    ClientOutdated(String),
    ServerUnavailable(String),
    Other(String),
}

impl AuthError {
    pub fn message(&self) -> &str {
        match self {
            Self::SessionExpired(msg)
            | Self::RegionBlocked(msg)
            | Self::Network(msg)
            | Self::RateLimited(msg)
            | Self::ClientOutdated(msg)
            | Self::ServerUnavailable(msg)
            | Self::Other(msg) => msg,
        }
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited(_))
    }

    pub fn is_session_expired(&self) -> bool {
        matches!(self, Self::SessionExpired(_))
    }
}

pub fn region_blocked_message_for(using_proxy: bool) -> String {
    if using_proxy {
        "You are using a proxy in an unsupported region. Change your proxy IP and try again.".into()
    } else {
        "Antigravity is not available in your current region.".into()
    }
}

pub fn restricted_network_message_for(using_proxy: bool) -> String {
    if using_proxy {
        "You are using a proxy whose IP is restricted by Google. Change your proxy IP and try again.".into()
    } else {
        "Access is restricted from your current network.".into()
    }
}

pub fn forbidden_access_message_for(using_proxy: bool) -> String {
    if using_proxy {
        "Access denied by Google while using a proxy (HTTP 403). Change your proxy IP and try again.".into()
    } else {
        "Access denied by Google from your current network or region (HTTP 403).".into()
    }
}

pub fn region_blocked_message() -> String {
    region_blocked_message_for(net::system_proxy_url().is_some())
}

pub fn restricted_network_message() -> String {
    restricted_network_message_for(net::system_proxy_url().is_some())
}

pub fn forbidden_access_message() -> String {
    forbidden_access_message_for(net::system_proxy_url().is_some())
}

pub fn classify_reqwest_error(error: &reqwest::Error) -> AuthError {
    if error.is_connect() {
        return AuthError::Network(
            "Unable to connect to Google servers. Check your network connection.".into(),
        );
    }
    if error.is_timeout() {
        return AuthError::Network("Request timed out. Check your network connection.".into());
    }
    AuthError::Network("Network error: unable to reach Google servers.".into())
}

pub fn looks_like_google_html_block(status: StatusCode, body: &str) -> bool {
    let trimmed = body.trim_start();
    (status == StatusCode::FORBIDDEN || status == StatusCode::BAD_REQUEST)
        && (trimmed.starts_with("<!DOCTYPE")
            || trimmed.starts_with("<html")
            || body.contains("Error 403 (Forbidden)")
            || body.contains("Your client does not have permission")
            || body.contains("We're sorry, but you do not have access"))
}

pub const RATE_LIMITED_MSG: &str =
    "Too many requests (HTTP 429). Please wait a moment and try again.";

pub fn parse_oauth_token_error(status: StatusCode, raw_body: &str) -> AuthError {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return AuthError::RateLimited(RATE_LIMITED_MSG.into());
    }
    if status.is_server_error() {
        return AuthError::ServerUnavailable(format!(
            "Google service is temporarily unavailable (HTTP {status}). Try again later."
        ));
    }
    if looks_like_google_html_block(status, raw_body) {
        return AuthError::RegionBlocked(forbidden_access_message());
    }

    if let Ok(json) = serde_json::from_str::<Value>(raw_body) {
        let err_code = json.get("error").and_then(Value::as_str).unwrap_or_default();
        let desc = json
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match err_code {
            "invalid_grant" if status == StatusCode::BAD_REQUEST => {
                return AuthError::SessionExpired(
                    "Sign in to this account again in Antigravity.".into(),
                );
            }
            "invalid_client" | "unauthorized_client" => {
                return AuthError::ClientOutdated(
                    "Antigravity is outdated. Update your installation and try again.".into(),
                );
            }
            "temporarily_unavailable" => {
                return AuthError::ServerUnavailable(
                    "Google service is temporarily unavailable. Try again later.".into(),
                );
            }
            "access_denied" => {
                let lower = desc.to_ascii_lowercase();
                if lower.contains("region") || lower.contains("country") || lower.contains("location") {
                    return AuthError::RegionBlocked(region_blocked_message());
                }
                return AuthError::Other(if desc.is_empty() {
                    "Google denied access for this request.".into()
                } else {
                    format!("Google access denied: {desc}")
                });
            }
            _ => {
                if status == StatusCode::FORBIDDEN {
                    return AuthError::RegionBlocked(forbidden_access_message());
                }
                if !desc.is_empty() {
                    return AuthError::Other(format!("OAuth error ({err_code}): {desc}"));
                }
            }
        }
    }

    if status == StatusCode::FORBIDDEN {
        return AuthError::RegionBlocked(forbidden_access_message());
    }

    AuthError::Other(format!("Google token refresh returned HTTP {status}"))
}

pub struct LiveSession {
    pub access_token: String,
    pub expires_at: Instant,
    pub project_id: Option<String>,
    pub plan: Option<String>,
}

static SESSIONS: OnceLock<Mutex<HashMap<String, LiveSession>>> = OnceLock::new();
static WORKING_OAUTH_CLIENT: OnceLock<(String, String)> = OnceLock::new();
static CANDIDATE_OAUTH_CLIENTS: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();
static CHANGELIST_CACHE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

pub fn sessions() -> &'static Mutex<HashMap<String, LiveSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn candidate_oauth_clients() -> Vec<(String, String)> {
    let lock = CANDIDATE_OAUTH_CLIENTS.get_or_init(|| Mutex::new(Vec::new()));
    let Ok(mut guard) = lock.lock() else {
        return extract_oauth_clients_from_installations();
    };
    if guard.is_empty() {
        *guard = extract_oauth_clients_from_installations();
    }
    guard.clone()
}

pub fn warm_oauth_clients() {
    let _ = candidate_oauth_clients();
}

pub fn installed_antigravity_version() -> String {
    let installs = discovery::scan();
    installs
        .iter()
        .find(|i| i.target == Target::App)
        .and_then(|i| i.version.as_deref())
        .or_else(|| {
            installs
                .iter()
                .find(|i| i.target == Target::Ide)
                .and_then(|i| i.version.as_deref())
        })
        .unwrap_or("2.35.2")
        .to_owned()
}

fn installed_changelist() -> Option<String> {
    let _ = candidate_oauth_clients();
    CHANGELIST_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

pub fn antigravity_user_agent() -> String {
    let _ = candidate_oauth_clients();
    let version = installed_antigravity_version();
    let os = if cfg!(windows) { "windows" } else { "linux" };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "amd64",
    };
    if let Some(cl) = installed_changelist() {
        format!("antigravity/{version} (aidev_client; os_type={os}; arch={arch}; cl={cl})")
    } else {
        format!("antigravity/{version} (aidev_client; os_type={os}; arch={arch})")
    }
}

pub fn obtain_access_token(
    client: &Client,
    email: &str,
    stored_access: Option<&str>,
    stored_refresh: Option<&str>,
    force_refresh: bool,
) -> Result<String, AuthError> {
    if !force_refresh {
        if let Ok(guard) = sessions().lock() {
            if let Some(session) = guard.get(email) {
                if session.expires_at > Instant::now() + Duration::from_secs(60) {
                    return Ok(session.access_token.clone());
                }
            }
        }
    }

    if let Some(refresh_token) = stored_refresh {
        let (access_token, expires_in) = refresh_oauth_token(client, refresh_token)?;
        let ttl = expires_in.saturating_sub(60).max(60);
        if let Ok(mut guard) = sessions().lock() {
            let existing_project = guard.get(email).and_then(|s| s.project_id.clone());
            let existing_plan = guard.get(email).and_then(|s| s.plan.clone());
            guard.insert(
                email.to_owned(),
                LiveSession {
                    access_token: access_token.clone(),
                    expires_at: Instant::now() + Duration::from_secs(ttl),
                    project_id: existing_project,
                    plan: existing_plan,
                },
            );
        }
        return Ok(access_token);
    }

    if !force_refresh {
        if let Some(token) = stored_access {
            return Ok(token.to_owned());
        }
    }

    Err(AuthError::SessionExpired(
        "Sign in to this account again in Antigravity.".into(),
    ))
}

fn refresh_oauth_token(client: &Client, refresh_token: &str) -> Result<(String, u64), AuthError> {
    if let Some((client_id, client_secret)) = WORKING_OAUTH_CLIENT.get() {
        match exchange_refresh_token(client, client_id, client_secret, refresh_token) {
            Ok(result) => return Ok(result),
            Err(AuthError::ClientOutdated(_)) => {}
            Err(other) => return Err(other),
        }
    }

    let candidates = candidate_oauth_clients();
    if candidates.is_empty() {
        return Err(AuthError::ClientOutdated(
            "Install Antigravity or Antigravity CLI to view usage.".into(),
        ));
    }

    let mut last_error = AuthError::Other("OAuth token refresh failed".into());
    for (client_id, client_secret) in &candidates {
        match exchange_refresh_token(client, client_id, client_secret, refresh_token) {
            Ok(result) => {
                let _ = WORKING_OAUTH_CLIENT.set((client_id.clone(), client_secret.clone()));
                return Ok(result);
            }
            Err(err @ AuthError::ClientOutdated(_)) => last_error = err,
            Err(fatal) => return Err(fatal),
        }
    }

    Err(last_error)
}

fn exchange_refresh_token(
    client: &Client,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<(String, u64), AuthError> {
    let response = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .map_err(|error| classify_reqwest_error(&error))?;

    let status = response.status();
    if !status.is_success() {
        let raw = response.text().unwrap_or_default();
        return Err(parse_oauth_token_error(status, &raw));
    }
    let body: Value = response
        .json()
        .map_err(|error| AuthError::Other(format!("Invalid token refresh response: {error}")))?;
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AuthError::Other("Token refresh response missing access_token".into()))?
        .to_owned();
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(3600);
    Ok((access_token, expires_in))
}

fn extract_oauth_clients_from_installations() -> Vec<(String, String)> {
    let mut binaries = Vec::new();
    for installation in discovery::scan() {
        let base = PathBuf::from(&installation.path);
        match installation.target {
            Target::App | Target::Ide => {
                for rel in [
                    "resources/bin/language_server",
                    "resources/bin/language_server.exe",
                    "resources/bin/language_server_windows_x64.exe",
                ] {
                    let candidate = base.join(rel);
                    let real = crate::patches::real_binary_path(&candidate);
                    if real.is_file() {
                        binaries.push(real);
                    }
                    if candidate.is_file() {
                        binaries.push(candidate);
                    }
                }
            }
            Target::Cli => {
                let real = crate::patches::real_binary_path(&base);
                if real.is_file() {
                    binaries.push(real);
                }
                if base.is_file() {
                    binaries.push(base);
                }
            }
            Target::Extension => {}
        }
    }
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from) {
        for rel in [".gemini/bin/agy", ".gemini/bin/agy.exe"] {
            let candidate = home.join(rel);
            let real = crate::patches::real_binary_path(&candidate);
            if real.is_file() && !binaries.contains(&real) {
                binaries.push(real);
            }
            if candidate.is_file() && !binaries.contains(&candidate) {
                binaries.push(candidate);
            }
        }
    }

    let mut client_ids = Vec::new();
    let mut client_secrets = Vec::new();
    for path in binaries {
        if scan_binary_for_oauth_strings(&path, &mut client_ids, &mut client_secrets)
            && !client_ids.is_empty()
            && !client_secrets.is_empty()
        {
            break;
        }
    }

    client_ids.sort_by_key(|id| !id.starts_with("1071006060591-"));

    let mut pairs = Vec::new();
    for cid in &client_ids {
        for csec in &client_secrets {
            pairs.push((cid.clone(), csec.clone()));
        }
    }
    pairs
}

fn scan_binary_for_oauth_strings(
    path: &Path,
    client_ids: &mut Vec<String>,
    client_secrets: &mut Vec<String>,
) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    const CHUNK: usize = 2 * 1024 * 1024;
    const OVERLAP: usize = 128;
    let mut buf = vec![0u8; CHUNK + OVERLAP];
    let mut carry = 0usize;
    let mut changelist = None;

    loop {
        let read = match file.read(&mut buf[carry..carry + CHUNK]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        let total = carry + read;
        let slice = &buf[..total];

        scan_slice_for_oauth_strings(slice, client_ids, client_secrets, &mut changelist);

        if client_ids.iter().any(|id| id.starts_with("1071006060591-"))
            && client_secrets.len() >= 3
            && changelist.is_some()
        {
            break;
        }

        if total > OVERLAP {
            buf.copy_within(total - OVERLAP..total, 0);
            carry = OVERLAP;
        } else {
            carry = total;
        }
    }

    if let Some(cl) = changelist {
        if let Ok(mut guard) = CHANGELIST_CACHE.get_or_init(|| Mutex::new(None)).lock() {
            *guard = Some(cl);
        }
    }

    !client_ids.is_empty() && !client_secrets.is_empty()
}

fn scan_slice_for_oauth_strings(
    slice: &[u8],
    client_ids: &mut Vec<String>,
    client_secrets: &mut Vec<String>,
    changelist: &mut Option<String>,
) {
    if changelist.is_none() {
        let marker = b" cl/";
        let mut pos = 0;
        while let Some(rel) = find_bytes(&slice[pos..], marker) {
            let start = pos + rel + marker.len();
            let mut end = start;
            while end < slice.len() && slice[end].is_ascii_digit() {
                end += 1;
            }
            if (8..=12).contains(&(end - start)) {
                if let Ok(cl) = std::str::from_utf8(&slice[start..end]) {
                    *changelist = Some(cl.to_owned());
                    break;
                }
            }
            pos = start;
        }
    }

    let suffix = b".apps.googleusercontent.com";
    let mut pos = 0;
    while let Some(rel) = find_bytes(&slice[pos..], suffix) {
        let suffix_start = pos + rel;
        let end = suffix_start + suffix.len();
        let mut dash = suffix_start;
        while dash > 0 && (slice[dash - 1].is_ascii_alphanumeric() || slice[dash - 1] == b'_') {
            dash -= 1;
        }
        if dash > 0 && slice[dash - 1] == b'-' {
            let mut start = dash - 1;
            while start > 0 && slice[start - 1].is_ascii_digit() {
                start -= 1;
            }
            let digits_len = (dash - 1) - start;
            let token_len = suffix_start - dash;
            if digits_len >= 10 && token_len >= 16 {
                if let Ok(candidate) = std::str::from_utf8(&slice[start..end]) {
                    if !client_ids.iter().any(|existing| existing == candidate) {
                        client_ids.push(candidate.to_owned());
                    }
                }
            }
        }
        pos = end;
    }

    let prefix = b"GOCSPX-";
    pos = 0;
    while let Some(rel) = find_bytes(&slice[pos..], prefix) {
        let start = pos + rel;
        let secret_len = prefix.len() + 28;
        if start + secret_len <= slice.len() {
            let candidate_bytes = &slice[start..start + secret_len];
            if candidate_bytes.iter().all(|&b| is_oauth_char(b)) {
                if let Ok(candidate) = std::str::from_utf8(candidate_bytes) {
                    if !client_secrets.iter().any(|existing| existing == candidate) {
                        client_secrets.push(candidate.to_owned());
                    }
                }
            }
        }
        pos = start + prefix.len();
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let len = needle.len();
    if haystack.len() < len {
        return None;
    }
    let last_start = haystack.len() - len;
    let mut i = 0;
    while i <= last_start {
        if haystack[i] == first && &haystack[i..i + len] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn is_oauth_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_oauth_client_id_and_changelist_from_concatenated_go_rodata() {
        let sample_id = format!(
            "{}-{}.{}",
            "100000000000",
            "dummyfixture00000000000000000000",
            "apps.googleusercontent.com"
        );
        let sample_secret = format!("{}-{}", "GOCSPX", "0".repeat(28));
        let blob = format!(
            "go1.28-20261102-RC00 cl/1012564305 +298f doesn't divide it{sample_id}next{sample_secret}tail"
        );
        let mut ids = Vec::new();
        let mut secrets = Vec::new();
        let mut cl = None;
        scan_slice_for_oauth_strings(blob.as_bytes(), &mut ids, &mut secrets, &mut cl);
        assert_eq!(ids, [sample_id]);
        assert_eq!(secrets, [sample_secret]);
        assert_eq!(cl.as_deref(), Some("1012564305"));
    }
}
