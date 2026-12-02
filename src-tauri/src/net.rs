use reqwest::blocking::Client;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedLocalProxy {
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub label: String,
    pub source: String,
}

const PROBE_TIMEOUT: Duration = Duration::from_millis(160);

const WELL_KNOWN_PROXY_PORTS: &[u16] = &[
    10808, 10809, 1080, 1081, 1082, 2080, 2081, 2334, 3067, 7890, 7891, 7897, 8080, 8081, 8888,
    9050, 9150, 10800, 10801, 10810, 10811, 12334, 17890, 20170, 20171, 20172,
];

const IGNORED_NON_PROXY_PORTS: &[u16] = &[
    22, 25, 53, 80, 110, 135, 139, 143, 443, 445, 587, 631, 993, 995, 1433, 3000, 3306, 3389,
    5000, 5173, 5432, 5900, 6379, 8000, 9222, 9229, 27017,
];

const IGNORED_PROCESS_NAMES: &[&str] = &[
    "chrome",
    "chromium",
    "firefox",
    "brave",
    "msedge",
    "code",
    "agy",
    "agy.real",
    "antigravity",
    "antigravity-ide",
    "language_server",
    "postgres",
    "mysqld",
    "mariadbd",
    "redis-server",
    "mongod",
    "cupsd",
    "sshd",
    "nginx",
    "apache2",
    "httpd",
    "caddy",
    "dockerd",
    "containerd",
    "systemd-resolve",
    "dnsmasq",
    "avahi-daemon",
    "node",
    "vite",
    "svchost",
    "system",
    "lsass",
    "services",
    "wininit",
    "spoolsv",
    "sqlservr",
];

const KNOWN_PROXY_PROCESS_MARKERS: &[&str] = &[
    "xray",
    "v2ray",
    "sing-box",
    "singbox",
    "clash",
    "mihomo",
    "hiddify",
    "nekobox",
    "nekoray",
    "throne",
    "flclash",
    "karing",
    "mahsa",
    "oblivion",
    "warp",
    "psiphon",
    "tor",
    "privoxy",
    "tinyproxy",
    "squid",
    "gost",
    "shadowsocks",
    "ss-local",
    "sslocal",
    "trojan",
    "brook",
    "naive",
    "tun2socks",
    "v2raya",
    "qv2ray",
    "matsuri",
    "proxy",
];

pub fn http_client() -> Result<Client, String> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();

    if let Some(proxy_url) = system_proxy_url() {
        let proxy = reqwest::Proxy::all(&proxy_url)
            .map_err(|_| "Invalid system proxy settings".to_owned())?
            .no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1"));
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|error| format!("Could not initialize HTTP client: {error}"))
}

pub fn system_proxy_url() -> Option<String> {
    env_proxy_url().or_else(os_proxy_url)
}

fn env_proxy_url() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(value) = env::var(key) {
            if let Some(normalized) = normalize_proxy(&value, "http") {
                return Some(normalized);
            }
        }
    }
    None
}

fn normalize_proxy(raw: &str, default_scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("{default_scheme}://{trimmed}")
    };
    let parsed = url::Url::parse(&with_scheme).ok()?;
    let host = parsed.host_str()?;
    if host.is_empty() || parsed.port().is_none() {
        return None;
    }
    Some(parsed.to_string())
}

#[cfg(target_os = "linux")]
fn os_proxy_url() -> Option<String> {
    gnome_proxy_url().or_else(kde_proxy_url)
}

#[cfg(target_os = "linux")]
fn gnome_proxy_url() -> Option<String> {
    use std::process::{Command, Stdio};

    let read = |schema: &str, key: &str| -> Option<String> {
        let output = Command::new("gsettings")
            .args(["get", schema, key])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        Some(
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .trim_matches('\'')
                .to_owned(),
        )
    };

    if read("org.gnome.system.proxy", "mode").as_deref() != Some("manual") {
        return None;
    }

    for (section, scheme) in [("https", "http"), ("http", "http"), ("socks", "socks5h")] {
        let schema = format!("org.gnome.system.proxy.{section}");
        let host = read(&schema, "host").unwrap_or_default();
        let port: u16 = read(&schema, "port")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        if !host.is_empty() && port > 0 {
            return normalize_proxy(&format!("{scheme}://{host}:{port}"), scheme);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn kde_proxy_url() -> Option<String> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))?
        .join("kioslaverc");
    let content = std::fs::read_to_string(config).ok()?;
    let mut in_section = false;
    let mut proxy_type = None;
    let mut https = None;
    let mut http = None;
    let mut socks = None;
    for line in content.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == "[Proxy Settings]";
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "ProxyType" => proxy_type = Some(value.trim().to_owned()),
            "httpsProxy" => https = Some(value.trim().replace(' ', ":")),
            "httpProxy" => http = Some(value.trim().replace(' ', ":")),
            "socksProxy" => socks = Some(value.trim().replace(' ', ":")),
            _ => {}
        }
    }
    if proxy_type.as_deref() != Some("1") {
        return None;
    }
    https
        .as_deref()
        .and_then(|v| normalize_proxy(v, "http"))
        .or_else(|| http.as_deref().and_then(|v| normalize_proxy(v, "http")))
        .or_else(|| socks.as_deref().and_then(|v| normalize_proxy(v, "socks5h")))
}

#[cfg(windows)]
fn os_proxy_url() -> Option<String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    use winreg::RegKey;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            KEY_READ,
        )
        .ok()?;
    let enabled: u32 = key.get_value("ProxyEnable").ok()?;
    if enabled == 0 {
        return None;
    }
    let server: String = key.get_value("ProxyServer").ok()?;
    parse_windows_proxy_server(&server)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn os_proxy_url() -> Option<String> {
    None
}

#[allow(dead_code)]
fn parse_windows_proxy_server(server: &str) -> Option<String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('=') {
        return normalize_proxy(trimmed, "http");
    }
    let mut https = None;
    let mut http = None;
    let mut socks = None;
    for entry in trimmed.split(';') {
        let Some((scheme, value)) = entry.split_once('=') else {
            continue;
        };
        match scheme.trim().to_ascii_lowercase().as_str() {
            "https" => https = normalize_proxy(value, "http"),
            "http" => http = normalize_proxy(value, "http"),
            "socks" | "socks5" => socks = normalize_proxy(value, "socks5h"),
            _ => {}
        }
    }
    https.or(http).or(socks)
}

#[derive(Clone, Debug)]
struct ProxyCandidate {
    host: String,
    port: u16,
    process: Option<String>,
    is_system: bool,
    preferred_proto: Option<String>,
}

pub fn detect_active_proxies() -> Vec<DetectedLocalProxy> {
    let mut by_endpoint: BTreeMap<(String, u16), ProxyCandidate> = BTreeMap::new();

    if let Some(sys_url) = system_proxy_url() {
        if let Ok(parsed) = url::Url::parse(&sys_url) {
            if let (Some(raw_host), Some(port)) = (parsed.host_str(), parsed.port()) {
                let host = if raw_host.eq_ignore_ascii_case("localhost") {
                    "127.0.0.1".to_owned()
                } else {
                    raw_host.trim_matches(['[', ']']).to_owned()
                };
                if !host.is_empty() && port > 0 {
                    let proto = if parsed.scheme().to_ascii_lowercase().starts_with("socks") {
                        "socks5".to_owned()
                    } else {
                        "http".to_owned()
                    };
                    by_endpoint.insert(
                        (host.clone(), port),
                        ProxyCandidate {
                            host,
                            port,
                            process: None,
                            is_system: true,
                            preferred_proto: Some(proto),
                        },
                    );
                }
            }
        }
    }

    for (host, port, process) in list_local_listening_ports() {
        if port == 0 {
            continue;
        }
        let entry = by_endpoint
            .entry((host.clone(), port))
            .or_insert_with(|| ProxyCandidate {
                host,
                port,
                process: None,
                is_system: false,
                preferred_proto: None,
            });
        if entry.process.is_none() && process.is_some() {
            entry.process = process;
        }
    }

    for &port in WELL_KNOWN_PROXY_PORTS {
        by_endpoint
            .entry(("127.0.0.1".to_owned(), port))
            .or_insert_with(|| ProxyCandidate {
                host: "127.0.0.1".to_owned(),
                port,
                process: None,
                is_system: false,
                preferred_proto: None,
            });
    }

    let candidates: Vec<ProxyCandidate> = by_endpoint
        .into_values()
        .filter(|c| should_probe_candidate(c))
        .collect();

    let mut detected: Vec<(u8, DetectedLocalProxy)> = std::thread::scope(|scope| {
        let handles: Vec<_> = candidates
            .into_iter()
            .map(|cand| scope.spawn(move || probe_candidate(&cand)))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .collect()
    });

    detected.sort_by(|(pa, a), (pb, b)| {
        pa.cmp(pb)
            .then_with(|| {
                let sa = if a.protocol == "socks5" { 0u8 } else { 1u8 };
                let sb = if b.protocol == "socks5" { 0u8 } else { 1u8 };
                sa.cmp(&sb)
            })
            .then_with(|| a.port.cmp(&b.port))
            .then_with(|| a.host.cmp(&b.host))
    });

    detected.into_iter().map(|(_, item)| item).collect()
}

fn is_known_proxy_process(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    KNOWN_PROXY_PROCESS_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn is_ignored_process(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let trimmed = lower.strip_suffix(".exe").unwrap_or(&lower);
    IGNORED_PROCESS_NAMES.contains(&trimmed)
}

fn should_probe_candidate(c: &ProxyCandidate) -> bool {
    if c.is_system {
        return true;
    }
    if IGNORED_NON_PROXY_PORTS.contains(&c.port) {
        return false;
    }
    if let Some(ref proc_name) = c.process {
        if is_ignored_process(proc_name) {
            return false;
        }
    }
    true
}

fn probe_candidate(c: &ProxyCandidate) -> Option<(u8, DetectedLocalProxy)> {
    let is_known_proc = c.process.as_deref().is_some_and(is_known_proxy_process);
    let is_well_known_port = WELL_KNOWN_PROXY_PORTS.contains(&c.port);
    let allow_http_probe = c.is_system || is_known_proc || is_well_known_port;

    let detected_proto = match c.preferred_proto.as_deref() {
        Some("http") => {
            if probe_http_proxy(&c.host, c.port) {
                Some("http")
            } else if probe_socks5(&c.host, c.port) {
                Some("socks5")
            } else {
                None
            }
        }
        _ => {
            if probe_socks5(&c.host, c.port) {
                Some("socks5")
            } else if allow_http_probe && probe_http_proxy(&c.host, c.port) {
                Some("http")
            } else {
                None
            }
        }
    }?;

    let (priority, source, label) = if c.is_system {
        let lbl = match c.process.as_deref().filter(|p| !p.is_empty()) {
            Some(proc_name) => format!("System · {proc_name}"),
            None => "System Proxy".to_owned(),
        };
        (0u8, "system".to_owned(), lbl)
    } else if let Some(proc_name) = c.process.as_deref().filter(|p| !p.is_empty()) {
        let prio = if is_known_proc { 1u8 } else { 2u8 };
        (prio, "process".to_owned(), proc_name.to_owned())
    } else {
        (3u8, "port".to_owned(), "Local".to_owned())
    };

    Some((
        priority,
        DetectedLocalProxy {
            protocol: detected_proto.to_owned(),
            host: c.host.clone(),
            port: c.port,
            label,
            source,
        },
    ))
}

fn connect_probe(host: &str, port: u16) -> Option<TcpStream> {
    let ip: IpAddr = host.parse().ok()?;
    let addr = SocketAddr::new(ip, port);
    let stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    Some(stream)
}

fn probe_socks5(host: &str, port: u16) -> bool {
    let Some(mut stream) = connect_probe(host, port) else {
        return false;
    };
    if stream.write_all(&[0x05, 0x01, 0x00]).is_err() {
        return false;
    }
    let mut resp = [0u8; 2];
    stream.read_exact(&mut resp).is_ok() && resp[0] == 0x05 && resp[1] != 0xFF
}

fn probe_http_proxy(host: &str, port: u16) -> bool {
    let Some(mut stream) = connect_probe(host, port) else {
        return false;
    };
    let req = b"CONNECT 0.0.0.0:0 HTTP/1.1\r\nHost: 0.0.0.0:0\r\nProxy-Connection: close\r\n\r\n";
    if stream.write_all(req).is_err() {
        return false;
    }
    let mut buf = [0u8; 128];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    if n < 12 {
        return false;
    }
    let text = String::from_utf8_lossy(&buf[..n]);
    let Some(first_line) = text.lines().next() else {
        return false;
    };
    if !first_line.starts_with("HTTP/1.") {
        return false;
    }
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    // Regular HTTP web servers reject CONNECT with 405 Method Not Allowed or 501 Not Implemented.
    status != 0 && status != 405 && status != 501
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_proc_net_tcp_line(line: &str) -> Option<(String, u16, u64)> {
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 10 || cols[3] != "0A" {
        return None;
    }
    let (ip_hex, port_hex) = cols[1].split_once(':')?;
    if ip_hex.len() != 8 {
        return None;
    }
    let ip_num = u32::from_str_radix(ip_hex, 16).ok()?;
    let ip = Ipv4Addr::from(ip_num.to_ne_bytes());
    if !ip.is_loopback() && !ip.is_unspecified() {
        return None;
    }
    let port = u16::from_str_radix(port_hex, 16).ok()?;
    let inode = cols[9].parse::<u64>().ok()?;
    Some(("127.0.0.1".to_owned(), port, inode))
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_proc_net_tcp6_line(line: &str) -> Option<(String, u16, u64)> {
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 10 || cols[3] != "0A" {
        return None;
    }
    let (ip_hex, port_hex) = cols[1].split_once(':')?;
    if ip_hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for idx in 0..4 {
        let word = u32::from_str_radix(&ip_hex[idx * 8..(idx + 1) * 8], 16).ok()?;
        bytes[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_ne_bytes());
    }
    let ip6 = Ipv6Addr::from(bytes);
    let is_local = ip6.is_loopback()
        || ip6.is_unspecified()
        || ip6
            .to_ipv4_mapped()
            .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified());
    if !is_local {
        return None;
    }
    let port = u16::from_str_radix(port_hex, 16).ok()?;
    let inode = cols[9].parse::<u64>().ok()?;
    Some(("127.0.0.1".to_owned(), port, inode))
}

#[cfg(target_os = "linux")]
fn list_local_listening_ports() -> Vec<(String, u16, Option<String>)> {
    use std::collections::HashSet;
    use std::fs;

    let mut entries: Vec<(String, u16, u64)> = Vec::new();
    if let Ok(text) = fs::read_to_string("/proc/net/tcp") {
        for line in text.lines().skip(1) {
            if let Some(parsed) = parse_proc_net_tcp_line(line) {
                entries.push(parsed);
            }
        }
    }
    if let Ok(text) = fs::read_to_string("/proc/net/tcp6") {
        for line in text.lines().skip(1) {
            if let Some(parsed) = parse_proc_net_tcp6_line(line) {
                entries.push(parsed);
            }
        }
    }

    let wanted_inodes: HashSet<u64> = entries
        .iter()
        .map(|(_, _, inode)| *inode)
        .filter(|&inode| inode > 0)
        .collect();
    let mut inode_to_proc: HashMap<u64, String> = HashMap::new();

    if !wanted_inodes.is_empty() {
        if let Ok(proc_dirs) = fs::read_dir("/proc") {
            for entry in proc_dirs.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if !name_str.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let fd_dir = entry.path().join("fd");
                let Ok(fds) = fs::read_dir(&fd_dir) else {
                    continue;
                };
                let mut matched_inodes = Vec::new();
                for fd in fds.flatten() {
                    let Ok(target) = fs::read_link(fd.path()) else {
                        continue;
                    };
                    let Some(target_str) = target.to_str() else {
                        continue;
                    };
                    let Some(inner) = target_str
                        .strip_prefix("socket:[")
                        .and_then(|s| s.strip_suffix(']'))
                    else {
                        continue;
                    };
                    if let Ok(inode) = inner.parse::<u64>() {
                        if wanted_inodes.contains(&inode) {
                            matched_inodes.push(inode);
                        }
                    }
                }
                if !matched_inodes.is_empty() {
                    if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
                        let proc_name = comm.trim().to_owned();
                        if !proc_name.is_empty() {
                            for inode in matched_inodes {
                                inode_to_proc.entry(inode).or_insert_with(|| proc_name.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    entries
        .into_iter()
        .map(|(host, port, inode)| (host, port, inode_to_proc.get(&inode).cloned()))
        .collect()
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn parse_windows_netstat_line(line: &str) -> Option<(String, u16, u32)> {
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 5 || !cols[0].eq_ignore_ascii_case("TCP") {
        return None;
    }
    if !cols[3].eq_ignore_ascii_case("LISTENING") {
        return None;
    }
    let local = cols[1];
    let (raw_host, port_str) = local.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    let pid = cols[4].parse::<u32>().ok()?;
    let host_clean = raw_host.trim_matches(['[', ']']);
    let is_local = host_clean == "127.0.0.1"
        || host_clean == "0.0.0.0"
        || host_clean == "::1"
        || host_clean == "::";
    if !is_local {
        return None;
    }
    Some(("127.0.0.1".to_owned(), port, pid))
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn parse_windows_tasklist_csv_line(line: &str) -> Option<(u32, String)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('"') {
        return None;
    }
    let mut parts = trimmed.split("\",\"");
    let raw_name = parts.next()?.trim_matches('"');
    let raw_pid = parts.next()?.trim_matches('"');
    let pid = raw_pid.parse::<u32>().ok()?;
    let clean_name = raw_name
        .strip_suffix(".exe")
        .or_else(|| raw_name.strip_suffix(".EXE"))
        .unwrap_or(raw_name)
        .trim()
        .to_owned();
    if clean_name.is_empty() {
        return None;
    }
    Some((pid, clean_name))
}

#[cfg(windows)]
fn list_local_listening_ports() -> Vec<(String, u16, Option<String>)> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut pid_to_name: HashMap<u32, String> = HashMap::new();
    if let Ok(out) = Command::new("tasklist.exe")
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((pid, name)) = parse_windows_tasklist_csv_line(line) {
                    pid_to_name.insert(pid, name);
                }
            }
        }
    }

    let mut result = Vec::new();
    if let Ok(out) = Command::new("netstat.exe")
        .args(["-ano", "-p", "TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((host, port, pid)) = parse_windows_netstat_line(line) {
                    result.push((host, port, pid_to_name.get(&pid).cloned()));
                }
            }
        }
    }
    result
}

#[cfg(not(any(target_os = "linux", windows)))]
fn list_local_listening_ports() -> Vec<(String, u16, Option<String>)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_windows_proxy_server_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:10808").as_deref(),
            Some("http://127.0.0.1:10808/")
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:10809;https=127.0.0.1:10808").as_deref(),
            Some("http://127.0.0.1:10808/")
        );
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:10808").as_deref(),
            Some("socks5h://127.0.0.1:10808")
        );
    }

    #[test]
    fn parses_linux_proc_net_and_windows_netstat_lines() {
        let tcp_line = "   0: 0100007F:2A38 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 123456 1 00000000 100 0 0 10 0";
        assert_eq!(
            parse_proc_net_tcp_line(tcp_line),
            Some(("127.0.0.1".into(), 10808, 123456))
        );

        let tcp6_line = "   0: 00000000000000000000000000000000:2A39 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 654321 1 00000000 100 0 0 10 0";
        assert_eq!(
            parse_proc_net_tcp6_line(tcp6_line),
            Some(("127.0.0.1".into(), 10809, 654321))
        );

        let win_line = "  TCP    127.0.0.1:10808        0.0.0.0:0              LISTENING       4321";
        assert_eq!(
            parse_windows_netstat_line(win_line),
            Some(("127.0.0.1".into(), 10808, 4321))
        );

        let task_line = "\"xray.exe\",\"4321\",\"Console\",\"1\",\"24,500 K\"";
        assert_eq!(
            parse_windows_tasklist_csv_line(task_line),
            Some((4321, "xray".into()))
        );
    }

    #[test]
    fn probes_mock_socks5_http_proxy_and_rejects_regular_http_server() {
        let socks_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socks_port = socks_listener.local_addr().unwrap().port();
        let socks_handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = socks_listener.accept() {
                let mut buf = [0u8; 3];
                if s.read_exact(&mut buf).is_ok() && buf == [0x05, 0x01, 0x00] {
                    let _ = s.write_all(&[0x05, 0x00]);
                }
            }
        });
        assert!(probe_socks5("127.0.0.1", socks_port));
        let _ = socks_handle.join();

        let http_proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http_proxy_port = http_proxy_listener.local_addr().unwrap().port();
        let http_proxy_handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = http_proxy_listener.accept() {
                let mut buf = [0u8; 128];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            }
        });
        assert!(probe_http_proxy("127.0.0.1", http_proxy_port));
        let _ = http_proxy_handle.join();

        let web_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let web_port = web_listener.local_addr().unwrap().port();
        let web_handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = web_listener.accept() {
                let mut buf = [0u8; 128];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n");
            }
        });
        assert!(!probe_http_proxy("127.0.0.1", web_port));
        let _ = web_handle.join();
    }

    #[test]
    fn detect_active_proxies_runs_cleanly_without_false_positive_system_ports() {
        let found = detect_active_proxies();
        eprintln!("Detected local proxies: {found:?}");
        for p in &found {
            assert!(p.protocol == "socks5" || p.protocol == "http");
            assert!(!p.host.is_empty());
            assert!(p.port > 0);
            if p.source != "system" {
                assert!(
                    !IGNORED_NON_PROXY_PORTS.contains(&p.port),
                    "unexpected non-proxy port detected: {p:?}"
                );
            }
        }
    }
}
