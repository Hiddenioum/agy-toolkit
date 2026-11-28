mod oauth;
mod process;
mod proto;
mod quota;
mod vault;
mod vscdb;

pub use oauth::warm_oauth_clients;
pub use process::running_session_apps;
pub use quota::{fetch_quota, ProfileQuota};

use crate::net;
use base64::{engine::general_purpose::STANDARD, Engine};
use oauth::AuthError;
use process::{close_running_session_apps, format_english_list};
use proto::{avatar_url, decode_oauth_token, decode_status, email_key};
use reqwest::blocking::Client;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;
use vault::SavedBundle;
use vscdb::{
    agreed_status, db_mtimes, local_db_accounts, read_db_session_keys, restore_db_session_keys,
    restore_db_snapshot, snapshot_db_keys, DB_HOSTS, SESSION_KEYS,
};

const MAX_AVATAR: usize = 512 * 1024;
const CACHE_FILE: &str = "profiles.json";
const PROFILE_CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const ACCOUNT_REFRESH_DELAY: Duration = Duration::from_millis(1500);
pub(self) const QUOTA_COOLDOWN: Duration = Duration::from_secs(15);
pub(self) const ERROR_COOLDOWN: Duration = Duration::from_secs(300);

pub(self) fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Default, Clone, Deserialize, Serialize)]
pub struct Profiles {
    pub last_active: Option<String>,
    pub details: BTreeMap<String, Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring_warning: Option<String>,
}

#[derive(Default, Clone, Deserialize, Serialize)]
pub(self) struct Identity {
    pub name: Option<String>,
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Default, Clone, Deserialize, Serialize)]
pub struct Profile {
    #[serde(flatten)]
    identity: Identity,
    #[serde(default)]
    pub saved: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub session_expired: bool,
}

#[derive(Default, Clone)]
pub(self) struct AccountSource {
    pub email: String,
    pub name: Option<String>,
    pub picture: Option<Url>,
    pub plan: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub saved: bool,
    pub ephemeral: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct LocalFingerprint {
    keyring_digest: Option<[u8; 32]>,
    db_mtimes: Vec<(PathBuf, Option<SystemTime>)>,
    accounts_json_mtime: Option<SystemTime>,
    vault_mtime: Option<SystemTime>,
}

static EPHEMERAL_BUNDLES: OnceLock<Mutex<BTreeMap<String, SavedBundle>>> = OnceLock::new();
static LAST_ACTIVE_SNAPSHOT: OnceLock<Mutex<Option<SavedBundle>>> = OnceLock::new();
static EXPIRED_ACCOUNTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static IDENTITY_ERROR_AT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
static LAST_FINGERPRINT: OnceLock<Mutex<Option<LocalFingerprint>>> = OnceLock::new();
static SYNC_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn ephemeral_bundles() -> &'static Mutex<BTreeMap<String, SavedBundle>> {
    EPHEMERAL_BUNDLES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn last_active_snapshot() -> &'static Mutex<Option<SavedBundle>> {
    LAST_ACTIVE_SNAPSHOT.get_or_init(|| Mutex::new(None))
}

fn expired_accounts() -> &'static Mutex<HashSet<String>> {
    EXPIRED_ACCOUNTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn identity_error_at() -> &'static Mutex<HashMap<String, Instant>> {
    IDENTITY_ERROR_AT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_fingerprint() -> &'static Mutex<Option<LocalFingerprint>> {
    LAST_FINGERPRINT.get_or_init(|| Mutex::new(None))
}

fn sync_lock() -> &'static Mutex<()> {
    SYNC_LOCK.get_or_init(|| Mutex::new(()))
}

pub(self) fn mark_session_expired(email: &str, expired: bool) {
    if let Ok(mut guard) = expired_accounts().lock() {
        if expired {
            guard.insert(email.to_owned());
        } else {
            guard.remove(email);
        }
    }
}

fn is_session_expired(email: &str) -> bool {
    expired_accounts()
        .lock()
        .map(|guard| guard.contains(email))
        .unwrap_or(false)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn config_root() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home().map(|home| home.join(".config")))
    }
}

fn compute_local_fingerprint(data_dir: &Path) -> LocalFingerprint {
    let keyring_digest = vault::read_active_antigravity()
        .ok()
        .flatten()
        .map(|raw| Sha256::digest(raw.as_bytes()).into());
    let cfg = config_root();
    let accounts_json_mtime = home()
        .map(|h| h.join(".gemini/google_accounts.json"))
        .and_then(|p| p.metadata().ok())
        .and_then(|m| m.modified().ok());

    LocalFingerprint {
        keyring_digest,
        db_mtimes: db_mtimes(cfg.as_deref()),
        accounts_json_mtime,
        vault_mtime: vault::vault_mtime(data_dir),
    }
}

fn record_current_fingerprint(data_dir: &Path) {
    let fp = compute_local_fingerprint(data_dir);
    if let Ok(mut guard) = last_fingerprint().lock() {
        *guard = Some(fp);
    }
}

fn build_profiles_snapshot(
    last_active: Option<String>,
    accounts: &BTreeMap<String, AccountSource>,
    cache: &BTreeMap<String, Identity>,
    keyring_warning: Option<String>,
) -> Profiles {
    let mut details = BTreeMap::new();
    for (email, source) in accounts {
        let mut identity = cache.get(email).cloned().unwrap_or_default();
        if identity.name.is_none() {
            identity.name = source.name.clone();
        }
        if identity.plan.is_none() {
            identity.plan = source.plan.clone();
        }
        details.insert(
            email.clone(),
            Profile {
                identity,
                saved: source.saved,
                ephemeral: source.ephemeral
                    && !source.saved
                    && last_active.as_deref() != Some(email.as_str()),
                session_expired: is_session_expired(email),
            },
        );
    }
    Profiles {
        last_active,
        details,
        keyring_warning,
    }
}

pub fn cached(cache_dir: &Path, data_dir: &Path) -> Profiles {
    let (last_active, accounts, keyring_warning) = discover_accounts(data_dir);
    let cache = load_cache(cache_dir);
    build_profiles_snapshot(last_active, &accounts, &cache, keyring_warning)
}

pub fn sync_if_changed<F>(cache_dir: &Path, data_dir: &Path, on_progress: F) -> Option<Profiles>
where
    F: FnMut(&Profiles),
{
    let Ok(_guard) = sync_lock().try_lock() else {
        return None;
    };
    let current = compute_local_fingerprint(data_dir);
    if let Ok(prev) = last_fingerprint().lock() {
        if prev.as_ref() == Some(&current) {
            return None;
        }
    }
    if let Ok(mut prev) = last_fingerprint().lock() {
        *prev = Some(current);
    }
    Some(refresh_sequential_inner(cache_dir, data_dir, on_progress))
}

pub fn refresh_sequential<F>(cache_dir: &Path, data_dir: &Path, on_progress: F) -> Profiles
where
    F: FnMut(&Profiles),
{
    let _guard = sync_lock().lock().ok();
    record_current_fingerprint(data_dir);
    refresh_sequential_inner(cache_dir, data_dir, on_progress)
}

fn refresh_sequential_inner<F>(
    cache_dir: &Path,
    data_dir: &Path,
    mut on_progress: F,
) -> Profiles
where
    F: FnMut(&Profiles),
{
    let (last_active, accounts, keyring_warning) = discover_accounts(data_dir);
    let mut cache = load_cache(cache_dir);

    // Emit local snapshot immediately (< 5ms) so any newly signed-in account appears right away
    // without waiting for network token/userinfo/avatar requests!
    let immediate = build_profiles_snapshot(
        last_active.clone(),
        &accounts,
        &cache,
        keyring_warning.clone(),
    );
    on_progress(&immediate);

    let client = net::http_client().ok();

    let mut ordered_emails: Vec<String> = accounts.keys().cloned().collect();
    ordered_emails.sort_by(|a, b| {
        let a_active = last_active.as_deref() == Some(a.as_str());
        let b_active = last_active.as_deref() == Some(b.as_str());
        b_active.cmp(&a_active).then_with(|| a.cmp(b))
    });

    let now = now_unix();
    let mut fetched_any = false;

    for email in ordered_emails {
        let Some(source) = accounts.get(&email) else {
            continue;
        };
        if is_session_expired(&email) {
            continue;
        }
        if let Ok(err_guard) = identity_error_at().lock() {
            if let Some(failed_at) = err_guard.get(&email) {
                if failed_at.elapsed() < ERROR_COOLDOWN {
                    continue;
                }
            }
        }
        let existing = cache.get(&email).cloned().unwrap_or_default();
        let is_fresh = existing.updated_at.is_some_and(|ts| {
            now.saturating_sub(ts) < PROFILE_CACHE_TTL_SECS
                && existing.name.is_some()
                && existing.avatar.is_some()
        });
        if is_fresh {
            continue;
        }

        if fetched_any {
            std::thread::sleep(ACCOUNT_REFRESH_DELAY);
        }

        let (identity, rate_limited, had_error) =
            refresh_identity_only(source, existing, client.as_ref());
        fetched_any = true;

        if had_error {
            if let Ok(mut err_guard) = identity_error_at().lock() {
                err_guard.insert(email.clone(), Instant::now());
            }
        } else if let Ok(mut err_guard) = identity_error_at().lock() {
            err_guard.remove(&email);
        }

        cache.insert(email.clone(), identity);
        let identities = cache.iter().collect::<BTreeMap<_, _>>();
        let _ = write_cache(cache_dir, &identities);

        let snapshot = build_profiles_snapshot(
            last_active.clone(),
            &accounts,
            &cache,
            keyring_warning.clone(),
        );
        on_progress(&snapshot);

        if rate_limited {
            break;
        }
    }

    build_profiles_snapshot(last_active, &accounts, &cache, keyring_warning)
}

fn refresh_identity_only(
    source: &AccountSource,
    mut identity: Identity,
    client: Option<&Client>,
) -> (Identity, bool, bool) {
    if identity.name.is_none() {
        identity.name = source.name.clone();
    }
    if identity.plan.is_none() {
        identity.plan = source.plan.clone();
    }

    let Some(client) = client else {
        return (identity, false, true);
    };

    let mut picture_url = source.picture.clone();
    let mut succeeded = false;
    let mut had_error = false;
    match oauth::obtain_access_token(
        client,
        &source.email,
        source.access_token.as_deref(),
        source.refresh_token.as_deref(),
        false,
    ) {
        Ok(token) => match fetch_userinfo(client, &token, source) {
            Ok(info) => {
                mark_session_expired(&source.email, false);
                if let Some(name) = info.name {
                    identity.name = Some(name);
                }
                if let Some(pic) = info.picture {
                    picture_url = Some(pic);
                }
                succeeded = true;
            }
            Err(err) => {
                if err.is_session_expired() {
                    mark_session_expired(&source.email, true);
                }
                if err.is_rate_limited() {
                    return (identity, true, true);
                }
                had_error = true;
            }
        },
        Err(err) => {
            if err.is_session_expired() {
                mark_session_expired(&source.email, true);
            }
            if err.is_rate_limited() {
                return (identity, true, true);
            }
            had_error = true;
        }
    }

    if let Some(url) = picture_url.as_ref() {
        if let Some(avatar) = download_avatar(client, url) {
            identity.avatar = Some(avatar);
            succeeded = true;
        }
    }

    if succeeded {
        identity.updated_at = Some(now_unix());
    }

    (identity, false, had_error && !succeeded)
}

fn capture_live_bundle(expected_email: &str) -> Option<SavedBundle> {
    let mut bundle = SavedBundle {
        email: expected_email.to_owned(),
        ..Default::default()
    };

    if let Some((kr_email, kr_raw)) = read_active_keyring_raw() {
        if kr_email == expected_email {
            bundle.keyring_token = Some(kr_raw);
        }
    }

    if let Some(cfg) = config_root() {
        for (host, _) in DB_HOSTS {
            let db_path = cfg.join(host).join("User/globalStorage/state.vscdb");
            if let Some(keys) = read_db_session_keys(&db_path, expected_email) {
                bundle.db_keys = keys;
                break;
            }
        }
    }

    if bundle.keyring_token.is_some() || !bundle.db_keys.is_empty() {
        Some(bundle)
    } else {
        None
    }
}

pub fn save_account<F>(
    cache_dir: &Path,
    data_dir: &Path,
    email: &str,
    mut on_log: F,
) -> Result<Profiles, String>
where
    F: FnMut(&str, &'static str),
{
    let normalized = email_key(email).ok_or("Invalid account email")?;

    let bundle = if let Some(found) = capture_live_bundle(&normalized) {
        found
    } else if let Some(ram_bundle) = ephemeral_bundles()
        .lock()
        .ok()
        .and_then(|guard| guard.get(&normalized).cloned())
    {
        ram_bundle
    } else {
        return Err("No session credentials found to save for this account.".into());
    };

    vault::write_saved_bundle(data_dir, &bundle).map_err(|err| err.into_message())?;

    if let Ok(mut ram) = ephemeral_bundles().lock() {
        ram.remove(&normalized);
    }
    mark_session_expired(&normalized, false);
    quota::clear_cached_quota(&normalized);
    record_current_fingerprint(data_dir);

    on_log(&format!("Saved profile {normalized}."), "ok");

    Ok(cached(cache_dir, data_dir))
}

pub fn delete_account(cache_dir: &Path, data_dir: &Path, email: &str) -> Result<Profiles, String> {
    let normalized = email_key(email).ok_or("Invalid account email")?;
    let deleted_vault =
        vault::delete_saved_bundle(data_dir, &normalized).map_err(|err| err.into_message())?;
    let deleted_ram = ephemeral_bundles()
        .lock()
        .ok()
        .and_then(|mut ram| ram.remove(&normalized))
        .is_some();

    if !deleted_vault && !deleted_ram {
        return Err("Saved profile not found.".into());
    }
    record_current_fingerprint(data_dir);
    Ok(cached(cache_dir, data_dir))
}

pub fn switch_account<F>(
    cache_dir: &Path,
    data_dir: &Path,
    email: &str,
    close_running: bool,
    save_current: bool,
    mut on_log: F,
) -> Result<Profiles, String>
where
    F: FnMut(&str, &'static str),
{
    let _sync_guard = sync_lock().lock().ok();
    let normalized = email_key(email).ok_or("Invalid account email")?;

    let target_bundle = match vault::read_saved_bundle(data_dir, &normalized)
        .map_err(|err| err.into_message())?
    {
        Some(saved) => saved,
        None => ephemeral_bundles()
            .lock()
            .ok()
            .and_then(|ram| ram.get(&normalized).cloned())
            .ok_or_else(|| String::from("Saved profile not found."))?,
    };

    if target_bundle.keyring_token.is_none() && target_bundle.db_keys.is_empty() {
        return Err("Saved profile has no session credentials.".into());
    }

    let (current_active, current_accounts, _) = discover_accounts(data_dir);

    let open_apps = running_session_apps();
    if !open_apps.is_empty() {
        if !close_running {
            let list = format_english_list(&open_apps);
            let verb = if open_apps.len() == 1 { "is" } else { "are" };
            let pronoun = if open_apps.len() == 1 { "it" } else { "them" };
            return Err(format!(
                "{list} {verb} currently open. Confirm closing {pronoun} before switching accounts."
            ));
        }
        close_running_session_apps(&mut on_log)?;
    }

    if let Some(active_email) = current_active.as_deref() {
        if active_email != normalized {
            let already_saved = current_accounts
                .get(active_email)
                .is_some_and(|acc| acc.saved);
            if let Some(outgoing_bundle) = capture_live_bundle(active_email).or_else(|| {
                last_active_snapshot()
                    .lock()
                    .ok()
                    .and_then(|snap| snap.clone())
                    .filter(|b| b.email == active_email)
            }) {
                if save_current {
                    vault::write_saved_bundle(data_dir, &outgoing_bundle)
                        .map_err(|err| err.into_message())?;
                    if let Ok(mut ram) = ephemeral_bundles().lock() {
                        ram.remove(active_email);
                    }
                    on_log(&format!("Saved profile {active_email}."), "ok");
                } else if !already_saved {
                    if let Ok(mut ram) = ephemeral_bundles().lock() {
                        ram.insert(active_email.to_owned(), outgoing_bundle);
                    }
                }
            } else if save_current && !already_saved {
                return Err(format!(
                    "Could not read live credentials for {active_email} to save before switching."
                ));
            }
        }
    }

    let previous_keyring =
        vault::read_active_antigravity().map_err(|err| err.into_message())?;
    let mut previous_dbs: Vec<(PathBuf, HashMap<String, Option<String>>)> = Vec::new();
    if let Some(cfg) = config_root() {
        for (host, _) in DB_HOSTS {
            let db_path = cfg.join(host).join("User/globalStorage/state.vscdb");
            if db_path.is_file() {
                let backup = snapshot_db_keys(&db_path)?;
                previous_dbs.push((db_path, backup));
            }
        }
    }

    if let Some(raw) = &target_bundle.keyring_token {
        vault::write_active_antigravity(raw).map_err(|err| err.into_message())?;
        if let Some((verified_email, _)) = read_active_keyring_raw() {
            if verified_email != normalized {
                if let Some(prev) = &previous_keyring {
                    let _ = vault::write_active_antigravity(prev);
                }
                return Err("OS keyring verification failed after switching account.".into());
            }
        }
        on_log(
            &format!("Updated OS keyring credentials for {normalized}."),
            "ok",
        );
    }

    if !target_bundle.db_keys.is_empty() && !previous_dbs.is_empty() {
        let mut updated_hosts = Vec::new();
        for (db_path, _) in &previous_dbs {
            if let Err(err) = restore_db_session_keys(db_path, &target_bundle.db_keys) {
                for (rollback_path, prev_rows) in &previous_dbs {
                    let _ = restore_db_snapshot(rollback_path, prev_rows);
                }
                if let Some(prev_kr) = &previous_keyring {
                    let _ = vault::write_active_antigravity(prev_kr);
                }
                return Err(format!(
                    "Account switch rolled back cleanly because session database update failed: {err}"
                ));
            }
            if let Some((_, friendly)) = DB_HOSTS.iter().find(|(host, _)| {
                db_path
                    .to_string_lossy()
                    .contains(&format!("{host}{}User", std::path::MAIN_SEPARATOR))
            }) {
                updated_hosts.push((*friendly).to_owned());
            }
        }
        if !updated_hosts.is_empty() {
            on_log(
                &format!(
                    "Updated local session state in {}.",
                    format_english_list(&updated_hosts)
                ),
                "ok",
            );
        }
    }

    update_global_metadata(&normalized);
    if let Ok(mut snap) = last_active_snapshot().lock() {
        *snap = Some(target_bundle);
    }
    record_current_fingerprint(data_dir);
    Ok(cached(cache_dir, data_dir))
}

fn update_global_metadata(email: &str) {
    if let Some(h) = home() {
        let ga = h.join(".gemini/google_accounts.json");
        if let Some(parent) = ga.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(
            &ga,
            serde_json::to_string_pretty(&json!({"active": email, "old": []})).unwrap_or_default(),
        );
    }
    if let Some(cfg) = config_root() {
        let storage = cfg.join("Antigravity/app_storage.json");
        let mut data: Value = fs::read(&storage)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| json!({}));
        if let Some(obj) = data.as_object_mut() {
            obj.insert(
                "jetski.onboarding.lastLoginUsername".into(),
                Value::String(email.to_owned()),
            );
            if let Some(parent) = storage.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(text) = serde_json::to_string_pretty(&data) {
                let _ = fs::write(&storage, text);
            }
        }
    }
}

struct UserInfo {
    name: Option<String>,
    picture: Option<Url>,
}

fn fetch_userinfo(
    client: &Client,
    initial_token: &str,
    source: &AccountSource,
) -> Result<UserInfo, AuthError> {
    let mut token = initial_token.to_owned();
    for attempt in 0..2 {
        let response = client
            .get("https://www.googleapis.com/oauth2/v2/userinfo")
            .bearer_auth(&token)
            .send()
            .map_err(|error| oauth::classify_reqwest_error(&error))?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED && attempt == 0 {
            token = oauth::obtain_access_token(
                client,
                &source.email,
                source.access_token.as_deref(),
                source.refresh_token.as_deref(),
                true,
            )?;
            continue;
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(AuthError::RateLimited(oauth::RATE_LIMITED_MSG.into()));
        }
        if !status.is_success() {
            let raw = response.text().unwrap_or_default();
            if oauth::looks_like_google_html_block(status, &raw) || status == StatusCode::FORBIDDEN {
                return Err(AuthError::RegionBlocked(oauth::forbidden_access_message()));
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(AuthError::SessionExpired(
                    "Sign in to this account again in Antigravity.".into(),
                ));
            }
            return Err(AuthError::Other(format!("UserInfo returned HTTP {status}")));
        }
        let body: Value = response
            .json()
            .map_err(|error| AuthError::Other(format!("Invalid UserInfo response: {error}")))?;
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let picture = body
            .get("picture")
            .and_then(Value::as_str)
            .and_then(avatar_url);
        return Ok(UserInfo { name, picture });
    }
    Err(AuthError::SessionExpired(
        "Session expired — sign into this account again in Antigravity, then click Save.".into(),
    ))
}

fn account_from_bundle(bundle: &SavedBundle, saved: bool, ephemeral: bool) -> Option<AccountSource> {
    let email = email_key(&bundle.email)?;
    let mut account = AccountSource {
        email,
        saved,
        ephemeral,
        ..Default::default()
    };

    if let Some(raw_kr) = &bundle.keyring_token {
        if let Ok(data) = serde_json::from_str::<Value>(raw_kr) {
            let token = data.get("token");
            account.access_token = token
                .and_then(|t| t.get("access_token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            account.refresh_token = token
                .and_then(|t| t.get("refresh_token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
    }

    if let Some(status_b64) = bundle.db_keys.get(SESSION_KEYS[1]) {
        if let Some(status) = decode_status(status_b64) {
            account.name = status.name;
            account.picture = status.picture;
            account.plan = status.plan;
        }
    }
    if account.refresh_token.is_none() || account.access_token.is_none() {
        if let Some(oauth_b64) = bundle.db_keys.get(SESSION_KEYS[0]) {
            if let Some((access, refresh)) = decode_oauth_token(oauth_b64) {
                if account.access_token.is_none() {
                    account.access_token = access;
                }
                if account.refresh_token.is_none() {
                    account.refresh_token = refresh;
                }
            }
        }
    }

    (account.refresh_token.is_some() || account.access_token.is_some() || account.name.is_some())
        .then_some(account)
}

pub(self) fn discover_accounts(
    data_dir: &Path,
) -> (Option<String>, BTreeMap<String, AccountSource>, Option<String>) {
    let mut accounts: BTreeMap<String, AccountSource> = BTreeMap::new();
    let mut last_active: Option<String> = None;
    let mut keyring_warning: Option<String> = None;

    match vault::read_active_antigravity() {
        Ok(Some(raw)) => {
            if let Some(keyring) = parse_keyring_account(&raw) {
                last_active = Some(keyring.email.clone());
                merge_account(&mut accounts, keyring);
            }
        }
        Ok(None) => {}
        Err(err) => {
            keyring_warning = Some(err.into_message());
        }
    }

    let statuses = local_db_accounts(config_root().as_deref());
    if let Some(agreed) = agreed_status(&statuses) {
        if last_active.is_none() {
            last_active = Some(agreed.email.clone());
        }
        merge_account(&mut accounts, agreed.clone());
    } else if let Some(active_email) = &last_active {
        if let Some(matching) = statuses.into_iter().find(|item| &item.email == active_email) {
            merge_account(&mut accounts, matching);
        }
    }

    let saved_bundles = match vault::list_saved_bundles(data_dir) {
        Ok(list) => list,
        Err(err) => {
            if keyring_warning.is_none() {
                keyring_warning = Some(err.into_message());
            }
            Vec::new()
        }
    };
    let mut saved_emails = HashSet::new();
    for bundle in &saved_bundles {
        if let Some(acc) = account_from_bundle(bundle, true, false) {
            saved_emails.insert(acc.email.clone());
            merge_account(&mut accounts, acc);
        }
    }

    if let Ok(mut prev_guard) = last_active_snapshot().lock() {
        if let Some(prev_bundle) = prev_guard.as_ref() {
            if last_active.as_deref() != Some(prev_bundle.email.as_str())
                && !saved_emails.contains(&prev_bundle.email)
            {
                if let Ok(mut ram) = ephemeral_bundles().lock() {
                    ram.entry(prev_bundle.email.clone())
                        .or_insert_with(|| prev_bundle.clone());
                }
            }
        }
        if let Some(active_email) = &last_active {
            if let Some(live_bundle) = capture_live_bundle(active_email) {
                *prev_guard = Some(live_bundle);
            }
        }
    }

    if let Ok(mut ram) = ephemeral_bundles().lock() {
        ram.retain(|email, _| !saved_emails.contains(email));
        for bundle in ram.values() {
            if let Some(acc) = account_from_bundle(bundle, false, true) {
                merge_account(&mut accounts, acc);
            }
        }
    }

    (last_active, accounts, keyring_warning)
}

fn merge_account(map: &mut BTreeMap<String, AccountSource>, incoming: AccountSource) {
    let entry = map
        .entry(incoming.email.clone())
        .or_insert_with(|| AccountSource {
            email: incoming.email.clone(),
            ..Default::default()
        });
    if entry.name.is_none() {
        entry.name = incoming.name;
    }
    if entry.picture.is_none() {
        entry.picture = incoming.picture;
    }
    if entry.plan.is_none() {
        entry.plan = incoming.plan;
    }
    if entry.refresh_token.is_none() {
        entry.refresh_token = incoming.refresh_token;
    }
    if entry.access_token.is_none() {
        entry.access_token = incoming.access_token;
    }
    if incoming.saved {
        entry.saved = true;
        entry.ephemeral = false;
    } else if incoming.ephemeral && !entry.saved {
        entry.ephemeral = true;
    }
}

fn read_active_keyring_raw() -> Option<(String, String)> {
    let raw = vault::read_active_antigravity().ok()??;
    let data: Value = serde_json::from_str(&raw).ok()?;
    let email = email_key(data.get("id_token_email")?.as_str()?)?;
    Some((email, raw))
}

fn parse_keyring_account(raw: &str) -> Option<AccountSource> {
    let data: Value = serde_json::from_str(raw).ok()?;
    let email = email_key(data.get("id_token_email")?.as_str()?)?;
    let token = data.get("token");
    Some(AccountSource {
        email,
        access_token: token
            .and_then(|t| t.get("access_token"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        refresh_token: token
            .and_then(|t| t.get("refresh_token"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        ..Default::default()
    })
}

pub(self) fn load_cache(directory: &Path) -> BTreeMap<String, Identity> {
    let file = directory.join(CACHE_FILE);
    if !file
        .metadata()
        .is_ok_and(|meta| meta.len() <= (24 * MAX_AVATAR) as u64)
    {
        return BTreeMap::new();
    }
    fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(self) fn write_cache(
    directory: &Path,
    identities: &BTreeMap<&String, &Identity>,
) -> std::io::Result<()> {
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), identities)?;
    file.flush()?;
    file.persist(directory.join(CACHE_FILE))?;
    Ok(())
}

fn download_avatar(client: &Client, url: &Url) -> Option<String> {
    let response = client.get(url.as_str()).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_AVATAR as u64)
    {
        return None;
    }
    let bytes = response.bytes().ok()?;
    if bytes.len() > MAX_AVATAR {
        return None;
    }
    let mime = if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return None;
    };
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::test_fixtures::{oauth_fixture, status_fixture};

    #[test]
    fn caches_identity_without_tokens_or_quota() {
        let directory = tempfile::tempdir().unwrap();
        let email = String::from("example@example.test");
        let identity = Identity {
            name: Some("Example Name".into()),
            avatar: None,
            plan: Some("Google AI Pro".into()),
            updated_at: None,
        };
        write_cache(directory.path(), &BTreeMap::from([(&email, &identity)])).unwrap();
        let saved = fs::read_to_string(directory.path().join(CACHE_FILE)).unwrap();
        let fields = serde_json::from_str::<Value>(&saved).unwrap();
        let identity = fields[&email].as_object().unwrap();
        assert_eq!(
            identity.keys().map(String::as_str).collect::<Vec<_>>(),
            ["avatar", "name", "plan"]
        );
    }

    #[test]
    fn decodes_ephemeral_in_memory_bundle() {
        let mut bundle = SavedBundle {
            email: "example@example.test".into(),
            keyring_token: None,
            db_keys: HashMap::new(),
        };
        bundle
            .db_keys
            .insert(SESSION_KEYS[1].into(), status_fixture(b"userStatusSentinelKey"));
        bundle
            .db_keys
            .insert(SESSION_KEYS[0].into(), oauth_fixture());
        let acc = account_from_bundle(&bundle, false, true).unwrap();
        assert!(!acc.saved);
        assert!(acc.ephemeral);
        assert_eq!(acc.refresh_token.as_deref(), Some("1//example_refresh_token"));
    }
}
