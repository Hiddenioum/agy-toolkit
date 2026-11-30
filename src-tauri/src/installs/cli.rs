use super::{download_to_file_with_progress, emit_log, emit_progress, ProgressGuard};
use crate::discovery::{self, Target};
use crate::net;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::Manager;
use url::Url;

const CLI_RELEASES: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
const MAX_CLI_PACKAGE: u64 = 512 * 1024 * 1024;
const LEGACY_CLI_RECEIPT: &str = "cli-installation.json";
const VERSION_CACHE_FILE: &str = "cli-versions.json";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CachedCliEntry {
    size: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    version: String,
}

static MEM_VERSION_CACHE: OnceLock<Mutex<HashMap<String, CachedCliEntry>>> = OnceLock::new();

fn mem_cache() -> &'static Mutex<HashMap<String, CachedCliEntry>> {
    MEM_VERSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Deserialize)]
pub struct CliManifest {
    pub version: String,
    pub url: String,
    pub sha512: String,
}

fn platform_manifest_slug() -> Result<String, String> {
    let mut arch = std::env::consts::ARCH.to_owned();
    if cfg!(windows) {
        arch = std::env::var("PROCESSOR_ARCHITEW6432")
            .or_else(|_| std::env::var("PROCESSOR_ARCHITECTURE"))
            .unwrap_or(arch);
    }
    let arch = match arch.to_ascii_lowercase().as_str() {
        "amd64" | "x86_64" => "amd64",
        "arm64" | "aarch64" => "arm64",
        _ => return Err("Unsupported CLI architecture".into()),
    };
    let os = std::env::consts::OS;
    let suffix = if cfg!(all(target_os = "linux", target_env = "musl")) {
        "_musl"
    } else {
        ""
    };
    Ok(format!("{os}_{arch}{suffix}"))
}

pub fn latest_cli_release() -> Result<CliManifest, String> {
    let slug = platform_manifest_slug()?;
    let url = format!("{CLI_RELEASES}/{slug}.json");
    let response = net::http_client()?
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("Could not read the official CLI release: {error}"))?;

    let mut body = Vec::new();
    response
        .take(16_385)
        .read_to_end(&mut body)
        .map_err(|error| error.to_string())?;
    if body.len() > 16_384 {
        return Err("The CLI release manifest was unexpectedly large.".into());
    }
    let manifest: CliManifest = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    let _ = semver::Version::parse(&manifest.version).map_err(|error| error.to_string())?;
    if manifest.sha512.len() != 128
        || !manifest.sha512.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Invalid SHA-512 checksum in CLI manifest.".into());
    }
    Ok(manifest)
}

pub fn latest_cli_version() -> Result<String, String> {
    Ok(latest_cli_release()?.version)
}

fn official_cli_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str() == Some("storage.googleapis.com")
        && url.path().starts_with("/antigravity-public/antigravity-cli/")
}

fn companion_real(path: &Path) -> PathBuf {
    crate::patches::real_binary_path(path)
}

fn effective_cli_binary(path: &Path) -> &Path {
    // Callers pass a buffer when needed; helper below returns PathBuf.
    path
}

fn resolve_real_or_self(path: &Path) -> PathBuf {
    let real = companion_real(path);
    if real.is_file() {
        real
    } else {
        effective_cli_binary(path).to_owned()
    }
}

fn is_gemini_shared_agent_cli(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == ".gemini")
}

fn lock_cli_operations(directory: &Path) -> Result<File, String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("cli.lock"))
        .map_err(|error| error.to_string())?;
    lock.try_lock()
        .map_err(|error| format!("Another CLI operation is already running: {error}"))?;
    Ok(lock)
}

fn stage_verified_cli_binary(
    app: &tauri::AppHandle,
    work_dir: &Path,
    manifest: &CliManifest,
) -> Result<PathBuf, String> {
    let url = Url::parse(&manifest.url).map_err(|_| "Invalid CLI package URL in manifest.")?;
    let is_tar_gz = url.path().ends_with(".tar.gz");
    let payload = work_dir.join(if is_tar_gz { "cli.tar.gz" } else { "cli.bin" });

    let actual_sha512 = download_to_file_with_progress(
        app,
        Target::Cli,
        &url,
        &payload,
        MAX_CLI_PACKAGE,
        official_cli_url,
    )?;

    if !actual_sha512.eq_ignore_ascii_case(&manifest.sha512) {
        return Err("Security check failed: downloaded CLI package SHA-512 checksum mismatch.".into());
    }

    let binary = if is_tar_gz {
        emit_progress(app, Target::Cli, "Extracting CLI binary…", Some(96), None, None, None);
        let extract_dir = work_dir.join("extract");
        fs::create_dir_all(&extract_dir).map_err(|e| e.to_string())?;
        let mut cmd = Command::new("tar");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd
            .args(["-xzf"])
            .arg(&payload)
            .arg("-C")
            .arg(&extract_dir)
            .arg("antigravity")
            .env_remove("TAR_OPTIONS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("Could not run tar to extract CLI: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "Could not extract CLI archive: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let extracted = extract_dir.join("antigravity");
        if !extracted.is_file() {
            return Err("Extracted CLI archive did not contain 'antigravity' binary.".into());
        }
        extracted
    } else {
        payload
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("Could not mark CLI executable: {e}"))?;
    }

    Ok(binary)
}

fn write_binary_in_place(
    staged_binary: &Path,
    destination: &Path,
    #[cfg(target_os = "linux")] sudo_password: Option<&str>,
    #[cfg(target_os = "linux")] auth_method: Option<super::privilege::AuthMethod>,
) -> Result<(), String> {
    let parent = destination
        .parent()
        .ok_or("Invalid CLI destination path.")?;

    #[cfg(target_os = "linux")]
    if let Some(method) = auth_method {
        let script = r#"
mkdir -p "$2"
cp -f "$1" "$3.agy-new.$$"
chmod 0755 "$3.agy-new.$$"
mv -f "$3.agy-new.$$" "$3"
"#;
        return super::privilege::run_elevated_sh(
            method,
            sudo_password,
            script,
            &[
                staged_binary.as_os_str(),
                parent.as_os_str(),
                destination.as_os_str(),
            ],
            "CLI installation",
        );
    }

    fs::create_dir_all(parent)
        .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("Could not write in {}: {e}", parent.display()))?;
    let mut src = File::open(staged_binary).map_err(|e| e.to_string())?;
    std::io::copy(&mut src, &mut tmp).map_err(|e| e.to_string())?;
    tmp.flush().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    tmp.persist(destination)
        .map_err(|e| format!("Could not place CLI at {}: {}", destination.display(), e.error))?;
    Ok(())
}

pub fn install_cli(
    app: &tauri::AppHandle,
    sudo_password: Option<String>,
) -> Result<String, String> {
    let _guard = ProgressGuard::new(app, Target::Cli);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let cache_dir = app.path().app_cache_dir().ok();
    let _lock = lock_cli_operations(&data_dir)?;

    if discovery::scan().iter().any(|entry| entry.target == Target::Cli) {
        return Err("Antigravity CLI is already installed. Use Update to upgrade it.".into());
    }

    let destination = discovery::default_cli_path()
        .filter(|path| path.is_absolute())
        .ok_or("Default CLI installation path could not be determined.")?;

    #[cfg(target_os = "linux")]
    let auth_method = {
        let parent = destination
            .parent()
            .ok_or("Invalid default CLI directory.")?;
        let existing_ancestor = parent.ancestors().find(|p| p.exists());
        if existing_ancestor.is_some_and(|dir| !super::privilege::is_dir_writable(dir)) {
            Some(super::privilege::verify_elevation(
                sudo_password.as_deref(),
                &format!("Administrator privileges are required to install CLI into {}.", parent.display()),
            )?)
        } else {
            None
        }
    };
    #[cfg(not(target_os = "linux"))]
    let _ = &sudo_password;

    emit_progress(app, Target::Cli, "Checking latest CLI release…", Some(0), None, None, None);
    let manifest = latest_cli_release()?;
    emit_log(
        app,
        format!("Downloading Antigravity CLI v{}…", manifest.version),
        "info",
    );

    let work = tempfile::tempdir_in(&data_dir).map_err(|e| e.to_string())?;
    let staged = stage_verified_cli_binary(app, work.path(), &manifest)?;

    emit_progress(app, Target::Cli, "Installing CLI binary…", Some(98), None, None, None);
    write_binary_in_place(
        &staged,
        &destination,
        #[cfg(target_os = "linux")]
        sudo_password.as_deref(),
        #[cfg(target_os = "linux")]
        auth_method,
    )?;

    // Run native CLI shell setup (`agy install`) best-effort so PATH is configured cleanly.
    let mut setup_cmd = Command::new(&destination);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        setup_cmd.creation_flags(0x0800_0000);
    }
    let _ = setup_cmd
        .arg("install")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let snap = crate::patches::snapshot_for_target(Target::Cli);
    for warn in crate::patches::restore_for_target(Target::Cli, &snap, sudo_password.as_deref()) {
        emit_log(app, warn, "warn");
    }

    invalidate_version_cache(&destination, cache_dir.as_deref());
    let version = cli_version_cached(&destination, cache_dir.as_deref())
        .unwrap_or_else(|_| manifest.version.clone());
    Ok(format!("Installed Antigravity CLI v{version}"))
}

pub fn update_cli(
    app: &tauri::AppHandle,
    path: Option<String>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    let _guard = ProgressGuard::new(app, Target::Cli);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let cache_dir = app.path().app_cache_dir().ok();
    let _lock = lock_cli_operations(&data_dir)?;

    let installed = discovery::scan();
    let target_entry = installed
        .iter()
        .find(|item| {
            item.target == Target::Cli
                && path.as_deref().map_or(true, |wanted| item.path == wanted)
        })
        .or_else(|| installed.iter().find(|item| item.target == Target::Cli))
        .ok_or("No Antigravity CLI installation was found to update.")?;

    let cli_path = PathBuf::from(&target_entry.path);
    let real_companion = companion_real(&cli_path);
    // If proxy wrapper is active (`agy.real` exists), update `agy.real` directly so wrapper stays intact!
    let binary_target = if real_companion.is_file() {
        real_companion
    } else {
        cli_path.clone()
    };

    #[cfg(target_os = "linux")]
    let auth_method = if !super::privilege::can_unlink_or_replace_in_parent(&binary_target)
        || !super::privilege::is_tree_writable_by_user(&binary_target)
    {
        Some(super::privilege::verify_elevation(
            sudo_password.as_deref(),
            &format!(
                "Administrator privileges are required to update {}.",
                cli_path.display()
            ),
        )?)
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let _ = &sudo_password;

    emit_progress(app, Target::Cli, "Checking latest CLI release…", Some(0), None, None, None);
    let manifest = latest_cli_release()?;
    emit_log(
        app,
        format!(
            "Updating Antigravity CLI at {} to v{}…",
            cli_path.display(),
            manifest.version
        ),
        "info",
    );

    let patch_snapshot = crate::patches::snapshot_for_target(Target::Cli);

    let work = tempfile::tempdir_in(&data_dir).map_err(|e| e.to_string())?;
    let staged = stage_verified_cli_binary(app, work.path(), &manifest)?;

    emit_progress(app, Target::Cli, "Replacing CLI binary…", Some(98), None, None, None);
    write_binary_in_place(
        &staged,
        &binary_target,
        #[cfg(target_os = "linux")]
        sudo_password.as_deref(),
        #[cfg(target_os = "linux")]
        auth_method,
    )?;

    if patch_snapshot.region_enabled {
        let _ = crate::patches::set_region_patch(
            Target::Cli,
            true,
            false,
            sudo_password.as_deref(),
        );
    }

    invalidate_version_cache(&cli_path, cache_dir.as_deref());
    let version = cli_version_cached(&cli_path, cache_dir.as_deref())
        .unwrap_or_else(|_| manifest.version.clone());
    Ok(format!("Updated Antigravity CLI to v{version}"))
}

pub fn uninstall_cli(
    app: &tauri::AppHandle,
    path: Option<String>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let cache_dir = app.path().app_cache_dir().ok();
    let _lock = lock_cli_operations(&data_dir)?;

    let installed: Vec<PathBuf> = discovery::scan()
        .into_iter()
        .filter(|item| item.target == Target::Cli)
        .filter(|item| path.as_deref().map_or(true, |wanted| item.path == wanted))
        .map(|item| PathBuf::from(item.path))
        .filter(|p| !is_gemini_shared_agent_cli(p))
        .collect();

    if installed.is_empty() {
        return Err("No standalone Antigravity CLI installation was found.".into());
    }

    let mut files_to_remove = Vec::new();
    for bin in &installed {
        files_to_remove.push(bin.clone());
        let real = companion_real(bin);
        if real.exists() {
            files_to_remove.push(real);
        }
    }

    #[cfg(target_os = "linux")]
    {
        let needs_root = files_to_remove
            .iter()
            .any(|f| !super::privilege::can_unlink_or_replace_in_parent(f));
        if needs_root {
            let target_display = files_to_remove[0].display().to_string();
            let method = super::privilege::verify_elevation(
                sudo_password.as_deref(),
                &format!("Administrator privileges are required to remove {target_display}."),
            )?;
            let os_args: Vec<&std::ffi::OsStr> =
                files_to_remove.iter().map(|p| p.as_os_str()).collect();
            super::privilege::run_elevated_sh(
                method,
                sudo_password.as_deref(),
                r#"rm -f -- "$@""#,
                &os_args,
                "CLI uninstall",
            )?;
        } else {
            for file in &files_to_remove {
                if file.exists() {
                    fs::remove_file(file)
                        .map_err(|e| format!("Could not remove {}: {e}", file.display()))?;
                }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = &sudo_password;
        for file in &files_to_remove {
            if file.exists() {
                fs::remove_file(file)
                    .map_err(|e| format!("Could not remove {}: {e}", file.display()))?;
            }
        }
    }

    let _ = fs::remove_file(data_dir.join(LEGACY_CLI_RECEIPT));
    for bin in &installed {
        invalidate_version_cache(bin, cache_dir.as_deref());
    }
    Ok("Uninstalled Antigravity CLI".into())
}

fn file_signature(path: &Path) -> Option<(u64, u64, u32)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), modified.as_secs(), modified.subsec_nanos()))
}

fn load_disk_version_cache(cache_dir: &Path) -> HashMap<String, CachedCliEntry> {
    let file = cache_dir.join(VERSION_CACHE_FILE);
    fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_disk_version_cache(cache_dir: &Path, map: &HashMap<String, CachedCliEntry>) {
    if fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(map) {
        let _ = fs::write(cache_dir.join(VERSION_CACHE_FILE), bytes);
    }
}

pub(crate) fn invalidate_version_cache(path: &Path, cache_dir: Option<&Path>) {
    let key = path.to_string_lossy().into_owned();
    if let Ok(mut guard) = mem_cache().lock() {
        guard.remove(&key);
        if let Some(dir) = cache_dir {
            save_disk_version_cache(dir, &guard);
        }
    }
}

pub(crate) fn cli_version_cached(path: &Path, cache_dir: Option<&Path>) -> Result<String, String> {
    let target_bin = resolve_real_or_self(path);
    let key = path.to_string_lossy().into_owned();

    if let Some((size, mtime_secs, mtime_nanos)) = file_signature(&target_bin) {
        if let Ok(mut guard) = mem_cache().lock() {
            if guard.is_empty() {
                if let Some(dir) = cache_dir {
                    *guard = load_disk_version_cache(dir);
                }
            }
            if let Some(entry) = guard.get(&key) {
                if entry.size == size
                    && entry.mtime_secs == mtime_secs
                    && entry.mtime_nanos == mtime_nanos
                {
                    return Ok(entry.version.clone());
                }
            }
        }

        let version = cli_version(&target_bin)?;
        if let Ok(mut guard) = mem_cache().lock() {
            guard.insert(
                key,
                CachedCliEntry {
                    size,
                    mtime_secs,
                    mtime_nanos,
                    version: version.clone(),
                },
            );
            if let Some(dir) = cache_dir {
                save_disk_version_cache(dir, &guard);
            }
        }
        return Ok(version);
    }

    cli_version(&target_bin)
}

pub(crate) fn cli_version(path: &Path) -> Result<String, String> {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not check CLI version: {error}"))?;
    let started = Instant::now();
    loop {
        if child.try_wait().map_err(|error| error.to_string())?.is_some() {
            let output = child.wait_with_output().map_err(|error| error.to_string())?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let raw = stdout.trim();
            let token = raw.split_whitespace().last().unwrap_or(raw);
            let version = token.strip_prefix('v').unwrap_or(token);
            if output.status.success()
                && version.len() <= 64
                && version.contains('.')
                && version.starts_with(|character: char| character.is_ascii_digit())
                && version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte))
            {
                return Ok(version.into());
            }
            return Err("CLI did not return a valid version number".into());
        }
        if started.elapsed() >= Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("CLI version check timed out".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_real_binary_when_proxy_wrapper_exists() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agy");
        let real = dir.path().join("agy.real");
        fs::write(&bin, "#!/usr/bin/env bash\n").unwrap();
        assert_eq!(resolve_real_or_self(&bin), bin);
        fs::write(&real, b"\x7fELF").unwrap();
        assert_eq!(resolve_real_or_self(&bin), real);
    }

    #[test]
    fn protects_shared_gemini_agent_binary_from_standalone_uninstall_filter() {
        assert!(is_gemini_shared_agent_cli(Path::new("/home/user/.gemini/bin/agy")));
        assert!(!is_gemini_shared_agent_cli(Path::new("/home/user/.local/bin/agy")));
    }
}
