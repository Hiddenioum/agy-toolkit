use super::{
    download_to_file_with_progress, emit_log, emit_progress, DesktopAction, ProgressGuard,
    ERR_TARGET_RUNNING,
};
use crate::discovery::{self, Target};
use crate::releases;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs, thread};
use tauri::Manager;
use url::Url;

const MAX_INSTALLER: u64 = 600 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) fn action(
    app: &tauri::AppHandle,
    target: Target,
    op: DesktopAction,
    requested_path: Option<&str>,
    close_running: bool,
) -> Result<String, String> {
    let name = match target {
        Target::App => "Antigravity",
        Target::Ide => "Antigravity IDE",
        _ => return Err("Select Antigravity or Antigravity IDE.".into()),
    };
    let (data, _lock) = lock_operations(app)?;

    let scanned = discovery::scan();
    let existing = scanned
        .iter()
        .find(|item| {
            item.target == target && requested_path.map_or(true, |wanted| item.path == wanted)
        })
        .or_else(|| scanned.iter().find(|item| item.target == target));

    match op {
        DesktopAction::Remove => {
            let inst = existing.ok_or_else(|| format!("{name} is not installed."))?;
            let path = PathBuf::from(&inst.path);
            ensure_stopped(&path, name, close_running)?;
            uninstall_path(app, &path, name)
        }
        DesktopAction::Install => {
            if existing.is_some() {
                return Err(format!("{name} is already installed. Use Update to upgrade it."));
            }
            let _guard = ProgressGuard::new(app, target);
            install_or_update(app, &data, target, name, None)
        }
        DesktopAction::Update => {
            let inst = existing.ok_or_else(|| format!("{name} is not installed yet."))?;
            let path = PathBuf::from(&inst.path);
            ensure_stopped(&path, name, close_running)?;
            let _guard = ProgressGuard::new(app, target);
            install_or_update(app, &data, target, name, Some(&path))
        }
    }
}

fn powershell_path() -> Result<PathBuf, String> {
    let system = PathBuf::from(
        env::var_os("SystemRoot").ok_or("Windows system directory is unavailable.")?,
    );
    Ok(system.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
}

fn ensure_stopped(path: &Path, display_name: &str, close_running: bool) -> Result<(), String> {
    let Ok(ps) = powershell_path() else {
        return Ok(());
    };
    let check_cmd = Command::new(&ps)
        .creation_flags(CREATE_NO_WINDOW)
        .env("AGY_TARGET_DIR", path)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "$dir = [System.IO.Path]::GetFullPath($env:AGY_TARGET_DIR).TrimEnd('\\') + '\\'; ",
                "$procs = @(Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($dir, [System.StringComparison]::OrdinalIgnoreCase) }); ",
                "if ($procs.Count -gt 0) { exit 10 } else { exit 0 }"
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let is_running = check_cmd.is_ok_and(|s| s.code() == Some(10));
    if !is_running {
        return Ok(());
    }
    if !close_running {
        return Err(format!("{ERR_TARGET_RUNNING}{display_name}"));
    }

    let _ = Command::new(&ps)
        .creation_flags(CREATE_NO_WINDOW)
        .env("AGY_TARGET_DIR", path)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "$dir = [System.IO.Path]::GetFullPath($env:AGY_TARGET_DIR).TrimEnd('\\') + '\\'; ",
                "Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($dir, [System.StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force -ErrorAction SilentlyContinue"
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    thread::sleep(Duration::from_millis(400));
    Ok(())
}

fn official_windows_installer(url: &Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !url.path().ends_with(".exe")
    {
        return false;
    }
    match url.host_str() {
        Some("storage.googleapis.com") => {
            url.path().starts_with("/antigravity-public/antigravity-hub/")
        }
        Some("edgedl.me.gvt1.com") => {
            url.path().starts_with("/edgedl/release2/j0qc3/antigravity/stable/")
        }
        _ => false,
    }
}

fn install_or_update(
    app: &tauri::AppHandle,
    data: &Path,
    target: Target,
    name: &str,
    existing_path: Option<&Path>,
) -> Result<String, String> {
    emit_progress(app, target, "Checking latest release…", Some(0), None, None, None);
    let release = releases::desktop_release(target)?;
    let snapshot = existing_path.map(|_| crate::patches::snapshot_for_target(target));

    let temp = tempfile::tempdir_in(data).map_err(|error| error.to_string())?;
    let installer = temp.path().join(format!("{name} Setup.exe"));
    download_to_file_with_progress(
        app,
        target,
        &release.url,
        &installer,
        MAX_INSTALLER,
        official_windows_installer,
    )?;

    emit_progress(app, target, "Running official installer…", Some(96), None, None, None);
    run_google_executable(&installer, "Installer", existing_path)?;

    if let Some(ref snap) = snapshot {
        for warn in crate::patches::restore_for_target(target, snap, None) {
            emit_log(app, warn, "warn");
        }
    }

    for _ in 0..12 {
        if let Some(installation) = discovery::scan()
            .into_iter()
            .find(|installation| installation.target == target)
        {
            let version = installation.version.unwrap_or(release.version);
            return Ok(format!(
                "{} {name} v{version}",
                if existing_path.is_some() {
                    "Updated"
                } else {
                    "Installed"
                }
            ));
        }
        thread::sleep(Duration::from_millis(500));
    }
    Err(format!(
        "Installer finished, but Toolkit could not locate {name}."
    ))
}

fn uninstall_path(app: &tauri::AppHandle, path: &Path, name: &str) -> Result<String, String> {
    if let Some(binary) = registered_uninstaller(path) {
        run_google_executable(&binary, "Uninstaller", None)?;
    } else if path.is_dir() {
        fs::remove_dir_all(path)
            .map_err(|e| format!("Could not remove {}: {e}", path.display()))?;
    }
    remove_windows_shortcuts_pointing_to(path);

    if discovery::desktop_installation(path).is_some() {
        return Err(
            "The installation is still present. It may need a restart or the uninstaller was canceled.".into(),
        );
    }
    emit_log(
        app,
        format!("Removed {name} (user settings and profiles kept)."),
        "ok",
    );
    Ok(format!("Uninstalled {name}"))
}

fn remove_windows_shortcuts_pointing_to(path: &Path) {
    let Ok(ps) = powershell_path() else {
        return;
    };
    let _ = Command::new(ps)
        .creation_flags(CREATE_NO_WINDOW)
        .env("AGY_TARGET_DIR", path)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "$dir = [System.IO.Path]::GetFullPath($env:AGY_TARGET_DIR).TrimEnd('\\') + '\\'; ",
                "$sh = New-Object -ComObject WScript.Shell; ",
                "$roots = @([Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('Desktop')); ",
                "foreach ($r in $roots) { ",
                "  if (Test-Path -LiteralPath $r) { ",
                "    Get-ChildItem -LiteralPath $r -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue | ForEach-Object { ",
                "      try { $t = $sh.CreateShortcut($_.FullName).TargetPath; if ($t -and $t.StartsWith($dir, [System.StringComparison]::OrdinalIgnoreCase)) { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue } } catch {} ",
                "    } ",
                "  } ",
                "}"
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn registered_uninstaller(installation: &Path) -> Option<PathBuf> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };
    use winreg::RegKey;

    let root = installation.canonicalize().ok()?;
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let Ok(keys) = RegKey::predef(hive).open_subkey_with_flags(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
                KEY_READ | view,
            ) else {
                continue;
            };
            for name in keys.enum_keys().flatten() {
                let Ok(entry) = keys.open_subkey(name) else {
                    continue;
                };
                let Ok(display) = entry.get_value::<String, _>("DisplayName") else {
                    continue;
                };
                if !display.to_ascii_lowercase().starts_with("antigravity") {
                    continue;
                }
                let Ok(value) = entry.get_value::<String, _>("UninstallString") else {
                    continue;
                };
                let raw = value.trim();
                let exe_str = if let Some(quoted) = raw.strip_prefix('"') {
                    quoted.split_once('"').map(|(p, _)| p).unwrap_or(raw)
                } else {
                    raw.split_whitespace().next().unwrap_or(raw)
                };
                let binary = PathBuf::from(exe_str);
                if !binary.is_absolute()
                    || !binary
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
                {
                    continue;
                }
                let Ok(resolved) = binary.canonicalize() else {
                    continue;
                };
                if resolved.starts_with(&root) && resolved.is_file() {
                    return Some(binary);
                }
            }
        }
    }
    None
}

fn lock_operations(app: &tauri::AppHandle) -> Result<(PathBuf, fs::File), String> {
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    fs::create_dir_all(&data).map_err(|error| error.to_string())?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join("desktop-install.lock"))
        .map_err(|error| error.to_string())?;
    lock.try_lock()
        .map_err(|error| format!("Could not lock desktop operations: {error}"))?;
    Ok((data, lock))
}

fn run_google_executable(
    binary: &Path,
    action: &str,
    existing_dir: Option<&Path>,
) -> Result<(), String> {
    let powershell = powershell_path()?;
    let mut cmd = Command::new(powershell);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .env("AGY_TOOLKIT_SETUP", binary);
    if let Some(dir) = existing_dir {
        cmd.env("AGY_TOOLKIT_DIR", dir);
    }
    let execution = cmd
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "$ErrorActionPreference = 'Stop'; ",
                "$setup = $env:AGY_TOOLKIT_SETUP; ",
                "$signature = Get-AuthenticodeSignature -LiteralPath $setup; ",
                "if ($signature.Status -ne 'Valid' -or ",
                "$signature.SignerCertificate.GetNameInfo('SimpleName', $false) -ne 'Google LLC') ",
                "{ throw 'The executable has no valid Google LLC signature.' }; ",
                "if ($env:AGY_TOOLKIT_DIR) { ",
                "  $arg = '/DIR=\"' + $env:AGY_TOOLKIT_DIR + '\"'; ",
                "  $process = Start-Process -FilePath $setup -ArgumentList $arg -Wait -PassThru ",
                "} else { ",
                "  $process = Start-Process -FilePath $setup -Wait -PassThru ",
                "}; ",
                "exit $process.ExitCode"
            ),
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Could not launch {action}: {error}"))?;
    if execution.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(if execution.stderr.is_empty() {
        &execution.stdout
    } else {
        &execution.stderr
    });
    let detail: String = detail.trim().chars().take(320).collect();
    if detail.is_empty() {
        Err(format!("{action} exited with {}.", execution.status))
    } else {
        Err(format!("{action} failed: {detail}"))
    }
}
