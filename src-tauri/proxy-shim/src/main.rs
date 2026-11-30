use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

static SHIM_MARKER: &[u8] = b"AGY_PROXY_SHIM_V2";

#[derive(Debug, PartialEq, Eq)]
struct ShimConfig {
    protocol: String,
    host: String,
    port: u16,
    electron: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum JsonVal {
    Str(String),
    Num(u64),
    Bool(bool),
    Null,
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self { src, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len()
            && matches!(self.src[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn parse_string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.src.get(self.pos).copied()? != b'"' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.src.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            if self.pos + 4 > self.src.len() {
                                return None;
                            }
                            let hex = std::str::from_utf8(&self.src[self.pos..self.pos + 4]).ok()?;
                            let cp = u16::from_str_radix(hex, 16).ok()?;
                            self.pos += 4;
                            out.push(char::from_u32(cp as u32)?);
                        }
                        _ => return None,
                    }
                }
                _ => {
                    self.pos -= 1;
                    let rest = std::str::from_utf8(&self.src[self.pos..]).ok()?;
                    let ch = rest.chars().next()?;
                    self.pos += ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        None
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        match self.peek()? {
            b'"' => Some(JsonVal::Str(self.parse_string()?)),
            b't' if self.src[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Some(JsonVal::Bool(true))
            }
            b'f' if self.src[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Some(JsonVal::Bool(false))
            }
            b'n' if self.src[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Some(JsonVal::Null)
            }
            b'0'..=b'9' => {
                let start = self.pos;
                while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.src[start..self.pos]).ok()?;
                Some(JsonVal::Num(s.parse::<u64>().ok()?))
            }
            _ => None,
        }
    }

    fn parse_flat_object(&mut self) -> Option<HashMap<String, JsonVal>> {
        if self.peek()? != b'{' {
            return None;
        }
        self.pos += 1;
        let mut map = HashMap::new();
        if self.peek()? == b'}' {
            self.pos += 1;
            return Some(map);
        }
        loop {
            let key = self.parse_string()?;
            if self.peek()? != b':' {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(map);
                }
                _ => return None,
            }
        }
    }
}

fn parse_shim_config(bytes: &[u8]) -> Option<ShimConfig> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let map = JsonParser::new(bytes).parse_flat_object()?;
    let protocol = match map.get("protocol")? {
        JsonVal::Str(s) => s.clone(),
        _ => return None,
    };
    let host = match map.get("host")? {
        JsonVal::Str(s) => s.clone(),
        _ => return None,
    };
    let port_u64 = match map.get("port")? {
        JsonVal::Num(n) => *n,
        _ => return None,
    };
    let port = u16::try_from(port_u64).ok()?;
    let electron = match map.get("electron") {
        Some(JsonVal::Bool(b)) => *b,
        None | Some(JsonVal::Null) => false,
        _ => return None,
    };
    Some(ShimConfig {
        protocol,
        host,
        port,
        electron,
    })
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

fn should_detach_electron_gui(electron: bool, run_as_node: bool, args: &[OsString]) -> bool {
    if !electron || run_as_node {
        return false;
    }
    !args.iter().any(|raw| {
        let s = raw.to_string_lossy();
        matches!(
            s.as_ref(),
            "--wait"
                | "-w"
                | "--status"
                | "-s"
                | "--version"
                | "-v"
                | "--help"
                | "-h"
                | "--list-extensions"
                | "--install-extension"
                | "--uninstall-extension"
                | "--locate-extension"
                | "--telemetry"
        )
    })
}

fn main() -> ExitCode {
    std::hint::black_box(SHIM_MARKER);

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
        .and_then(|bytes| parse_shim_config(&bytes));

    let electron_mode = cfg.as_ref().is_some_and(|c| c.electron);
    let run_as_node = env::var_os("ELECTRON_RUN_AS_NODE").is_some();
    let forwarded_args: Vec<OsString> = env::args_os().skip(1).collect();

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
            if cfg.electron && !run_as_node {
                cmd.arg(format!(
                    "--proxy-server={electron_scheme}://{}:{}",
                    cfg.host, cfg.port
                ));
            }
        }
    }

    cmd.args(&forwarded_args);

    if should_detach_electron_gui(electron_mode, run_as_node, &forwarded_args) {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        return match cmd.spawn() {
            Ok(_) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!(
                    "AGY proxy shim: failed to launch {}: {err}",
                    real_bin.display()
                );
                ExitCode::from(126)
            }
        };
    }

    match cmd.status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(err) => {
            eprintln!(
                "AGY proxy shim: failed to launch {}: {err}",
                real_bin.display()
            );
            ExitCode::from(126)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pretty_and_compact_shim_configs() {
        let raw = br#"{
  "protocol": "socks5",
  "host": "127.0.0.1",
  "port": 10808,
  "electron": true
}"#;
        assert_eq!(
            parse_shim_config(raw),
            Some(ShimConfig {
                protocol: "socks5".into(),
                host: "127.0.0.1".into(),
                port: 10808,
                electron: true,
            })
        );

        let compact = br#"{"protocol":"http","host":"localhost","port":7890}"#;
        assert_eq!(
            parse_shim_config(compact),
            Some(ShimConfig {
                protocol: "http".into(),
                host: "localhost".into(),
                port: 7890,
                electron: false,
            })
        );
    }

    #[test]
    fn detaches_only_for_gui_launches_without_cli_flags() {
        assert!(should_detach_electron_gui(true, false, &[]));
        assert!(should_detach_electron_gui(
            true,
            false,
            &[OsString::from("C:\\project")]
        ));
        assert!(!should_detach_electron_gui(true, true, &[]));
        assert!(!should_detach_electron_gui(
            true,
            false,
            &[OsString::from("--version")]
        ));
        assert!(!should_detach_electron_gui(
            true,
            false,
            &[OsString::from("--install-extension"), OsString::from("foo.vsix")]
        ));
        assert!(!should_detach_electron_gui(false, false, &[]));
    }
}
