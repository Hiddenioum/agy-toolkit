use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const ERR_ELEVATION_REQUIRED: &str = "ELEVATION_REQUIRED:";
pub const ERR_ELEVATION_INVALID_PASSWORD: &str = "ELEVATION_INVALID_PASSWORD:";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Root,
    Sudo,
    Pkexec,
}

pub fn current_euid() -> u32 {
    fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000)
}

pub fn is_dir_writable(dir: &Path) -> bool {
    if current_euid() == 0 {
        return true;
    }
    if !dir.is_dir() {
        return false;
    }
    tempfile::NamedTempFile::new_in(dir).is_ok()
}

pub fn can_unlink_or_replace_in_parent(path: &Path) -> bool {
    if current_euid() == 0 {
        return true;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    is_dir_writable(parent)
}

pub fn is_tree_writable_by_user(root: &Path) -> bool {
    if current_euid() == 0 {
        return true;
    }
    let euid = current_euid();
    let Ok(meta) = root.symlink_metadata() else {
        return false;
    };
    if meta.is_symlink() {
        return true;
    }
    if meta.is_dir() {
        if !is_dir_writable(root) {
            return false;
        }
        let Ok(entries) = fs::read_dir(root) else {
            return false;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let Ok(cmeta) = entry.metadata() else {
                continue;
            };
            if cmeta.is_dir() {
                if !is_tree_writable_by_user(&child) {
                    return false;
                }
            } else if cmeta.uid() != euid
                && OpenOptions::new().write(true).open(&child).is_err()
            {
                return false;
            }
        }
        return true;
    }
    meta.uid() == euid || OpenOptions::new().write(true).open(root).is_ok()
}

pub fn verify_elevation(password: Option<&str>, reason: &str) -> Result<AuthMethod, String> {
    if current_euid() == 0 {
        return Ok(AuthMethod::Root);
    }
    let Some(pw) = password else {
        return Err(format!("{ERR_ELEVATION_REQUIRED}{reason}"));
    };
    if pw.is_empty() {
        return Err(format!(
            "{ERR_ELEVATION_INVALID_PASSWORD}Password cannot be empty."
        ));
    }

    let mut child = match Command::new("sudo")
        .args(["-S", "-k", "-p", "", "--", "true"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AuthMethod::Pkexec);
        }
        Err(err) => return Err(format!("Could not invoke sudo: {err}")),
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(pw.as_bytes());
        let _ = stdin.write_all(b"\n");
        let _ = stdin.flush();
    }

    let status = wait_with_timeout(&mut child, Duration::from_secs(12), "sudo verification")?;
    let mut stderr_buf = String::new();
    if let Some(mut err_pipe) = child.stderr.take() {
        use std::io::Read;
        let _ = err_pipe.read_to_string(&mut stderr_buf);
    }

    if status.success() {
        return Ok(AuthMethod::Sudo);
    }

    let lower = stderr_buf.to_ascii_lowercase();
    if lower.contains("not in the sudoers") || lower.contains("may not run sudo") {
        return Err("Your Linux account is not authorized to use sudo.".into());
    }
    Err(format!(
        "{ERR_ELEVATION_INVALID_PASSWORD}Incorrect password. Please try again."
    ))
}

pub fn run_elevated_sh(
    method: AuthMethod,
    password: Option<&str>,
    script: &str,
    args: &[&OsStr],
    action: &str,
) -> Result<(), String> {
    let wrapped_script = format!("exec </dev/null\n{script}");
    let mut child = match method {
        AuthMethod::Root => {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-eu", "-c", &wrapped_script, "sh"])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            cmd.spawn()
                .map_err(|e| format!("Could not start {action}: {e}"))?
        }
        AuthMethod::Sudo => {
            let pw = password.ok_or_else(|| {
                format!("{ERR_ELEVATION_REQUIRED}Administrator privileges are required.")
            })?;
            let mut cmd = Command::new("sudo");
            cmd.args([
                "-S",
                "-k",
                "-p",
                "",
                "--",
                "/bin/sh",
                "-eu",
                "-c",
                &wrapped_script,
                "sh",
            ])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
            let mut spawned = cmd
                .spawn()
                .map_err(|e| format!("Could not start privileged {action}: {e}"))?;
            if let Some(mut stdin) = spawned.stdin.take() {
                let _ = stdin.write_all(pw.as_bytes());
                let _ = stdin.write_all(b"\n");
                let _ = stdin.flush();
            }
            spawned
        }
        AuthMethod::Pkexec => {
            let mut cmd = Command::new("pkexec");
            cmd.args(["/bin/sh", "-eu", "-c", &wrapped_script, "sh"])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            cmd.spawn()
                .map_err(|e| format!("Could not start pkexec for {action}: {e}"))?
        }
    };

    let status = wait_with_timeout(&mut child, Duration::from_secs(120), action)?;
    if status.success() {
        return Ok(());
    }

    let mut stderr_buf = String::new();
    if let Some(mut err_pipe) = child.stderr.take() {
        use std::io::Read;
        let _ = err_pipe.read_to_string(&mut stderr_buf);
    }
    let lower = stderr_buf.to_ascii_lowercase();
    if matches!(method, AuthMethod::Sudo)
        && (lower.contains("sorry, try again") || lower.contains("incorrect password"))
    {
        return Err(format!(
            "{ERR_ELEVATION_INVALID_PASSWORD}Incorrect password. Please try again."
        ));
    }
    let detail: String = stderr_buf.trim().chars().take(360).collect();
    if detail.is_empty() {
        Err(format!("{action} failed ({status})."))
    } else {
        Err(format!("{action} failed: {detail}"))
    }
}

fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
    action: &str,
) -> Result<std::process::ExitStatus, String> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{action} timed out."));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
