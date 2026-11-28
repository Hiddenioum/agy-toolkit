use reqwest::blocking::Client;
use std::env;
use std::time::Duration;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
