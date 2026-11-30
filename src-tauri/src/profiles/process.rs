use std::path::Path;
use std::time::{Duration, Instant};

pub fn format_english_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        many => {
            let head = many[..many.len() - 1].join(", ");
            let tail = &many[many.len() - 1];
            format!("{head}, and {tail}")
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum SessionApp {
    Antigravity,
    AntigravityIde,
    VsCode,
    VsCodeInsiders,
    AntigravityCli,
}

impl SessionApp {
    fn label(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::AntigravityIde => "Antigravity IDE",
            Self::VsCode => "VS Code",
            Self::VsCodeInsiders => "VS Code Insiders",
            Self::AntigravityCli => "Antigravity CLI",
        }
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn classify_process_entry(exe_path: &str, cmdline_args: &[String]) -> Option<SessionApp> {
    let clean_exe = exe_path.strip_suffix(" (deleted)").unwrap_or(exe_path);
    let file_name = Path::new(clean_exe).file_name()?.to_str()?;

    if cmdline_args.iter().any(|arg| {
        arg.starts_with("--type=")
            || arg == "--status"
            || arg == "--version"
            || arg == "--help"
            || arg.starts_with("--locate-extension")
            || arg.starts_with("--list-extensions")
            || arg.starts_with("--install-extension")
            || arg.starts_with("--uninstall-extension")
    }) {
        return None;
    }

    match file_name {
        "antigravity"
        | "antigravity.real"
        | "Antigravity"
        | "Antigravity.real"
        | "Antigravity.exe" => {
            let lower = clean_exe.to_ascii_lowercase();
            if lower.contains("antigravity-ide") || lower.contains("antigravity ide") {
                Some(SessionApp::AntigravityIde)
            } else {
                Some(SessionApp::Antigravity)
            }
        }
        "antigravity-ide"
        | "antigravity-ide.real"
        | "antigravity-ide.exe"
        | "Antigravity IDE.exe" => Some(SessionApp::AntigravityIde),
        "code" | "Code.exe" => Some(SessionApp::VsCode),
        "code-insiders" | "Code - Insiders.exe" => Some(SessionApp::VsCodeInsiders),
        "agy" | "agy.real" | "agy.exe" => {
            let is_background_hub = cmdline_args.iter().any(|arg| {
                arg == "--hub"
                    || arg.starts_with("--hub-")
                    || arg == "--lsp"
                    || arg == "--stdio"
                    || arg == "lsp"
            });
            (!is_background_hub).then_some(SessionApp::AntigravityCli)
        }
        _ => None,
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_background_agent_daemon(exe_path: &str, cmdline_args: &[String]) -> bool {
    let clean_exe = exe_path.strip_suffix(" (deleted)").unwrap_or(exe_path);
    let Some(file_name) = Path::new(clean_exe).file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    match file_name {
        "agy" | "agy.real" | "agy.exe" => cmdline_args
            .iter()
            .any(|arg| arg == "--hub" || arg.starts_with("--hub-") || arg == "--lsp"),
        name if name.starts_with("language_server") => {
            clean_exe.to_ascii_lowercase().contains("antigravity")
        }
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn scan_linux_session_processes() -> (Vec<(u32, SessionApp)>, Vec<u32>) {
    use std::fs;

    let self_pid = std::process::id();
    let mut apps = Vec::new();
    let mut daemons = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return (apps, daemons);
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let proc_dir = entry.path();
        if let Ok(stat) = fs::read_to_string(proc_dir.join("stat")) {
            if let Some((_, after_comm)) = stat.rsplit_once(") ") {
                if after_comm.starts_with('Z') {
                    continue;
                }
            }
        }
        let Ok(exe) = fs::read_link(proc_dir.join("exe")) else {
            continue;
        };
        let exe_str = exe.to_string_lossy();
        let args: Vec<String> = fs::read(proc_dir.join("cmdline"))
            .unwrap_or_default()
            .split(|&b| b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect();

        if let Some(app) = classify_process_entry(&exe_str, &args) {
            apps.push((pid, app));
        } else if is_background_agent_daemon(&exe_str, &args) {
            daemons.push(pid);
        }
    }
    (apps, daemons)
}

#[cfg(target_os = "linux")]
pub fn running_session_apps() -> Vec<String> {
    let (procs, _) = scan_linux_session_processes();
    let mut unique = std::collections::BTreeSet::new();
    for (_, app) in procs {
        unique.insert(app);
    }
    unique.into_iter().map(|app| app.label().to_owned()).collect()
}

#[cfg(windows)]
fn scan_windows_image_names() -> Vec<String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let output = Command::new("tasklist.exe")
        .creation_flags(0x0800_0000)
        .args(["/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix('"')?;
            let (image, _) = rest.split_once('"')?;
            Some(image.to_owned())
        })
        .collect()
}

#[cfg(windows)]
pub fn running_session_apps() -> Vec<String> {
    let mut unique = std::collections::BTreeSet::new();
    for image in scan_windows_image_names() {
        match image.as_str() {
            "Antigravity.exe" | "Antigravity.real.exe" => {
                unique.insert(SessionApp::Antigravity);
            }
            "Antigravity IDE.exe"
            | "Antigravity IDE.real.exe"
            | "antigravity-ide.exe"
            | "antigravity-ide.real.exe" => {
                unique.insert(SessionApp::AntigravityIde);
            }
            "Code.exe" => {
                unique.insert(SessionApp::VsCode);
            }
            "Code - Insiders.exe" => {
                unique.insert(SessionApp::VsCodeInsiders);
            }
            _ => {}
        }
    }
    unique.into_iter().map(|app| app.label().to_owned()).collect()
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn running_session_apps() -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "linux")]
pub(super) fn close_running_session_apps<F>(mut on_log: F) -> Result<(), String>
where
    F: FnMut(&str, &'static str),
{
    use std::process::{Command, Stdio};

    let (procs, _) = scan_linux_session_processes();
    if !procs.is_empty() {
        let mut unique = std::collections::BTreeSet::new();
        for (_, app) in &procs {
            unique.insert(*app);
        }
        let names: Vec<String> = unique.into_iter().map(|a| a.label().to_owned()).collect();
        let list = format_english_list(&names);
        on_log(&format!("Closing {list} before switching accounts…"), "info");

        for (pid, _) in &procs {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = running_session_apps();
            if remaining.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                let rem_list = format_english_list(&remaining);
                let pronoun = if remaining.len() == 1 { "it" } else { "them" };
                return Err(format!(
                    "Could not close {rem_list}. Save any open work, close {pronoun} manually, and try again."
                ));
            }
            std::thread::sleep(Duration::from_millis(120));
        }

        on_log(&format!("{list} closed cleanly."), "ok");
    }

    let (_, daemons) = scan_linux_session_processes();
    if !daemons.is_empty() {
        for pid in &daemons {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    Ok(())
}

#[cfg(windows)]
pub(super) fn close_running_session_apps<F>(mut on_log: F) -> Result<(), String>
where
    F: FnMut(&str, &'static str),
{
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let initial = running_session_apps();
    if !initial.is_empty() {
        let list = format_english_list(&initial);
        on_log(&format!("Closing {list} before switching accounts…"), "info");

        for image in [
            "Antigravity.exe",
            "Antigravity.real.exe",
            "Antigravity IDE.exe",
            "Antigravity IDE.real.exe",
            "antigravity-ide.exe",
            "antigravity-ide.real.exe",
            "Code.exe",
            "Code - Insiders.exe",
        ] {
            let _ = Command::new("taskkill.exe")
                .creation_flags(0x0800_0000)
                .args(["/IM", image])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = running_session_apps();
            if remaining.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                let rem_list = format_english_list(&remaining);
                let pronoun = if remaining.len() == 1 { "it" } else { "them" };
                return Err(format!(
                    "Could not close {rem_list}. Save any open work, close {pronoun} manually, and try again."
                ));
            }
            std::thread::sleep(Duration::from_millis(150));
        }

        on_log(&format!("{list} closed cleanly."), "ok");
    }

    for daemon in [
        "agy.exe",
        "agy.real.exe",
        "language_server_windows_x64.exe",
        "language_server_windows_x64.real.exe",
        "language_server.exe",
        "language_server.real.exe",
    ] {
        let _ = Command::new("taskkill.exe")
            .creation_flags(0x0800_0000)
            .args(["/IM", daemon])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    Ok(())
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn close_running_session_apps<F>(_on_log: F) -> Result<(), String>
where
    F: FnMut(&str, &'static str),
{
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_running_session_apps_accurately() {
        assert_eq!(
            classify_process_entry("/usr/lib/chatgpt/resources/codex", &[]),
            None
        );
        assert_eq!(
            classify_process_entry("/mnt/Archive/Projects/agy-toolkit/target/debug/agy-toolkit", &[]),
            None
        );
        assert_eq!(
            classify_process_entry(
                "/usr/share/code/code",
                &[String::from("/usr/share/code/code"), String::from("--type=renderer")]
            ),
            None
        );
        assert!(matches!(
            classify_process_entry("/usr/share/code/code", &[String::from("/usr/share/code/code")]),
            Some(SessionApp::VsCode)
        ));
        assert!(matches!(
            classify_process_entry(
                "/opt/antigravity-ide/antigravity-ide.real (deleted)",
                &[String::from("/opt/antigravity-ide/antigravity-ide.real")]
            ),
            Some(SessionApp::AntigravityIde)
        ));
        assert!(matches!(
            classify_process_entry(
                "/opt/antigravity/antigravity.real",
                &[String::from("/opt/antigravity/antigravity.real")]
            ),
            Some(SessionApp::Antigravity)
        ));
        assert_eq!(
            classify_process_entry(
                "/home/user/.gemini/bin/agy.real (deleted)",
                &[String::from("agy.real"), String::from("--hub")]
            ),
            None
        );
        assert!(is_background_agent_daemon(
            "/home/user/.gemini/bin/agy.real (deleted)",
            &[String::from("agy.real"), String::from("--hub")]
        ));
        assert!(matches!(
            classify_process_entry("/home/user/.local/bin/agy.real", &[String::from("agy")]),
            Some(SessionApp::AntigravityCli)
        ));
        assert_eq!(
            format_english_list(&[
                String::from("Antigravity"),
                String::from("Antigravity IDE"),
                String::from("VS Code"),
            ]),
            "Antigravity, Antigravity IDE, and VS Code"
        );
    }
}
