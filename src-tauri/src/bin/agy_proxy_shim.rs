use serde::Deserialize;
use std::env;
use std::fs;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

#[derive(Deserialize)]
struct ShimConfig {
    protocol: String,
    host: String,
    port: u16,
    #[serde(default)]
    electron: bool,
}

fn real_binary_for(exe: &Path) -> PathBuf {
    let ext = exe
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("exe") {
        let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("app");
        return exe.with_file_name(format!("{stem}.real.exe"));
    }
    let mut os = exe.as_os_str().to_os_string();
    os.push(".real");
    PathBuf::from(os)
}

fn config_path_for(exe: &Path) -> PathBuf {
    let ext = exe
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("exe") {
        let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("app");
        return exe.with_file_name(format!("{stem}.agy-proxy.json"));
    }
    let mut os = exe.as_os_str().to_os_string();
    os.push(".agy-proxy.json");
    PathBuf::from(os)
}

fn proxy_reachable(host: &str, port: u16) -> bool {
    format!("{host}:{port}")
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next())
        .is_some_and(|addr: SocketAddr| {
            TcpStream::connect_timeout(&addr, Duration::from_millis(220)).is_ok()
        })
}

fn main() -> ExitCode {
    let Ok(self_exe) = env::current_exe() else {
        eprintln!("AGY proxy shim: could not determine executable path.");
        return ExitCode::from(1);
    };
    let real_bin = real_binary_for(&self_exe);
    if !real_bin.is_file() {
        eprintln!(
            "AGY proxy shim: target binary {} was not found.",
            real_bin.display()
        );
        return ExitCode::from(127);
    }

    let cfg_path = config_path_for(&self_exe);
    let cfg = fs::read(&cfg_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ShimConfig>(&bytes).ok());

    let mut cmd = Command::new(&real_bin);
    if let Some(cfg) = cfg {
        if !cfg.host.is_empty() && cfg.port > 0 && proxy_reachable(&cfg.host, cfg.port) {
            let proto = cfg.protocol.to_ascii_lowercase();
            let all_scheme = if proto == "http" { "http" } else { "socks5h" };
            let electron_scheme = if proto == "http" { "http" } else { "socks5" };
            let http_url = format!("http://{}:{}", cfg.host, cfg.port);
            let all_url = format!("{all_scheme}://{}:{}", cfg.host, cfg.port);
            for var in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
                cmd.env(var, &http_url);
            }
            for var in ["all_proxy", "ALL_PROXY"] {
                cmd.env(var, &all_url);
            }
            for var in ["no_proxy", "NO_PROXY"] {
                cmd.env(var, "localhost,127.0.0.1,::1");
            }
            if cfg.electron && env::var_os("ELECTRON_RUN_AS_NODE").is_none() {
                cmd.arg(format!(
                    "--proxy-server={electron_scheme}://{}:{}",
                    cfg.host, cfg.port
                ));
            }
        }
    }

    cmd.args(env::args_os().skip(1));
    match cmd.status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(err) => {
            eprintln!("AGY proxy shim: failed to launch {}: {err}", real_bin.display());
            ExitCode::from(126)
        }
    }
}
