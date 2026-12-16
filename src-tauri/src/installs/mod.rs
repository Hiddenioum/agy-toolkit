pub mod cli;
pub mod downloader;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
pub mod privilege;
#[cfg(windows)]
mod windows;

use crate::discovery::{self, Installation, Target};
use crate::net;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tauri::Emitter;
use url::Url;

const EXTENSION: &str = "google.google-antigravity";
pub const ERR_TARGET_RUNNING: &str = "TARGET_RUNNING:";

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopAction {
    Install,
    Update,
    Remove,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgressEvent {
    pub target: Target,
    pub phase: String,
    pub percent: Option<u8>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub speed_bps: Option<u64>,
    pub done: bool,
}

pub fn emit_progress(
    app: &tauri::AppHandle,
    target: Target,
    phase: impl Into<String>,
    percent: Option<u8>,
    downloaded_bytes: Option<u64>,
    total_bytes: Option<u64>,
    speed_bps: Option<u64>,
) {
    let _ = app.emit(
        "install-progress",
        InstallProgressEvent {
            target,
            phase: phase.into(),
            percent,
            downloaded_bytes,
            total_bytes,
            speed_bps,
            done: false,
        },
    );
}

pub fn clear_progress(app: &tauri::AppHandle, target: Target) {
    let _ = app.emit(
        "install-progress",
        InstallProgressEvent {
            target,
            phase: String::new(),
            percent: None,
            downloaded_bytes: None,
            total_bytes: None,
            speed_bps: None,
            done: true,
        },
    );
}

pub(crate) struct ProgressGuard {
    app: tauri::AppHandle,
    target: Target,
}

impl ProgressGuard {
    pub fn new(app: &tauri::AppHandle, target: Target) -> Self {
        Self {
            app: app.clone(),
            target,
        }
    }
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        clear_progress(&self.app, self.target);
    }
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn download_to_file_with_progress(
    app: &tauri::AppHandle,
    target: Target,
    initial_url: &Url,
    dest: &Path,
    max_bytes: u64,
    allow_url: impl Fn(&Url) -> bool + Sync,
) -> Result<String, String> {
    downloader::download_resilient(app, target, initial_url, dest, max_bytes, allow_url)
}

pub fn manage_desktop(
    app: &tauri::AppHandle,
    target: Target,
    action: DesktopAction,
    path: Option<String>,
    close_running: bool,
    sudo_password: Option<String>,
) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        return linux::action(
            app,
            target,
            action,
            path.as_deref(),
            close_running,
            sudo_password.as_deref(),
        );
    }
    #[cfg(windows)]
    {
        let _ = sudo_password;
        return windows::action(app, target, action, path.as_deref(), close_running);
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (app, target, action, path, close_running, sudo_password);
        Err("Desktop installation management is unsupported on this OS.".into())
    }
}

#[derive(Clone, Serialize)]
struct TerminalLogEvent {
    message: String,
    level: &'static str,
}

pub fn emit_log(app: &tauri::AppHandle, message: impl Into<String>, level: &'static str) {
    let text = message.into();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let _ = app.emit(
        "terminal-log",
        TerminalLogEvent {
            message: trimmed.to_owned(),
            level,
        },
    );
}

pub(crate) fn apply_system_proxy_env(command: &mut Command) {
    if let Some(proxy_url) = net::system_proxy_url() {
        for var in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            command.env(var, &proxy_url);
        }
        command.env("NO_PROXY", "localhost,127.0.0.1,::1");
        command.env("no_proxy", "localhost,127.0.0.1,::1");
    }
}

pub(crate) fn run_streaming(
    app: &tauri::AppHandle,
    command: &mut Command,
    action: &str,
    timeout: Duration,
) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Could not start {action}: {error}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let app_out = app.clone();
    let app_err = app.clone();

    let out_thread = std::thread::spawn(move || {
        let mut last = String::new();
        if let Some(pipe) = stdout {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let clean = strip_ansi(&line);
                if !clean.trim().is_empty() {
                    emit_log(&app_out, &clean, "info");
                    last = clean;
                }
            }
        }
        last
    });

    let err_thread = std::thread::spawn(move || {
        let mut last = String::new();
        if let Some(pipe) = stderr {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let clean = strip_ansi(&line);
                if !clean.trim().is_empty() {
                    emit_log(&app_err, &clean, "warn");
                    last = clean;
                }
            }
        }
        last
    });

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{action} timed out after {}s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(80));
    };

    let last_out = out_thread.join().unwrap_or_default();
    let last_err = err_thread.join().unwrap_or_default();

    if status.success() {
        return Ok(());
    }
    let detail = if !last_err.is_empty() { last_err } else { last_out };
    let snippet: String = detail.trim().chars().take(400).collect();
    Err(format!("{action} failed ({status}): {snippet}"))
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        if c == '\r' {
            continue;
        }
        out.push(c);
    }
    out
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionAction {
    Install,
    Update,
    Remove,
}

pub fn manage_extension(app: &tauri::AppHandle, action: ExtensionAction) -> Result<String, String> {
    let _guard = ProgressGuard::new(app, Target::Extension);
    let snapshot = if matches!(action, ExtensionAction::Update) {
        Some(crate::patches::snapshot_for_target(Target::Extension))
    } else {
        None
    };

    let (args, phase, success): (&[&str], &str, &str) = match action {
        ExtensionAction::Install => (
            &["--install-extension", EXTENSION],
            "Installing extension in VS Code…",
            "Installed VS Code Extension",
        ),
        ExtensionAction::Update => (
            &["--install-extension", EXTENSION, "--force"],
            "Updating extension in VS Code…",
            "Updated VS Code Extension",
        ),
        ExtensionAction::Remove => (
            &["--uninstall-extension", EXTENSION],
            "Removing extension from VS Code…",
            "Uninstalled VS Code Extension",
        ),
    };

    emit_progress(app, Target::Extension, phase, None, None, None, None);
    let mut command = vscode_command()?;
    apply_system_proxy_env(&mut command);
    command.args(args);
    run_streaming(app, &mut command, "VS Code", Duration::from_secs(180))?;

    if let Some(snap) = snapshot {
        for warn in crate::patches::restore_for_target(Target::Extension, &snap, None) {
            emit_log(app, warn, "warn");
        }
    }
    Ok(success.into())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_windows_vscode_cli_js(root: &Path, cmd_script_name: &str) -> Option<PathBuf> {
    let cmd_file = root.join("bin").join(cmd_script_name);
    if let Ok(script) = std::fs::read_to_string(&cmd_file) {
        for marker in ["%~dp0..\\", "%~dp0../"] {
            let mut rest = script.as_str();
            while let Some((_, after)) = rest.split_once(marker) {
                let end = after.find(['"', '\r', '\n']).unwrap_or(after.len());
                let rel_raw = after[..end].trim();
                if rel_raw.to_ascii_lowercase().ends_with("cli.js") {
                    let mut candidate = root.to_path_buf();
                    for part in rel_raw.split(['\\', '/']).filter(|s| !s.is_empty()) {
                        candidate.push(part);
                    }
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
                rest = &after[end..];
            }
        }
    }

    let direct = root.join("resources").join("app").join("out").join("cli.js");
    if direct.is_file() {
        return Some(direct);
    }

    let entries = std::fs::read_dir(root).ok()?;
    let mut versioned: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let sub = entry.path();
            if !sub.is_dir() {
                return None;
            }
            let cli = sub.join("resources").join("app").join("out").join("cli.js");
            if !cli.is_file() {
                return None;
            }
            let mtime = cli
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((mtime, cli))
        })
        .collect();
    versioned.sort_by(|a, b| b.0.cmp(&a.0));
    versioned.into_iter().next().map(|(_, p)| p)
}

#[cfg(windows)]
fn collect_windows_vscode_roots(insiders_first: bool, path_dirs: &[PathBuf]) -> Vec<PathBuf> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };
    use winreg::RegKey;

    let mut roots = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !roots.contains(&p) {
            roots.push(p);
        }
    };

    let folder_names: &[&str] = if insiders_first {
        &["Microsoft VS Code Insiders", "Microsoft VS Code"]
    } else {
        &["Microsoft VS Code", "Microsoft VS Code Insiders"]
    };

    for variable in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(directory) = std::env::var_os(variable) {
            let mut base = PathBuf::from(directory);
            if variable == "LOCALAPPDATA" {
                base.push("Programs");
            }
            for folder in folder_names {
                push_unique(base.join(folder));
            }
        }
    }

    if let Some(home) = user_home_dir() {
        let scoop = home.join("scoop").join("apps");
        let scoop_names: &[&str] = if insiders_first {
            &["vscode-insiders", "vscode"]
        } else {
            &["vscode", "vscode-insiders"]
        };
        for pkg in scoop_names {
            push_unique(scoop.join(pkg).join("current"));
        }
    }

    for dir in path_dirs {
        for anc in dir.ancestors().take(3) {
            push_unique(anc.to_path_buf());
        }
    }

    let app_path_exes: &[&str] = if insiders_first {
        &["Code - Insiders.exe", "Code.exe"]
    } else {
        &["Code.exe", "Code - Insiders.exe"]
    };

    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let predef = RegKey::predef(hive);
            let flags = KEY_READ | view;
            for exe in app_path_exes {
                if let Ok(sub) = predef.open_subkey_with_flags(
                    format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}"),
                    flags,
                ) {
                    if let Ok(val) = sub.get_value::<String, _>("") {
                        let clean = PathBuf::from(val.trim().trim_matches('"'));
                        if let Some(parent) = clean.parent() {
                            push_unique(parent.to_path_buf());
                        }
                    }
                    if let Ok(p) = sub.get_value::<String, _>("Path") {
                        push_unique(PathBuf::from(p.trim().trim_matches('"')));
                    }
                }
            }
            let Ok(uninst) = predef.open_subkey_with_flags(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
                flags,
            ) else {
                continue;
            };
            for key_name in uninst.enum_keys().flatten() {
                let Ok(entry) = uninst.open_subkey_with_flags(&key_name, flags) else {
                    continue;
                };
                let Ok(display) = entry.get_value::<String, _>("DisplayName") else {
                    continue;
                };
                if !display
                    .to_ascii_lowercase()
                    .contains("visual studio code")
                {
                    continue;
                }
                if let Ok(loc) = entry.get_value::<String, _>("InstallLocation") {
                    push_unique(PathBuf::from(loc.trim().trim_matches('"')));
                }
                if let Ok(icon) = entry.get_value::<String, _>("DisplayIcon") {
                    let clean = icon
                        .trim()
                        .trim_matches('"')
                        .split(',')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"');
                    if let Some(parent) = Path::new(clean).parent() {
                        push_unique(parent.to_path_buf());
                    }
                }
            }
        }
    }

    roots
}

fn vscode_command() -> Result<Command, String> {
    let paths = discovery::path_directories();
    #[cfg(unix)]
    for name in ["code", "code-insiders"] {
        for directory in &paths {
            let cli = directory.join(name);
            if discovery::executable(&cli) {
                return Ok(Command::new(cli));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let roots = collect_windows_vscode_roots(false, &paths);
        for root in &roots {
            for (exe, cmd_script) in [
                ("Code.exe", "code.cmd"),
                ("Code - Insiders.exe", "code-insiders.cmd"),
            ] {
                let binary = root.join(exe);
                if !binary.is_file() {
                    continue;
                }
                if let Some(cli) = resolve_windows_vscode_cli_js(root, cmd_script) {
                    let mut command = Command::new(binary);
                    command
                        .creation_flags(CREATE_NO_WINDOW)
                        .env_remove("VSCODE_DEV")
                        .env("ELECTRON_RUN_AS_NODE", "1")
                        .arg(cli);
                    return Ok(command);
                }
            }
        }

        for script_name in ["code.cmd", "code-insiders.cmd"] {
            for dir in &paths {
                let script = dir.join(script_name);
                if script.is_file() {
                    let mut command = Command::new("cmd.exe");
                    command
                        .creation_flags(CREATE_NO_WINDOW)
                        .args(["/d", "/s", "/c"])
                        .arg(script);
                    return Ok(command);
                }
            }
        }
    }
    Err("VS Code was not found on this system.".into())
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Http,
    Socks5,
}

#[derive(Clone, Deserialize)]
pub struct Proxy {
    protocol: Protocol,
    host: String,
    port: u16,
}

impl Proxy {
    pub fn from_parts(protocol: &str, host: &str, port: u16) -> Result<Self, String> {
        let proto = match protocol.trim().to_ascii_lowercase().as_str() {
            "http" => Protocol::Http,
            "socks5" => Protocol::Socks5,
            _ => return Err("Unsupported proxy protocol".into()),
        };
        let proxy = Self {
            protocol: proto,
            host: host.trim().to_owned(),
            port,
        };
        validate_proxy(&proxy)?;
        Ok(proxy)
    }

    pub fn protocol_name(&self) -> &'static str {
        match self.protocol {
            Protocol::Http => "http",
            Protocol::Socks5 => "socks5",
        }
    }

    pub fn host_clean(&self) -> String {
        self.host.trim().to_owned()
    }

    pub fn port_value(&self) -> u16 {
        self.port
    }

    fn address(&self) -> Result<String, String> {
        use std::net::IpAddr;
        let clean = self.host_clean();
        let raw = clean.as_str();
        let ip = raw.trim_start_matches('[').trim_end_matches(']');
        let host = match ip.parse::<IpAddr>() {
            Ok(IpAddr::V6(address)) => format!("[{address}]"),
            Ok(IpAddr::V4(address)) => address.to_string(),
            Err(_)
                if !raw.is_empty()
                    && raw.len() <= 253
                    && raw.split('.').all(|label| {
                        !label.is_empty()
                            && label.len() <= 63
                            && !label.starts_with('-')
                            && !label.ends_with('-')
                            && label
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    }) =>
            {
                raw.to_owned()
            }
            _ => return Err("Enter a valid proxy hostname or IP address".into()),
        };
        let port = self.port_value();
        if port == 0 {
            return Err("Proxy port must be between 1 and 65535".into());
        }
        let protocol = self.protocol_name();
        Ok(format!("{protocol}://{host}:{port}"))
    }
}

pub fn validate_proxy(proxy: &Proxy) -> Result<(), String> {
    proxy.address().map(|_| ())
}

fn desktop_binary(directory: &Path, target: Target) -> Option<PathBuf> {
    let options: &[&str] = match (cfg!(windows), target) {
        (true, Target::App) => &["Antigravity.exe"],
        (true, Target::Ide) => &[
            "Antigravity IDE.exe",
            "antigravity-ide.exe",
            "Antigravity.exe",
        ],
        (false, Target::App) => &["antigravity", "Antigravity"],
        (false, Target::Ide) => &["antigravity-ide", "Antigravity", "antigravity"],
        _ => return None,
    };
    options
        .iter()
        .map(|name| directory.join(name))
        .find(|path| discovery::executable(path))
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

pub(crate) fn sanitize_child_env(command: &mut Command) {
    const EXACT_KEYS: &[&str] = &[
        "ELECTRON_RUN_AS_NODE",
        "ELECTRON_NO_ATTACH_CONSOLE",
        "ELECTRON_FORCE_IS_PACKAGED",
        "ANTIGRAVITY_VSCODE_HOST",
        "CHROME_DESKTOP",
        "GIO_LAUNCHED_DESKTOP_FILE",
        "GIO_LAUNCHED_DESKTOP_FILE_PID",
    ];
    for key in EXACT_KEYS {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str() {
            if name.starts_with("VSCODE_") || name.starts_with("ELECTRON_") {
                command.env_remove(&key);
            }
        }
    }
    if let Some(home) = user_home_dir() {
        command.current_dir(home);
    }
}

fn has_on_disk_wrapper(executable: &Path) -> bool {
    crate::patches::real_binary_path(executable).is_file()
}

pub fn open_installation(target: Target, path: &str, proxy: Option<Proxy>) -> Result<(), String> {
    let installation = discovery::scan()
        .into_iter()
        .find(|installation| installation.target == target && installation.path == path)
        .ok_or("Installation no longer found. Rescan and try again.")?;
    match target {
        Target::Cli => return open_cli(Path::new(&installation.path), proxy.as_ref()),
        Target::Extension => return open_extension(Path::new(&installation.path)),
        Target::App | Target::Ide => {}
    }
    open_desktop(Path::new(&installation.path), target, proxy.as_ref())
}

pub(crate) fn open_desktop(
    path: &Path,
    target: Target,
    proxy: Option<&Proxy>,
) -> Result<(), String> {
    let executable = desktop_binary(path, target).ok_or("Desktop executable not found")?;
    let mut command = Command::new(&executable);
    sanitize_child_env(&mut command);
    if !has_on_disk_wrapper(&executable) {
        apply_proxy(&mut command, proxy, true)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0000_0200);
    }
    launch_verified(command, "application")
}

fn apply_proxy(command: &mut Command, proxy: Option<&Proxy>, electron: bool) -> Result<(), String> {
    if let Some(proxy) = proxy {
        let address = proxy.address()?;
        if electron {
            command.arg(format!("--proxy-server={address}"));
        }
        for variable in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            command.env(variable, &address);
        }
        command.env("NO_PROXY", "localhost,127.0.0.1,::1");
        command.env("no_proxy", "localhost,127.0.0.1,::1");
    }
    Ok(())
}

fn open_cli(path: &Path, proxy: Option<&Proxy>) -> Result<(), String> {
    let effective_proxy = if has_on_disk_wrapper(path) {
        None
    } else {
        proxy
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

        let mut wt_candidates = discovery::path_directories()
            .into_iter()
            .map(|d| d.join("wt.exe"))
            .collect::<Vec<_>>();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            wt_candidates.push(PathBuf::from(local).join("Microsoft/WindowsApps/wt.exe"));
        }
        if let Some(wt) = wt_candidates.into_iter().find(|p| p.is_file()) {
            let mut command = Command::new(wt);
            sanitize_child_env(&mut command);
            command.env("AGY_TOOLKIT_CLI", path);
            if let Some(home) = user_home_dir() {
                command.arg("-d").arg(home);
            }
            command.args([
                "powershell.exe",
                "-NoLogo",
                "-NoProfile",
                "-NoExit",
                "-Command",
                "& $env:AGY_TOOLKIT_CLI",
            ]);
            apply_proxy(&mut command, effective_proxy, false)?;
            return launch_verified(command, "Windows Terminal");
        }

        for shell in ["powershell.exe", "cmd.exe"] {
            let mut command = Command::new(shell);
            sanitize_child_env(&mut command);
            command
                .creation_flags(CREATE_NEW_CONSOLE)
                .env("AGY_TOOLKIT_CLI", path);
            if shell == "powershell.exe" {
                command.args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NoExit",
                    "-Command",
                    "& ([System.Environment]::GetEnvironmentVariable('AGY_TOOLKIT_CLI'))",
                ]);
            } else {
                command.args(["/k", "\"%AGY_TOOLKIT_CLI%\""]);
            }
            apply_proxy(&mut command, effective_proxy, false)?;
            if reap_detached(command).is_ok() {
                return Ok(());
            }
        }
        return Err("Could not launch a Windows console window.".into());
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::process::CommandExt;

        let mut dirs = discovery::path_directories();
        for std_dir in ["/usr/bin", "/usr/local/bin", "/bin"] {
            let p = PathBuf::from(std_dir);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }

        let find_bin = |name: &str| -> Option<PathBuf> {
            let candidate_path = Path::new(name);
            if candidate_path.is_absolute() {
                return discovery::executable(candidate_path)
                    .then(|| candidate_path.to_path_buf());
            }
            dirs.iter()
                .map(|dir| dir.join(name))
                .find(|p| discovery::executable(p))
        };

        let desktop = std::env::var("XDG_CURRENT_DESKTOP")
            .or_else(|_| std::env::var("DESKTOP_SESSION"))
            .unwrap_or_default()
            .to_ascii_lowercase();

        let mut ordered: Vec<(&str, &[&str])> = Vec::new();
        if desktop.contains("kde") {
            ordered.push(("konsole", &["-e"]));
        } else if desktop.contains("xfce") {
            ordered.push(("xfce4-terminal", &["-x"]));
        } else if desktop.contains("mate") {
            ordered.push(("mate-terminal", &["-x"]));
        } else if desktop.contains("lxqt") || desktop.contains("lxde") {
            ordered.push(("qterminal", &["-e"]));
            ordered.push(("lxterminal", &["-e"]));
        } else if desktop.contains("gnome") || desktop.contains("cinnamon") {
            ordered.push(("ptyxis", &["--"]));
            ordered.push(("kgx", &["--"]));
            ordered.push(("gnome-terminal", &["--"]));
        }

        const ALL_TERMINALS: &[(&str, &[&str])] = &[
            ("xdg-terminal-exec", &[]),
            ("ptyxis", &["--"]),
            ("kgx", &["--"]),
            ("gnome-terminal", &["--"]),
            ("konsole", &["-e"]),
            ("xfce4-terminal", &["-x"]),
            ("mate-terminal", &["-x"]),
            ("tilix", &["-e"]),
            ("terminator", &["-x"]),
            ("kitty", &["--"]),
            ("alacritty", &["-e"]),
            ("foot", &["--"]),
            ("wezterm", &["start", "--"]),
            ("ghostty", &["-e"]),
            ("qterminal", &["-e"]),
            ("lxterminal", &["-e"]),
            ("x-terminal-emulator", &["-e"]),
            ("xterm", &["-e"]),
        ];

        let mut custom_env_term = None;
        if let Ok(raw_term) = std::env::var("TERMINAL") {
            let trimmed = raw_term.split_whitespace().next().unwrap_or("").trim();
            if !trimmed.is_empty() {
                custom_env_term = Some(trimmed.to_owned());
            }
        }

        let mut final_list: Vec<(PathBuf, &[&str])> = Vec::new();
        if let Some(ref user_term) = custom_env_term {
            if let Some(bin_path) = find_bin(user_term) {
                let base_name = bin_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                let flags = ALL_TERMINALS
                    .iter()
                    .find(|(name, _)| *name == base_name)
                    .map(|(_, f)| *f)
                    .unwrap_or(&["-e"]);
                final_list.push((bin_path, flags));
            }
        }
        for &(name, flags) in ordered.iter().chain(ALL_TERMINALS.iter()) {
            if let Some(bin_path) = find_bin(name) {
                if !final_list.iter().any(|(existing, _)| existing == &bin_path) {
                    final_list.push((bin_path, flags));
                }
            }
        }

        let wrapper_sh = r#""$1"; exec "${SHELL:-/bin/sh}""#;

        for (terminal_bin, sep_args) in final_list {
            let mut command = Command::new(&terminal_bin);
            sanitize_child_env(&mut command);
            command.process_group(0);
            command.args(sep_args);
            command.args(["/bin/sh", "-c", wrapper_sh, "sh"]).arg(path);
            apply_proxy(&mut command, effective_proxy, false)?;
            if launch_verified(command, "terminal emulator").is_ok() {
                return Ok(());
            }
        }

        Err("No supported terminal emulator was found on this system.".into())
    }
}

fn find_vscode_executable(insiders: bool) -> Option<PathBuf> {
    let paths = discovery::path_directories();
    #[cfg(unix)]
    {
        let cli_names: &[&str] = if insiders {
            &["code-insiders", "code"]
        } else {
            &["code", "codium", "code-oss"]
        };
        let mut extra_dirs = paths;
        for d in [
            "/usr/bin",
            "/usr/local/bin",
            "/snap/bin",
            "/var/lib/flatpak/exports/bin",
        ] {
            let p = PathBuf::from(d);
            if !extra_dirs.contains(&p) {
                extra_dirs.push(p);
            }
        }
        for name in cli_names {
            for dir in &extra_dirs {
                let candidate = dir.join(name);
                if discovery::executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
        let flatpak_id = if insiders {
            "/var/lib/flatpak/exports/bin/com.visualstudio.code.insiders"
        } else {
            "/var/lib/flatpak/exports/bin/com.visualstudio.code"
        };
        let fp = PathBuf::from(flatpak_id);
        if discovery::executable(&fp) {
            return Some(fp);
        }
        None
    }
    #[cfg(windows)]
    {
        let exe_names: &[&str] = if insiders {
            &["Code - Insiders.exe", "Code.exe"]
        } else {
            &["Code.exe", "Code - Insiders.exe"]
        };
        for root in collect_windows_vscode_roots(insiders, &paths) {
            for exe in exe_names {
                let candidate = root.join(exe);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

fn open_extension(path: &Path) -> Result<(), String> {
    let insiders = path
        .components()
        .any(|part| part.as_os_str() == ".vscode-insiders");
    let uri = if insiders {
        "vscode-insiders://google.google-antigravity/open-conversation"
    } else {
        "vscode://google.google-antigravity/open-conversation"
    };

    if let Some(code_bin) = find_vscode_executable(insiders) {
        let mut cmd = Command::new(code_bin);
        sanitize_child_env(&mut cmd);
        cmd.args(["--open-url", uri]);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0000_0200);
        }
        if launch_verified(cmd, "VS Code").is_ok() {
            return Ok(());
        }
    }

    open_uri(uri)
}

#[cfg(target_os = "linux")]
fn open_via_dbus_file_manager(target_path: &Path, is_file: bool) -> Result<(), String> {
    use dbus::blocking::Connection;

    let file_url = Url::from_file_path(target_path)
        .map_err(|()| "Could not convert path to file URI".to_owned())?;
    let conn = Connection::new_session().map_err(|e| e.to_string())?;
    let proxy = conn.with_proxy(
        "org.freedesktop.FileManager1",
        "/org/freedesktop/FileManager1",
        Duration::from_millis(1800),
    );
    let method = if is_file { "ShowItems" } else { "ShowFolders" };
    let items = vec![file_url.to_string()];
    proxy
        .method_call("org.freedesktop.FileManager1", method, (items, ""))
        .map_err(|e| e.to_string())
}

pub fn open_install_folder(raw: &str) -> Result<(), String> {
    let path = Path::new(raw.trim());
    if !path.is_absolute() || !path.exists() {
        return Err("Installation folder does not exist.".into());
    }
    let is_file = path.is_file();
    let dir = if path.is_dir() {
        path
    } else {
        path.parent()
            .filter(|p| p.is_dir())
            .ok_or("Installation folder does not exist.")?
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("explorer.exe");
        sanitize_child_env(&mut cmd);
        cmd.creation_flags(0x0000_0200);
        if is_file {
            cmd.arg(format!("/select,{}", path.display()));
        } else {
            cmd.arg(dir);
        }
        return reap_detached(cmd);
    }

    #[cfg(target_os = "linux")]
    {
        if open_via_dbus_file_manager(if is_file { path } else { dir }, is_file).is_ok() {
            return Ok(());
        }
        for opener in ["gio", "xdg-open"] {
            let mut cmd = Command::new(opener);
            sanitize_child_env(&mut cmd);
            if opener == "gio" {
                cmd.arg("open");
            }
            cmd.arg(dir);
            if launch_verified(cmd, "file manager").is_ok() {
                return Ok(());
            }
        }
        return Err("Could not open a file manager on this Linux desktop.".into());
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = is_file;
        let mut cmd = Command::new("xdg-open");
        sanitize_child_env(&mut cmd);
        cmd.arg(dir);
        launch_verified(cmd, "file manager")
    }
}

pub fn is_allowed_google_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw.trim()) else {
        return false;
    };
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
    host == "google.com"
        || host.ends_with(".google.com")
        || host == "antigravity.google"
        || host.ends_with(".antigravity.google")
}

pub fn is_allowed_external_url(raw: &str) -> bool {
    if is_allowed_google_url(raw) {
        return true;
    }
    let Ok(url) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    if url.host_str() != Some("github.com") {
        return false;
    }
    let path = url.path().trim_end_matches('/');
    path.eq_ignore_ascii_case("/Hiddenioum")
        || path.eq_ignore_ascii_case("/Hiddenioum/agy-toolkit")
        || path
            .to_ascii_lowercase()
            .starts_with("/hiddenioum/agy-toolkit/")
}

pub fn open_verification_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if !is_allowed_external_url(trimmed) {
        return Err("Refused to open an untrusted external link".into());
    }
    open_uri(trimmed)
}

fn open_uri(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(not(windows))]
    let mut command = Command::new("xdg-open");
    sanitize_child_env(&mut command);
    command.arg(url);
    launch_verified(command, "URL handler")
}

pub fn scan_with_versions() -> Vec<Installation> {
    scan_with_versions_cached(None)
}

pub fn scan_with_versions_cached(cache_dir: Option<&Path>) -> Vec<Installation> {
    let mut installations = discovery::scan();
    for installation in &mut installations {
        if installation.target == Target::Cli {
            installation.version = cli::cli_version_cached(Path::new(&installation.path), cache_dir).ok();
        }
    }
    installations
}

#[cfg(windows)]
fn reap_detached(mut command: Command) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not start the application: {error}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn launch_verified(mut command: Command, label: &str) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not start {label}: {error}"))?;

    let deadline = Instant::now() + Duration::from_millis(180);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err_text = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut err_text);
                }
                let snippet: String = err_text.trim().chars().take(280).collect();
                return if snippet.is_empty() {
                    Err(format!("{label} exited immediately ({status})."))
                } else {
                    Err(format!("{label} failed to start: {snippet}"))
                };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(error) => return Err(format!("Could not monitor {label}: {error}")),
        }
    }

    std::thread::spawn(move || {
        if let Some(mut pipe) = child.stderr.take() {
            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        }
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn resolves_both_legacy_and_commit_versioned_windows_vscode_cli_layouts() {
        let _ = resolve_windows_vscode_cli_js(Path::new("/nonexistent"), "code.cmd");

        // 1. Legacy flat layout: <root>/resources/app/out/cli.js
        let legacy = tempfile::tempdir().unwrap();
        let legacy_cli = legacy.path().join("resources/app/out/cli.js");
        fs::create_dir_all(legacy_cli.parent().unwrap()).unwrap();
        fs::write(&legacy_cli, "// cli").unwrap();
        assert_eq!(
            resolve_windows_vscode_cli_js(legacy.path(), "code.cmd"),
            Some(legacy_cli)
        );

        // 2. Modern versioned layout with bin/code.cmd pointing to active 10-char commit folder
        let modern = tempfile::tempdir().unwrap();
        let old_cli = modern.path().join("1111111111/resources/app/out/cli.js");
        let active_cli = modern.path().join("ddc367ed5c/resources/app/out/cli.js");
        fs::create_dir_all(old_cli.parent().unwrap()).unwrap();
        fs::create_dir_all(active_cli.parent().unwrap()).unwrap();
        fs::write(&old_cli, "// old").unwrap();
        fs::write(&active_cli, "// active").unwrap();
        fs::create_dir_all(modern.path().join("bin")).unwrap();
        fs::write(
            modern.path().join("bin/code.cmd"),
            "@echo off\r\nset ELECTRON_RUN_AS_NODE=1\r\n\"%~dp0..\\Code.exe\" \"%~dp0..\\ddc367ed5c\\resources\\app\\out\\cli.js\" %*\r\n",
        )
        .unwrap();
        assert_eq!(
            resolve_windows_vscode_cli_js(modern.path(), "code.cmd"),
            Some(active_cli.clone())
        );

        // 3. Modern versioned layout fallback without bin/code.cmd
        fs::remove_file(modern.path().join("bin/code.cmd")).unwrap();
        fs::remove_dir_all(modern.path().join("1111111111")).unwrap();
        assert_eq!(
            resolve_windows_vscode_cli_js(modern.path(), "code.cmd"),
            Some(active_cli)
        );
    }
}
