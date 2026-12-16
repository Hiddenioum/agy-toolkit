use crate::net;
use reqwest::header::LOCATION;
use reqwest::StatusCode;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use url::Url;

pub const APP_AUTHOR: &str = "Hiddenioum";
pub const APP_LICENSE: &str = "GPL-3.0 License";
pub const GITHUB_PROFILE_URL: &str = "https://github.com/Hiddenioum";
pub const GITHUB_REPO_URL: &str = "https://github.com/Hiddenioum/agy-toolkit";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/Hiddenioum/agy-toolkit/releases";
pub const GITHUB_ISSUES_URL: &str = "https://github.com/Hiddenioum/agy-toolkit/issues/new";
pub const MANIFEST_URL: &str =
    "https://github.com/Hiddenioum/agy-toolkit/releases/latest/download/latest.json";

/// Optional baked-in Ed25519 public key (64 hex chars = 32 bytes).
/// Can be set at compile time via `AGY_UPDATER_PUBKEY` or populated here when signing releases.
pub const DEFAULT_UPDATER_PUBKEY_HEX: &str = "";

const MAX_UPDATE_BYTES: u64 = 250 * 1024 * 1024;
const CHECK_CACHE_TTL: Duration = Duration::from_secs(300);

#[cfg(target_os = "linux")]
const EMBEDDED_APP_ICON_PNG: &[u8] = include_bytes!("../icons/128x128.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    WindowsNsis,
    LinuxDeb,
    LinuxRpm,
    LinuxAppImage,
    LinuxUserInstall,
    DevBuild,
    ManualPackage,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppAboutInfo {
    pub version: String,
    pub author: &'static str,
    pub license: &'static str,
    pub environment: String,
    pub install_kind: InstallKind,
    pub github_profile_url: &'static str,
    pub github_repo_url: &'static str,
    pub github_releases_url: &'static str,
    pub github_issues_url: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub mandatory: bool,
    pub can_self_install: bool,
    pub ready_to_install: bool,
    pub requires_password: bool,
    pub install_kind: InstallKind,
    pub notes: String,
    pub published_at: Option<String>,
    pub release_url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub mandatory: bool,
    #[serde(default)]
    pub min_supported_version: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformAsset>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PlatformAsset {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub sig: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppUpdateProgressEvent {
    phase: String,
    percent: Option<u8>,
    downloaded_bytes: Option<u64>,
    total_bytes: Option<u64>,
    speed_bps: Option<u64>,
    done: bool,
}

struct CachedCheck {
    at: Instant,
    info: AppUpdateInfo,
    manifest: Option<ReleaseManifest>,
}

struct PendingExitUpdate {
    kind: InstallKind,
    package_path: PathBuf,
}

static RESTART_UPDATE_TRIGGERED: AtomicBool = AtomicBool::new(false);
static EXIT_HOOK_APPLIED: AtomicBool = AtomicBool::new(false);

fn check_cache() -> &'static Mutex<Option<CachedCheck>> {
    static CACHE: OnceLock<Mutex<Option<CachedCheck>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn prepare_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn pending_exit_update() -> &'static Mutex<Option<PendingExitUpdate>> {
    static PENDING: OnceLock<Mutex<Option<PendingExitUpdate>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(None))
}

pub fn install_kind_requires_password(kind: InstallKind) -> bool {
    #[cfg(target_os = "linux")]
    {
        match kind {
            InstallKind::LinuxDeb | InstallKind::LinuxRpm => {
                !crate::installs::privilege::is_dir_writable(Path::new("/usr/bin"))
            }
            InstallKind::LinuxAppImage => std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .is_some_and(|p| !crate::installs::privilege::can_unlink_or_replace_in_parent(&p)),
            InstallKind::LinuxUserInstall => resolved_current_exe()
                .is_some_and(|p| !crate::installs::privilege::can_unlink_or_replace_in_parent(&p)),
            _ => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = kind;
        false
    }
}

#[cfg(target_os = "linux")]
fn resolved_current_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let raw = exe.to_string_lossy();
    Some(
        raw.strip_suffix(" (deleted)")
            .map(PathBuf::from)
            .unwrap_or(exe),
    )
}

#[cfg(target_os = "linux")]
pub fn user_install_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    Some(home.join(".local/opt/agy-toolkit"))
}

#[cfg(target_os = "linux")]
pub fn write_user_desktop_assets(install_dir: &Path, home: &Path) -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let icon_in_dir = install_dir.join("icon.png");
    fs::write(&icon_in_dir, EMBEDDED_APP_ICON_PNG)
        .map_err(|e| format!("Could not write app icon in {}: {e}", install_dir.display()))?;

    let hicolor_dir = home.join(".local/share/icons/hicolor/128x128/apps");
    fs::create_dir_all(&hicolor_dir)
        .map_err(|e| format!("Could not create {}: {e}", hicolor_dir.display()))?;
    fs::write(hicolor_dir.join("agy-toolkit.png"), EMBEDDED_APP_ICON_PNG)
        .map_err(|e| format!("Could not write desktop icon: {e}"))?;

    let bin_dir = home.join(".local/bin");
    fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("Could not create {}: {e}", bin_dir.display()))?;
    let bin_link = bin_dir.join("agy-toolkit");
    if bin_link.symlink_metadata().is_ok() {
        let _ = fs::remove_file(&bin_link);
    }
    symlink(install_dir.join("agy-toolkit"), &bin_link)
        .map_err(|e| format!("Could not create launcher link {}: {e}", bin_link.display()))?;

    let apps_dir = home.join(".local/share/applications");
    fs::create_dir_all(&apps_dir)
        .map_err(|e| format!("Could not create {}: {e}", apps_dir.display()))?;
    let exec_path = install_dir.join("agy-toolkit");
    let desktop_entry = format!(
        "[Desktop Entry]\nCategories=Development;\nComment=Desktop manager for Antigravity installations, patches, and accounts\nExec={}\nStartupWMClass=agy-toolkit\nIcon={}\nName=AGY Toolkit\nTerminal=false\nType=Application\n",
        exec_path.display(),
        icon_in_dir.display()
    );
    let desktop_file = apps_dir.join("AGY Toolkit.desktop");
    fs::write(&desktop_file, desktop_entry)
        .map_err(|e| format!("Could not write {}: {e}", desktop_file.display()))?;

    let _ = Command::new("update-desktop-database")
        .arg(&apps_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("gtk-update-icon-cache")
        .args(["-f", "-t"])
        .arg(home.join(".local/share/icons/hicolor"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    Ok(())
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn environment_label() -> String {
    let os = if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        std::env::consts::OS
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "ARM64",
        other => other,
    };
    format!("{os} {arch} · Tauri v2")
}

pub fn detect_install_kind() -> InstallKind {
    #[cfg(debug_assertions)]
    if let Ok(forced) = std::env::var("AGY_TEST_INSTALL_KIND") {
        match forced.trim().to_ascii_lowercase().as_str() {
            "deb" => return InstallKind::LinuxDeb,
            "rpm" => return InstallKind::LinuxRpm,
            "appimage" => return InstallKind::LinuxAppImage,
            "user" | "tarball" => return InstallKind::LinuxUserInstall,
            "nsis" | "windows" => return InstallKind::WindowsNsis,
            _ => {}
        }
    }

    if cfg!(debug_assertions) {
        return InstallKind::DevBuild;
    }
    if let Ok(exe) = std::env::current_exe() {
        let lossy = exe.to_string_lossy();
        if lossy.contains("/target/debug/")
            || lossy.contains("/target/release/")
            || lossy.contains("\\target\\debug\\")
            || lossy.contains("\\target\\release\\")
        {
            return InstallKind::DevBuild;
        }
    }

    #[cfg(windows)]
    {
        return InstallKind::WindowsNsis;
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .is_some_and(|p| p.is_file())
        {
            return InstallKind::LinuxAppImage;
        }
        if let Some(exe) = resolved_current_exe() {
            let exe_canon = exe.canonicalize().unwrap_or_else(|_| exe.clone());
            if let Some(user_dir) = user_install_dir() {
                let user_canon = user_dir.canonicalize().unwrap_or(user_dir);
                if exe.starts_with(&user_canon) || exe_canon.starts_with(&user_canon) {
                    return InstallKind::LinuxUserInstall;
                }
            }
            if command_succeeds("dpkg", &["-S", &exe.to_string_lossy()]) {
                return InstallKind::LinuxDeb;
            }
            if command_succeeds("rpm", &["-qf", &exe.to_string_lossy()]) {
                return InstallKind::LinuxRpm;
            }
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                let home_local = home.join(".local");
                if exe_canon.starts_with(&home_local)
                    && crate::installs::privilege::can_unlink_or_replace_in_parent(&exe)
                {
                    return InstallKind::LinuxUserInstall;
                }
            }
        }
        if Path::new("/etc/debian_version").is_file() && command_exists("dpkg") {
            return InstallKind::LinuxDeb;
        }
        if (Path::new("/etc/redhat-release").is_file() || Path::new("/etc/SUSE-brand").is_file())
            && command_exists("rpm")
        {
            return InstallKind::LinuxRpm;
        }
        return InstallKind::ManualPackage;
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        InstallKind::ManualPackage
    }
}

#[cfg(target_os = "linux")]
fn command_exists(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file()))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn command_succeeds(bin: &str, args: &[&str]) -> bool {
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn about_info() -> AppAboutInfo {
    AppAboutInfo {
        version: current_version().to_owned(),
        author: APP_AUTHOR,
        license: APP_LICENSE,
        environment: environment_label(),
        install_kind: detect_install_kind(),
        github_profile_url: GITHUB_PROFILE_URL,
        github_repo_url: GITHUB_REPO_URL,
        github_releases_url: GITHUB_RELEASES_URL,
        github_issues_url: GITHUB_ISSUES_URL,
    }
}

fn platform_lookup_keys(kind: InstallKind) -> &'static [&'static str] {
    let is_arm64 = std::env::consts::ARCH == "aarch64";
    match (kind, is_arm64) {
        (InstallKind::WindowsNsis, false) => &["windows-x86_64-nsis", "windows-x86_64"],
        (InstallKind::WindowsNsis, true) => &["windows-aarch64-nsis", "windows-arm64-nsis"],
        (InstallKind::LinuxAppImage, false) => &["linux-x86_64-appimage", "linux-x86_64"],
        (InstallKind::LinuxAppImage, true) => &["linux-aarch64-appimage", "linux-arm64-appimage"],
        (InstallKind::LinuxUserInstall, false) => &["linux-x86_64-tarball", "linux-x86_64-user"],
        (InstallKind::LinuxUserInstall, true) => &["linux-aarch64-tarball", "linux-arm64-tarball"],
        (InstallKind::LinuxDeb, false) => &["linux-x86_64-deb", "linux-x86_64"],
        (InstallKind::LinuxDeb, true) => &["linux-aarch64-deb", "linux-arm64-deb"],
        (InstallKind::LinuxRpm, false) => &["linux-x86_64-rpm"],
        (InstallKind::LinuxRpm, true) => &["linux-aarch64-rpm", "linux-arm64-rpm"],
        (InstallKind::DevBuild, false) => {
            if cfg!(windows) {
                &["windows-x86_64-nsis", "windows-x86_64"]
            } else {
                &[
                    "linux-x86_64-tarball",
                    "linux-x86_64-deb",
                    "linux-x86_64-appimage",
                    "linux-x86_64-rpm",
                ]
            }
        }
        (InstallKind::DevBuild, true) => {
            if cfg!(windows) {
                &["windows-aarch64-nsis", "windows-arm64-nsis"]
            } else {
                &[
                    "linux-aarch64-tarball",
                    "linux-aarch64-deb",
                    "linux-aarch64-appimage",
                    "linux-aarch64-rpm",
                ]
            }
        }
        (InstallKind::ManualPackage, false) => &[
            "linux-x86_64-tarball",
            "linux-x86_64-appimage",
            "linux-x86_64-deb",
            "linux-x86_64-rpm",
        ],
        (InstallKind::ManualPackage, true) => &[
            "linux-aarch64-tarball",
            "linux-aarch64-appimage",
            "linux-aarch64-deb",
            "linux-aarch64-rpm",
        ],
    }
}

fn select_platform_asset<'a>(
    manifest: &'a ReleaseManifest,
    kind: InstallKind,
) -> Option<(&'a str, &'a PlatformAsset)> {
    for &key in platform_lookup_keys(kind) {
        if let Some((found_key, asset)) = manifest.platforms.get_key_value(key) {
            return Some((found_key.as_str(), asset));
        }
    }
    None
}

fn parse_clean_semver(raw: &str) -> Option<Version> {
    let trimmed = raw.trim().trim_start_matches('v').trim_start_matches('V');
    Version::parse(trimmed).ok()
}

pub fn evaluate_manifest(
    current_ver_str: &str,
    kind: InstallKind,
    manifest: &ReleaseManifest,
) -> Result<AppUpdateInfo, String> {
    let current = parse_clean_semver(current_ver_str)
        .ok_or_else(|| format!("Invalid local app version: {current_ver_str}"))?;
    let latest = parse_clean_semver(&manifest.version)
        .ok_or_else(|| format!("Invalid remote manifest version: {}", manifest.version))?;

    let update_available = latest > current;
    let below_min = manifest
        .min_supported_version
        .as_deref()
        .and_then(parse_clean_semver)
        .is_some_and(|min_ver| current < min_ver);
    let mandatory = update_available && (manifest.mandatory || below_min);

    let has_asset = select_platform_asset(manifest, kind).is_some();
    let can_self_install = update_available
        && has_asset
        && matches!(
            kind,
            InstallKind::WindowsNsis
                | InstallKind::LinuxDeb
                | InstallKind::LinuxRpm
                | InstallKind::LinuxAppImage
                | InstallKind::LinuxUserInstall
        );

    Ok(AppUpdateInfo {
        current_version: current.to_string(),
        latest_version: latest.to_string(),
        update_available,
        mandatory,
        can_self_install,
        ready_to_install: false,
        requires_password: install_kind_requires_password(kind),
        install_kind: kind,
        notes: manifest.notes.clone().unwrap_or_default().trim().to_owned(),
        published_at: manifest.published_at.clone(),
        release_url: GITHUB_RELEASES_URL.to_owned(),
    })
}

fn is_allowed_github_download_url(url: &Url) -> bool {
    #[cfg(debug_assertions)]
    if std::env::var_os("AGY_TEST_UPDATE_URL").is_some()
        && matches!(url.scheme(), "http" | "https")
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
    {
        return true;
    }

    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("github.com") {
        return url
            .path()
            .to_ascii_lowercase()
            .starts_with("/hiddenioum/agy-toolkit/");
    }
    host.eq_ignore_ascii_case("objects.githubusercontent.com")
        || host.eq_ignore_ascii_case("release-assets.githubusercontent.com")
        || host.ends_with(".githubusercontent.com")
}

fn fetch_with_github_redirects(
    client: &reqwest::blocking::Client,
    initial_url: &str,
) -> Result<Option<reqwest::blocking::Response>, String> {
    let mut current = Url::parse(initial_url).map_err(|e| format!("Invalid update URL: {e}"))?;
    for _ in 0..8 {
        if !is_allowed_github_download_url(&current) {
            return Err(format!(
                "Refused untrusted redirect host during update check: {}",
                current.host_str().unwrap_or("unknown")
            ));
        }
        let resp = client
            .get(current.clone())
            .header("User-Agent", format!("AGY-Toolkit/{}", current_version()))
            .header("Accept", "application/json, application/octet-stream")
            .send()
            .map_err(|e| format!("Could not reach GitHub update server: {e}"))?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or("Redirect response missing Location header.")?;
            current = current
                .join(loc)
                .map_err(|e| format!("Invalid redirect URL: {e}"))?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("Update server returned HTTP {status}."));
        }
        return Ok(Some(resp));
    }
    Err("Too many redirects while contacting GitHub releases.".into())
}

fn active_manifest_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(custom) = std::env::var("AGY_TEST_UPDATE_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    MANIFEST_URL.to_owned()
}

fn fetch_latest_manifest() -> Result<Option<ReleaseManifest>, String> {
    let client = net::http_client()?;
    let manifest_url = active_manifest_url();
    let Some(mut resp) = fetch_with_github_redirects(&client, &manifest_url)? else {
        return Ok(None);
    };
    let mut body = Vec::with_capacity(8192);
    resp.by_ref()
        .take(512 * 1024)
        .read_to_end(&mut body)
        .map_err(|e| format!("Failed reading update manifest: {e}"))?;
    let manifest: ReleaseManifest = serde_json::from_slice(&body)
        .map_err(|e| format!("Invalid update manifest JSON: {e}"))?;
    Ok(Some(manifest))
}

pub fn check_for_updates(force: bool) -> Result<AppUpdateInfo, String> {
    if !force {
        if let Ok(guard) = check_cache().lock() {
            if let Some(ref cached) = *guard {
                if cached.at.elapsed() < CHECK_CACHE_TTL {
                    return Ok(cached.info.clone());
                }
            }
        }
    }

    let kind = detect_install_kind();
    let cur = current_version();
    let fetched = fetch_latest_manifest()?;

    let mut info = match fetched {
        Some(ref manifest) => evaluate_manifest(cur, kind, manifest)?,
        None => AppUpdateInfo {
            current_version: cur.to_owned(),
            latest_version: cur.to_owned(),
            update_available: false,
            mandatory: false,
            can_self_install: false,
            ready_to_install: false,
            requires_password: install_kind_requires_password(kind),
            install_kind: kind,
            notes: String::new(),
            published_at: None,
            release_url: GITHUB_RELEASES_URL.to_owned(),
        },
    };

    if info.update_available && pending_exit_update().lock().ok().is_some_and(|g| g.is_some()) {
        info.ready_to_install = true;
    }

    if let Ok(mut guard) = check_cache().lock() {
        *guard = Some(CachedCheck {
            at: Instant::now(),
            info: info.clone(),
            manifest: fetched,
        });
    }

    Ok(info)
}

fn configured_pubkey_hex() -> &'static str {
    match option_env!("AGY_UPDATER_PUBKEY") {
        Some(val) if !val.trim().is_empty() => val.trim(),
        _ => DEFAULT_UPDATER_PUBKEY_HEX.trim(),
    }
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let clean = hex.trim();
    if clean.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    let bytes = clean.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn encode_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn signing_payload(version: &str, platform_key: &str, sha256_lower: &str) -> String {
    format!(
        "agy-toolkit-update-v1\n{}\n{}\n{}",
        version.trim().trim_start_matches('v'),
        platform_key.trim(),
        sha256_lower.trim().to_ascii_lowercase()
    )
}

pub fn verify_ed25519_signature(
    pubkey_hex: &str,
    sig_hex: &str,
    version: &str,
    platform_key: &str,
    sha256_lower: &str,
) -> Result<(), String> {
    let pub_bytes = decode_hex(pubkey_hex).ok_or("Updater public key is not valid hex.")?;
    if pub_bytes.len() != 32 {
        return Err("Updater Ed25519 public key must be 32 bytes.".into());
    }
    let sig_bytes = decode_hex(sig_hex).ok_or("Update signature is not valid hex.")?;
    if sig_bytes.len() != 64 {
        return Err("Update Ed25519 signature must be 64 bytes.".into());
    }
    let msg = signing_payload(version, platform_key, sha256_lower);
    let key = UnparsedPublicKey::new(&ED25519, &pub_bytes);
    key.verify(msg.as_bytes(), &sig_bytes)
        .map_err(|_| "Update cryptographic signature verification failed.".to_owned())
}

pub fn print_generated_keypair() {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate Ed25519 PKCS#8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse Ed25519 PKCS#8");
    let out = serde_json::json!({
        "public_key_hex": encode_hex(pair.public_key().as_ref()),
        "pkcs8_private_key_hex": encode_hex(pkcs8.as_ref()),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).expect("serialize keypair")
    );
}

fn emit_update_progress(
    app: &AppHandle,
    phase: impl Into<String>,
    percent: Option<u8>,
    downloaded_bytes: Option<u64>,
    total_bytes: Option<u64>,
    speed_bps: Option<u64>,
    done: bool,
) {
    let _ = app.emit(
        "app-update-progress",
        AppUpdateProgressEvent {
            phase: phase.into(),
            percent,
            downloaded_bytes,
            total_bytes,
            speed_bps,
            done,
        },
    );
}

struct UpdateProgressGuard(AppHandle);
impl Drop for UpdateProgressGuard {
    fn drop(&mut self) {
        emit_update_progress(&self.0, String::new(), None, None, None, None, true);
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex(&hasher.finalize()))
}

fn download_and_verify_asset(
    app: &AppHandle,
    version: &str,
    platform_key: &str,
    asset: &PlatformAsset,
    cache_dir: &Path,
) -> Result<PathBuf, String> {
    let expected_sha256 = asset.sha256.trim().to_ascii_lowercase();
    if expected_sha256.len() != 64 || decode_hex(&expected_sha256).is_none() {
        return Err("Update manifest contains an invalid SHA-256 digest.".into());
    }

    let pubkey = configured_pubkey_hex();
    if !pubkey.is_empty() {
        let sig = asset
            .sig
            .as_deref()
            .ok_or("Release signature is missing for mandatory cryptographic verification.")?;
        verify_ed25519_signature(pubkey, sig, version, platform_key, &expected_sha256)?;
    }

    let parsed_url =
        Url::parse(asset.url.trim()).map_err(|e| format!("Invalid installer URL: {e}"))?;
    if !is_allowed_github_download_url(&parsed_url) {
        return Err("Refused to download update from an untrusted host.".into());
    }

    let ext_name = parsed_url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|n| !n.is_empty())
        .unwrap_or("agy-toolkit-update.bin");
    let safe_name: String = ext_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();

    let updates_dir = cache_dir.join("self-update");
    fs::create_dir_all(&updates_dir)
        .map_err(|e| format!("Could not create update cache folder: {e}"))?;
    let final_path = updates_dir.join(format!("v{}-{safe_name}", version.trim_start_matches('v')));

    if final_path.is_file() {
        if let Ok(existing_hash) = sha256_file(&final_path) {
            if existing_hash == expected_sha256 {
                emit_update_progress(
                    app,
                    "Verified cached update package…",
                    Some(100),
                    None,
                    None,
                    None,
                    false,
                );
                return Ok(final_path);
            }
        }
        let _ = fs::remove_file(&final_path);
    }

    let part_path = final_path.with_extension("part");
    let mut last_err = String::from("Download failed.");

    for attempt in 1..=4 {
        let dl_res = (|| -> Result<(), String> {
            let client = reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(600))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy();
            let client = if let Some(proxy_url) = net::system_proxy_url() {
                let proxy = reqwest::Proxy::all(&proxy_url)
                    .map_err(|_| "Invalid system proxy settings".to_owned())?;
                client.proxy(proxy)
            } else {
                client
            }
            .build()
            .map_err(|e| format!("Could not initialize downloader: {e}"))?;

            let mut resp = fetch_with_github_redirects(&client, parsed_url.as_str())?
                .ok_or("Update asset was not found on GitHub releases (HTTP 404).")?;

            let total = resp.content_length();
            if total.is_some_and(|t| t > MAX_UPDATE_BYTES) {
                return Err("Update package exceeds maximum permitted size.".into());
            }

            let mut file = File::create(&part_path)
                .map_err(|e| format!("Could not create staging file: {e}"))?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            let mut downloaded = 0u64;
            let started = Instant::now();
            let mut last_emit = Instant::now() - Duration::from_secs(1);

            loop {
                let n = resp
                    .read(&mut buf)
                    .map_err(|e| format!("Stream interrupted: {e}"))?;
                if n == 0 {
                    break;
                }
                downloaded = downloaded.saturating_add(n as u64);
                if downloaded > MAX_UPDATE_BYTES {
                    return Err("Update package exceeded maximum permitted size.".into());
                }
                file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                hasher.update(&buf[..n]);

                if last_emit.elapsed() >= Duration::from_millis(90) {
                    let pct =
                        total.map(|t| ((downloaded.saturating_mul(100)) / t.max(1)).min(100) as u8);
                    let elapsed = started.elapsed().as_secs_f64();
                    let speed = (elapsed >= 0.25).then(|| (downloaded as f64 / elapsed) as u64);
                    emit_update_progress(
                        app,
                        "Downloading update…",
                        pct,
                        Some(downloaded),
                        total,
                        speed,
                        false,
                    );
                    last_emit = Instant::now();
                }
            }
            file.flush().map_err(|e| e.to_string())?;
            if downloaded == 0 || total.is_some_and(|t| downloaded != t) {
                return Err("Incomplete update download.".into());
            }

            emit_update_progress(
                app,
                "Verifying SHA-256 checksum…",
                Some(100),
                Some(downloaded),
                Some(downloaded),
                None,
                false,
            );
            let actual_sha256 = encode_hex(&hasher.finalize());
            if actual_sha256 != expected_sha256 {
                let _ = fs::remove_file(&part_path);
                return Err("SHA-256 checksum mismatch! Update aborted for safety.".into());
            }
            fs::rename(&part_path, &final_path)
                .map_err(|e| format!("Could not finalize update package: {e}"))?;
            Ok(())
        })();

        match dl_res {
            Ok(()) => return Ok(final_path),
            Err(e) if e.contains("checksum mismatch") || e.contains("untrusted") => return Err(e),
            Err(e) => {
                last_err = e;
                if attempt < 4 {
                    emit_update_progress(
                        app,
                        format!("Connection interrupted — retrying ({attempt}/4)…"),
                        None,
                        None,
                        None,
                        None,
                        false,
                    );
                    std::thread::sleep(Duration::from_millis(1200 * attempt as u64));
                }
            }
        }
    }

    Err(last_err)
}

fn prune_old_cached_updates(updates_dir: &Path, keep_file: &Path) {
    let keep_name = keep_file.file_name();
    let Ok(entries) = fs::read_dir(updates_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if Some(entry.file_name().as_os_str()) != keep_name {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn prepare_update(app: &AppHandle) -> Result<AppUpdateInfo, String> {
    let _serial = prepare_lock()
        .lock()
        .map_err(|_| "Update staging lock poisoned.".to_owned())?;

    let kind = detect_install_kind();
    let manifest = {
        let cached = check_cache()
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|c| c.manifest.clone()));
        match cached {
            Some(m) => Some(m),
            None => fetch_latest_manifest()?,
        }
    };

    let Some(manifest) = manifest else {
        return check_for_updates(false);
    };

    let mut info = evaluate_manifest(current_version(), kind, &manifest)?;
    if !info.update_available || !info.can_self_install {
        return Ok(info);
    }

    let (platform_key, asset) = select_platform_asset(&manifest, kind)
        .ok_or("No compatible installer asset was found in the release manifest.")?;
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;

    let _guard = UpdateProgressGuard(app.clone());
    let package_path =
        download_and_verify_asset(app, &manifest.version, platform_key, asset, &cache_dir)?;
    if let Some(parent) = package_path.parent() {
        prune_old_cached_updates(parent, &package_path);
    }

    info.ready_to_install = true;
    if !info.requires_password {
        if let Ok(mut guard) = pending_exit_update().lock() {
            *guard = Some(PendingExitUpdate {
                kind,
                package_path: package_path.clone(),
            });
        }
    }
    if let Ok(mut guard) = check_cache().lock() {
        *guard = Some(CachedCheck {
            at: Instant::now(),
            info: info.clone(),
            manifest: Some(manifest),
        });
    }

    let _ = app.emit("app-update-ready", &info);
    Ok(info)
}

pub fn apply_staged_update_on_exit() {
    if RESTART_UPDATE_TRIGGERED.load(Ordering::SeqCst) {
        return;
    }
    if EXIT_HOOK_APPLIED.swap(true, Ordering::SeqCst) {
        return;
    }

    let pending = pending_exit_update().lock().ok().and_then(|mut g| g.take());
    let Some(pending) = pending else {
        return;
    };
    if !pending.package_path.is_file() {
        return;
    }

    #[cfg(windows)]
    if pending.kind == InstallKind::WindowsNsis {
        let _ = spawn_windows_nsis_helper(&pending.package_path, false);
    }

    #[cfg(target_os = "linux")]
    if pending.kind == InstallKind::LinuxAppImage {
        use std::os::unix::fs::PermissionsExt;
        if let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            if crate::installs::privilege::can_unlink_or_replace_in_parent(&appimage) {
                let staged = appimage.with_extension("AppImage.new");
                if fs::copy(&pending.package_path, &staged).is_ok() {
                    let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755));
                    if fs::rename(&staged, &appimage).is_ok() {
                        let _ = fs::remove_file(&pending.package_path);
                    } else {
                        let _ = fs::remove_file(&staged);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    if pending.kind == InstallKind::LinuxUserInstall {
        if let Some(target_exe) = resolved_current_exe() {
            if crate::installs::privilege::can_unlink_or_replace_in_parent(&target_exe) {
                let _ = apply_linux_user_tarball(&pending.package_path, &target_exe);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn apply_linux_user_tarball(package_path: &Path, target_exe: &Path) -> Result<(), String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    apply_linux_user_tarball_with_home(package_path, target_exe, home.as_deref())
}

#[cfg(target_os = "linux")]
fn apply_linux_user_tarball_with_home(
    package_path: &Path,
    target_exe: &Path,
    desktop_home: Option<&Path>,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let target_dir = target_exe
        .parent()
        .ok_or("Invalid AGY Toolkit installation directory.")?;
    fs::create_dir_all(target_dir)
        .map_err(|e| format!("Could not prepare {}: {e}", target_dir.display()))?;

    let tmp = tempfile::tempdir_in(target_dir)
        .map_err(|e| format!("Could not stage update in {}: {e}", target_dir.display()))?;
    let status = Command::new("tar")
        .args([
            "--extract",
            "--no-same-owner",
            "--no-same-permissions",
            "--file",
        ])
        .arg(package_path)
        .arg("--directory")
        .arg(tmp.path())
        .env_remove("TAR_OPTIONS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Could not run tar for self-update: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "Could not extract update archive: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }

    let nested_dir = tmp.path().join("agy-toolkit");
    let extracted_bin = if nested_dir.join("agy-toolkit").is_file() {
        nested_dir.join("agy-toolkit")
    } else if nested_dir.is_file() {
        nested_dir.clone()
    } else if tmp.path().join("agy-toolkit").is_file() {
        tmp.path().join("agy-toolkit")
    } else {
        return Err("Update archive did not contain the agy-toolkit executable.".into());
    };

    let mut magic = [0u8; 4];
    let mut f = File::open(&extracted_bin).map_err(|e| e.to_string())?;
    let n = f.read(&mut magic).map_err(|e| e.to_string())?;
    if n < 4 || &magic != b"\x7fELF" {
        return Err("Extracted update binary is not a valid Linux ELF executable.".into());
    }

    fs::set_permissions(&extracted_bin, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("Could not mark updated binary executable: {e}"))?;
    fs::rename(&extracted_bin, target_exe)
        .map_err(|e| format!("Could not replace {}: {e}", target_exe.display()))?;

    let extracted_icon = nested_dir.join("icon.png");
    if extracted_icon.is_file() {
        let _ = fs::rename(&extracted_icon, target_dir.join("icon.png"));
    }
    if let Some(home) = desktop_home {
        let _ = write_user_desktop_assets(target_dir, home);
    }

    let _ = fs::remove_file(package_path);
    Ok(())
}

pub fn install_update(app: &AppHandle, sudo_password: Option<&str>) -> Result<(), String> {
    let _guard = UpdateProgressGuard(app.clone());
    let kind = detect_install_kind();

    let manifest = {
        let cached_manifest = check_cache()
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|c| c.manifest.clone()));
        match cached_manifest {
            Some(m) => m,
            None => fetch_latest_manifest()?
                .ok_or("No published release manifest was found on GitHub.")?,
        }
    };

    let eval = evaluate_manifest(current_version(), kind, &manifest)?;
    if !eval.update_available {
        return Err("AGY Toolkit is already up to date.".into());
    }
    if !eval.can_self_install {
        crate::installs::open_verification_url(&eval.release_url)?;
        return Ok(());
    }

    let (platform_key, asset) = select_platform_asset(&manifest, kind)
        .ok_or("No compatible installer asset was found in the release manifest.")?;

    // On Linux system packages (.deb / .rpm), validate sudo credentials upfront so the user
    // gets immediate password feedback before waiting for a download.
    #[cfg(target_os = "linux")]
    let linux_auth = match kind {
        InstallKind::LinuxDeb | InstallKind::LinuxRpm => {
            Some(crate::installs::privilege::verify_elevation(
                sudo_password,
                "Administrator privileges are required to install the AGY Toolkit update.",
            )?)
        }
        InstallKind::LinuxAppImage => {
            let appimage_path = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .ok_or("APPIMAGE path is not set.")?;
            if crate::installs::privilege::can_unlink_or_replace_in_parent(&appimage_path) {
                None
            } else {
                Some(crate::installs::privilege::verify_elevation(
                    sudo_password,
                    &format!(
                        "Administrator privileges are required to update {}.",
                        appimage_path.display()
                    ),
                )?)
            }
        }
        InstallKind::LinuxUserInstall => {
            let target_exe = resolved_current_exe()
                .ok_or("Could not resolve current AGY Toolkit executable path.")?;
            if crate::installs::privilege::can_unlink_or_replace_in_parent(&target_exe) {
                None
            } else {
                Some(crate::installs::privilege::verify_elevation(
                    sudo_password,
                    &format!(
                        "Administrator privileges are required to update {}.",
                        target_exe.display()
                    ),
                )?)
            }
        }
        _ => None,
    };

    #[cfg(not(target_os = "linux"))]
    let _ = sudo_password;

    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let package_path =
        download_and_verify_asset(app, &manifest.version, platform_key, asset, &cache_dir)?;

    emit_update_progress(
        app,
        "Installing update and restarting…",
        Some(100),
        None,
        None,
        None,
        false,
    );

    RESTART_UPDATE_TRIGGERED.store(true, Ordering::SeqCst);
    if let Ok(mut guard) = pending_exit_update().lock() {
        *guard = None;
    }

    #[cfg(windows)]
    {
        if let Err(err) = apply_windows_nsis_and_restart(app, &package_path) {
            RESTART_UPDATE_TRIGGERED.store(false, Ordering::SeqCst);
            return Err(err);
        }
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        if let Err(err) = apply_linux_and_restart(app, kind, &package_path, linux_auth, sudo_password) {
            RESTART_UPDATE_TRIGGERED.store(false, Ordering::SeqCst);
            return Err(err);
        }
        return Ok(());
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        RESTART_UPDATE_TRIGGERED.store(false, Ordering::SeqCst);
        let _ = package_path;
        Err("Automatic update installation is not supported on this OS.".into())
    }
}

#[cfg(windows)]
fn spawn_windows_nsis_helper(installer_path: &Path, relaunch: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Could not resolve current executable path: {e}"))?;
    let install_dir = current_exe
        .parent()
        .ok_or("Could not resolve installation directory.")?;

    let ps_script = concat!(
        "$p = Get-Process -Id ([int]$env:AGY_UPDATER_PID) -ErrorAction SilentlyContinue; ",
        "if ($p) { $p.WaitForExit(15000) | Out-Null }; ",
        "Start-Sleep -Milliseconds 300; ",
        "$setup = Start-Process -FilePath $env:AGY_UPDATER_INSTALLER ",
        "-ArgumentList @('/S', \"/D=$($env:AGY_UPDATER_DIR)\") -Wait -PassThru; ",
        "if ($setup.ExitCode -eq 0) { ",
        "Remove-Item -LiteralPath $env:AGY_UPDATER_INSTALLER -Force -ErrorAction SilentlyContinue; ",
        "if ($env:AGY_UPDATER_RELAUNCH -eq '1') { Start-Process -FilePath $env:AGY_UPDATER_EXE } ",
        "}"
    );

    Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            ps_script,
        ])
        .env("AGY_UPDATER_PID", std::process::id().to_string())
        .env("AGY_UPDATER_INSTALLER", installer_path)
        .env("AGY_UPDATER_DIR", install_dir)
        .env("AGY_UPDATER_EXE", &current_exe)
        .env("AGY_UPDATER_RELAUNCH", if relaunch { "1" } else { "0" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not launch Windows update helper: {e}"))?;
    Ok(())
}

#[cfg(windows)]
fn apply_windows_nsis_and_restart(app: &AppHandle, installer_path: &Path) -> Result<(), String> {
    spawn_windows_nsis_helper(installer_path, true)?;
    app.exit(0);
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_linux_and_restart(
    app: &AppHandle,
    kind: InstallKind,
    package_path: &Path,
    auth: Option<crate::installs::privilege::AuthMethod>,
    sudo_password: Option<&str>,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    let current_exe = std::env::current_exe()
        .map(|p| {
            let s = p.to_string_lossy();
            s.strip_suffix(" (deleted)")
                .map(PathBuf::from)
                .unwrap_or(p)
        })
        .unwrap_or_else(|_| PathBuf::from("/usr/bin/agy-toolkit"));

    let relaunch_target = match kind {
        InstallKind::LinuxAppImage => {
            let appimage = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .ok_or("APPIMAGE environment variable is missing.")?;
            let _ = fs::set_permissions(package_path, fs::Permissions::from_mode(0o755));
            if let Some(method) = auth {
                crate::installs::privilege::run_elevated_sh(
                    method,
                    sudo_password,
                    r#"install -m 0755 -- "$1" "$2""#,
                    &[package_path.as_os_str(), appimage.as_os_str()],
                    "AppImage update",
                )?;
            } else {
                let staged = appimage.with_extension("AppImage.new");
                fs::copy(package_path, &staged)
                    .map_err(|e| format!("Could not stage updated AppImage: {e}"))?;
                let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755));
                fs::rename(&staged, &appimage)
                    .map_err(|e| format!("Could not replace AppImage: {e}"))?;
            }
            let _ = fs::remove_file(package_path);
            appimage
        }
        InstallKind::LinuxDeb => {
            let method = auth.ok_or("Elevation state missing for .deb update.")?;
            crate::installs::privilege::run_elevated_sh(
                method,
                sudo_password,
                r#"DEBIAN_FRONTEND=noninteractive dpkg -i -- "$1""#,
                &[package_path.as_os_str()],
                "Debian package update",
            )?;
            let _ = fs::remove_file(package_path);
            current_exe
        }
        InstallKind::LinuxRpm => {
            let method = auth.ok_or("Elevation state missing for .rpm update.")?;
            crate::installs::privilege::run_elevated_sh(
                method,
                sudo_password,
                r#"rpm -Uvh --replacepkgs -- "$1""#,
                &[package_path.as_os_str()],
                "RPM package update",
            )?;
            let _ = fs::remove_file(package_path);
            current_exe
        }
        InstallKind::LinuxUserInstall => {
            if let Some(method) = auth {
                crate::installs::privilege::run_elevated_sh(
                    method,
                    sudo_password,
                    r#"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
tar --extract --no-same-owner --no-same-permissions --file "$1" --directory "$tmp"
if [ -f "$tmp/agy-toolkit/agy-toolkit" ]; then
    install -m 0755 -- "$tmp/agy-toolkit/agy-toolkit" "$2"
elif [ -f "$tmp/agy-toolkit" ]; then
    install -m 0755 -- "$tmp/agy-toolkit" "$2"
else
    exit 1
fi
"#,
                    &[package_path.as_os_str(), current_exe.as_os_str()],
                    "User tarball update",
                )?;
                let _ = fs::remove_file(package_path);
            } else {
                apply_linux_user_tarball(package_path, &current_exe)?;
            }
            current_exe
        }
        _ => return Err("Unsupported Linux installation kind for in-place update.".into()),
    };

    let _ = Command::new(&relaunch_target)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(mandatory: bool, min_supported: Option<&str>) -> ReleaseManifest {
        let mut platforms = BTreeMap::new();
        for key in [
            "linux-x86_64-deb",
            "linux-aarch64-deb",
            "windows-x86_64-nsis",
            "windows-aarch64-nsis",
        ] {
            platforms.insert(
                key.into(),
                PlatformAsset {
                    url: "https://github.com/Hiddenioum/agy-toolkit/releases/download/v0.2.0/agy-toolkit-pkg".into(),
                    sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    sig: None,
                },
            );
        }
        ReleaseManifest {
            version: "v0.2.0".into(),
            published_at: Some("2026-12-01T00:00:00Z".into()),
            mandatory,
            min_supported_version: min_supported.map(str::to_owned),
            notes: Some("Improved startup speed and added new diagnostics.".into()),
            platforms,
        }
    }

    #[test]
    fn evaluates_optional_and_mandatory_updates_accurately() {
        let opt = sample_manifest(false, Some("0.1.0"));
        let res_opt = evaluate_manifest("0.1.0", InstallKind::LinuxDeb, &opt).unwrap();
        assert!(res_opt.update_available);
        assert!(!res_opt.mandatory);
        assert!(res_opt.can_self_install);

        let forced_flag = sample_manifest(true, None);
        let res_flag = evaluate_manifest("0.1.5", InstallKind::WindowsNsis, &forced_flag).unwrap();
        assert!(res_flag.update_available);
        assert!(res_flag.mandatory);
        assert!(res_flag.can_self_install);

        let min_cutoff = sample_manifest(false, Some("0.1.5"));
        let res_old = evaluate_manifest("0.1.0", InstallKind::LinuxDeb, &min_cutoff).unwrap();
        assert!(res_old.update_available);
        assert!(res_old.mandatory);

        let res_recent = evaluate_manifest("0.1.5", InstallKind::LinuxDeb, &min_cutoff).unwrap();
        assert!(res_recent.update_available);
        assert!(!res_recent.mandatory);

        let res_same = evaluate_manifest("0.2.0", InstallKind::LinuxDeb, &forced_flag).unwrap();
        assert!(!res_same.update_available);
        assert!(!res_same.mandatory);
    }

    #[test]
    fn verifies_ed25519_release_signatures() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_hex = encode_hex(pair.public_key().as_ref());

        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let payload = signing_payload("0.2.0", "linux-x86_64-deb", sha);
        let sig = pair.sign(payload.as_bytes());
        let sig_hex = encode_hex(sig.as_ref());

        assert!(
            verify_ed25519_signature(&pub_hex, &sig_hex, "v0.2.0", "linux-x86_64-deb", sha).is_ok()
        );
        assert!(
            verify_ed25519_signature(&pub_hex, &sig_hex, "v0.2.1", "linux-x86_64-deb", sha)
                .is_err()
        );
    }

    #[test]
    fn end_to_end_local_http_manifest_redirect_and_sha256_verification() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let cur_ver = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        let next_version = format!("{}.{}.0", cur_ver.major, cur_ver.minor + 1);
        let payload_bytes =
            format!("#!/bin/sh\necho 'AGY Toolkit v{next_version} updated binary'\n").into_bytes();
        let good_sha = encode_hex(&Sha256::digest(&payload_bytes));
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload_for_srv = payload_bytes.clone();
        let sha_for_srv = good_sha.clone();
        let next_for_srv = next_version.clone();

        let server = std::thread::spawn(move || {
            for _ in 0..5 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                        break;
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                match path {
                    "/404.json" => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    }
                    "/optional.json" => {
                        let body = serde_json::json!({
                            "version": next_for_srv,
                            "mandatory": false,
                            "min_supported_version": "0.1.0",
                            "notes": "Optional feature release",
                            "platforms": {
                                "linux-x86_64-appimage": {
                                    "url": format!("http://127.0.0.1:{port}/redirect-pkg"),
                                    "sha256": sha_for_srv,
                                },
                                "linux-aarch64-appimage": {
                                    "url": format!("http://127.0.0.1:{port}/redirect-pkg"),
                                    "sha256": sha_for_srv,
                                },
                                "windows-x86_64-nsis": {
                                    "url": format!("http://127.0.0.1:{port}/redirect-pkg"),
                                    "sha256": sha_for_srv,
                                },
                                "windows-aarch64-nsis": {
                                    "url": format!("http://127.0.0.1:{port}/redirect-pkg"),
                                    "sha256": sha_for_srv,
                                }
                            }
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    "/mandatory.json" => {
                        let body = serde_json::json!({
                            "version": next_for_srv,
                            "mandatory": true,
                            "notes": "Critical security update",
                            "platforms": {
                                "linux-x86_64-appimage": {
                                    "url": format!("http://127.0.0.1:{port}/pkg.AppImage"),
                                    "sha256": sha_for_srv,
                                },
                                "linux-aarch64-appimage": {
                                    "url": format!("http://127.0.0.1:{port}/pkg.AppImage"),
                                    "sha256": sha_for_srv,
                                },
                                "windows-x86_64-nsis": {
                                    "url": format!("http://127.0.0.1:{port}/pkg.AppImage"),
                                    "sha256": sha_for_srv,
                                },
                                "windows-aarch64-nsis": {
                                    "url": format!("http://127.0.0.1:{port}/pkg.AppImage"),
                                    "sha256": sha_for_srv,
                                }
                            }
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    "/redirect-pkg" => {
                        let resp = format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/pkg.AppImage\r\nContent-Length: 0\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    "/pkg.AppImage" => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
                            payload_for_srv.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&payload_for_srv);
                    }
                    _ => {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n");
                    }
                }
            }
        });

        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        std::env::set_var("AGY_TEST_INSTALL_KIND", "appimage");

        // 1. Test 404 (no release published yet) -> graceful Up to date
        std::env::set_var("AGY_TEST_UPDATE_URL", format!("http://127.0.0.1:{port}/404.json"));
        let res_404 = check_for_updates(true).unwrap();
        assert!(!res_404.update_available);

        // 2. Test Optional release -> update_available: true, mandatory: false
        std::env::set_var(
            "AGY_TEST_UPDATE_URL",
            format!("http://127.0.0.1:{port}/optional.json"),
        );
        let res_opt = check_for_updates(true).unwrap();
        assert!(res_opt.update_available);
        assert!(!res_opt.mandatory);
        assert_eq!(res_opt.latest_version, next_version);

        // 3. Test Mandatory release -> update_available: true, mandatory: true
        std::env::set_var(
            "AGY_TEST_UPDATE_URL",
            format!("http://127.0.0.1:{port}/mandatory.json"),
        );
        let res_mand = check_for_updates(true).unwrap();
        assert!(res_mand.update_available);
        assert!(res_mand.mandatory);

        // 4. Test real HTTP 302 redirect + download + SHA-256 verification & tamper guard
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        let mut dl_resp = fetch_with_github_redirects(
            &client,
            &format!("http://127.0.0.1:{port}/redirect-pkg"),
        )
        .unwrap()
        .unwrap();
        let mut received = Vec::new();
        dl_resp.read_to_end(&mut received).unwrap();
        assert_eq!(received, payload_bytes);
        assert_eq!(encode_hex(&Sha256::digest(&received)), good_sha);
        assert_ne!(encode_hex(&Sha256::digest(&received)), bad_sha);

        std::env::remove_var("AGY_TEST_UPDATE_URL");
        std::env::remove_var("AGY_TEST_INSTALL_KIND");
        let _ = server.join();
    }

    #[test]
    fn evaluates_linux_user_install_as_passwordless_self_update() {
        let mut platforms = BTreeMap::new();
        for key in ["linux-x86_64-tarball", "linux-aarch64-tarball"] {
            platforms.insert(
                key.into(),
                PlatformAsset {
                    url: "https://github.com/Hiddenioum/agy-toolkit/releases/download/v9.9.0/agy-toolkit-linux-x64.tar.gz".into(),
                    sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    sig: None,
                },
            );
        }
        let manifest = ReleaseManifest {
            version: "v9.9.0".into(),
            published_at: None,
            mandatory: false,
            min_supported_version: None,
            notes: None,
            platforms,
        };
        let info = evaluate_manifest("0.3.0", InstallKind::LinuxUserInstall, &manifest).unwrap();
        assert!(info.update_available);
        assert!(info.can_self_install);
        assert!(!info.mandatory);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn applies_linux_user_tarball_atomically() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let pkg_root = dir.path().join("pkg-src/agy-toolkit");
        fs::create_dir_all(&pkg_root).unwrap();
        let new_bin = pkg_root.join("agy-toolkit");
        fs::write(&new_bin, b"\x7fELF_updated_binary_payload").unwrap();
        fs::set_permissions(&new_bin, fs::Permissions::from_mode(0o644)).unwrap();

        let archive = dir.path().join("agy-toolkit-linux-x64.tar.gz");
        let status = Command::new("tar")
            .args(["--create", "--gzip", "--file"])
            .arg(&archive)
            .arg("--directory")
            .arg(dir.path().join("pkg-src"))
            .arg("agy-toolkit")
            .env_remove("TAR_OPTIONS")
            .status()
            .unwrap();
        assert!(status.success());

        let target_dir = dir.path().join("installed");
        fs::create_dir_all(&target_dir).unwrap();
        let target_exe = target_dir.join("agy-toolkit");
        fs::write(&target_exe, b"\x7fELF_old_binary").unwrap();

        let fake_home = dir.path().join("home");
        fs::create_dir_all(&fake_home).unwrap();
        apply_linux_user_tarball_with_home(&archive, &target_exe, Some(&fake_home)).unwrap();
        assert_eq!(fs::read(&target_exe).unwrap(), b"\x7fELF_updated_binary_payload");
        let mode = fs::metadata(&target_exe).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        assert!(!archive.exists());
        assert!(fake_home.join(".local/bin/agy-toolkit").symlink_metadata().is_ok());
        assert!(fake_home
            .join(".local/share/applications/AGY Toolkit.desktop")
            .is_file());
    }
}
