use crate::{discovery::Target, net};
use std::collections::BTreeMap;
use std::io::Read;
use url::Url;

const DOWNLOADS: &str = "https://antigravity.google/download/";
const MAX_PAGE: u64 = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub(crate) struct Release {
    pub version: String,
    pub url: Url,
}

fn is_allowed_download_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("antigravity.google")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
}

fn download_page() -> Result<String, String> {
    let client = net::http_client()?;
    let mut current = Url::parse(DOWNLOADS).map_err(|error| error.to_string())?;

    for _ in 0..=MAX_REDIRECTS {
        let response = client
            .get(current.clone())
            .send()
            .map_err(|error| format!("Could not read Antigravity releases: {error}"))?;

        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "Antigravity releases returned a redirect without a Location header.".to_owned())?;
            let next = current
                .join(location)
                .map_err(|error| format!("Invalid Antigravity releases redirect URL: {error}"))?;
            if !is_allowed_download_redirect(&next) {
                return Err("Antigravity releases redirected to an untrusted host.".into());
            }
            current = next;
            continue;
        }

        let response = response
            .error_for_status()
            .map_err(|error| format!("Could not read Antigravity releases: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Could not read Antigravity releases: unexpected HTTP status {}",
                response.status()
            ));
        }

        let mut page = String::new();
        response
            .take(MAX_PAGE + 1)
            .read_to_string(&mut page)
            .map_err(|error| error.to_string())?;
        if page.len() as u64 > MAX_PAGE {
            return Err("Antigravity release information exceeded its size limit.".into());
        }
        return Ok(page);
    }

    Err("Antigravity releases exceeded the maximum number of redirects.".into())
}

pub(crate) fn latest_versions() -> Result<BTreeMap<&'static str, String>, String> {
    let (page_res, cli_res) = std::thread::scope(|s| {
        let page_job = s.spawn(download_page);
        let cli_job = s.spawn(crate::installs::cli::latest_cli_version);
        (
            page_job.join().unwrap_or_else(|_| Err("Release check panicked".into())),
            cli_job.join().unwrap_or_else(|_| Err("CLI release check panicked".into())),
        )
    });

    let mut versions = BTreeMap::new();
    let mut last_err = None;

    match page_res {
        Ok(page) => {
            for (key, tab) in [
                ("app", "hub"),
                ("ide", "ide"),
                ("extension", "extensions&amp;ide=vscode"),
            ] {
                if let Some(version) = page_version(&page, tab) {
                    versions.insert(key, version.into());
                }
            }
        }
        Err(err) => last_err = Some(err),
    }

    match cli_res {
        Ok(cli_ver) => {
            versions.insert("cli", cli_ver);
        }
        Err(err) if last_err.is_none() => last_err = Some(err),
        Err(_) => {}
    }

    if versions.is_empty() {
        return Err(last_err.unwrap_or_else(|| {
            "No version information was found on the Antigravity releases endpoints.".into()
        }));
    }
    Ok(versions)
}

fn page_version<'a>(page: &'a str, tab: &str) -> Option<&'a str> {
    for prefix_pat in [
        format!("href=\"/docs/changelog/?tab={tab}\""),
        format!("href=\"/docs/changelog?tab={tab}\""),
    ] {
        let Some((_, rest)) = page.split_once(&prefix_pat) else {
            continue;
        };
        let Some((_, rest)) = rest.split_once('>') else {
            continue;
        };
        let Some((text, _)) = rest.split_once('<') else {
            continue;
        };
        let trimmed = text.trim();
        let version = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))?;
        if numeric_version(version) {
            return Some(version);
        }
    }
    if matches!(tab, "hub" | "ide") {
        return version_from_download_links(page, tab);
    }
    None
}

fn parse_version_segments(version: &str) -> Option<Vec<u32>> {
    let parts: Vec<&str> = version.split('.').collect();
    if !(2..=4).contains(&parts.len()) {
        return None;
    }
    parts
        .into_iter()
        .map(|part| part.parse::<u32>().ok())
        .collect()
}

fn version_from_download_links<'a>(page: &'a str, tab: &str) -> Option<&'a str> {
    let (host, path_prefix) = match tab {
        "hub" => ("storage.googleapis.com", "/antigravity-public/antigravity-hub/"),
        "ide" => ("edgedl.me.gvt1.com", "/edgedl/release2/j0qc3/antigravity/stable/"),
        _ => return None,
    };

    let mut best: Option<(Vec<u32>, &'a str)> = None;
    for chunk in page.split("href=\"").skip(1) {
        let Some((raw, _)) = chunk.split_once('"') else {
            continue;
        };
        let Ok(url) = Url::parse(raw) else {
            continue;
        };
        if url.scheme() != "https"
            || url.host_str() != Some(host)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            continue;
        }
        let Some(after_prefix) = raw.split_once(path_prefix).map(|(_, rest)| rest) else {
            continue;
        };
        let Some((build_dir, _)) = after_prefix.split_once('/') else {
            continue;
        };
        let Some((ver, build_id)) = build_dir.split_once('-') else {
            continue;
        };
        if build_id.is_empty() || !build_id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(segs) = parse_version_segments(ver) else {
            continue;
        };
        let is_newer = best
            .as_ref()
            .is_none_or(|(best_segs, _)| &segs > best_segs);
        if is_newer {
            best = Some((segs, ver));
        }
    }
    best.map(|(_, ver)| ver)
}

fn numeric_version(version: &str) -> bool {
    parse_version_segments(version).is_some()
}

pub(crate) fn desktop_release(target: Target) -> Result<Release, String> {
    let page = download_page()?;
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("windows", "x86_64") => "windows-x64",
        ("windows", "aarch64") => "windows-arm64",
        _ => return Err("Automatic desktop downloads are unavailable for this platform.".into()),
    };
    release_from_page(&page, target, platform).ok_or_else(|| "No matching official Antigravity installer was found.".into())
}

fn release_from_page(page: &str, target: Target, platform: &str) -> Option<Release> {
    let (tab, host, prefix, suffix) = match (target, platform) {
        (Target::App, "linux-x64") => ("hub", "storage.googleapis.com", "/antigravity-public/antigravity-hub/", "/linux-x64/Antigravity.tar.gz"),
        (Target::App, "linux-arm64") => ("hub", "storage.googleapis.com", "/antigravity-public/antigravity-hub/", "/linux-arm/Antigravity.tar.gz"),
        (Target::App, "windows-x64") => ("hub", "storage.googleapis.com", "/antigravity-public/antigravity-hub/", "/windows-x64/Antigravity-x64.exe"),
        (Target::App, "windows-arm64") => ("hub", "storage.googleapis.com", "/antigravity-public/antigravity-hub/", "/windows-arm/Antigravity-arm64.exe"),
        (Target::Ide, "linux-x64") => ("ide", "edgedl.me.gvt1.com", "/edgedl/release2/j0qc3/antigravity/stable/", "/linux-x64/Antigravity%20IDE.tar.gz"),
        (Target::Ide, "linux-arm64") => ("ide", "edgedl.me.gvt1.com", "/edgedl/release2/j0qc3/antigravity/stable/", "/linux-arm/Antigravity%20IDE.tar.gz"),
        (Target::Ide, "windows-x64") => ("ide", "edgedl.me.gvt1.com", "/edgedl/release2/j0qc3/antigravity/stable/", "/windows-x64/Antigravity%20IDE.exe"),
        (Target::Ide, "windows-arm64") => ("ide", "edgedl.me.gvt1.com", "/edgedl/release2/j0qc3/antigravity/stable/", "/windows-arm64/Antigravity%20IDE.exe"),
        _ => return None,
    };
    let version = page_version(page, tab)?;
    let url = page.split("href=\"").skip(1)
        .filter_map(|anchor| anchor.split_once('"'))
        .filter_map(|(raw, _)| Url::parse(raw).ok())
        .find(|url| {
            url.scheme() == "https" && url.host_str() == Some(host)
                && url.username().is_empty() && url.password().is_none()
                && url.port().is_none() && url.query().is_none() && url.fragment().is_none()
                && url.path().strip_prefix(prefix).and_then(|path| path.strip_suffix(suffix))
                    .and_then(|build| build.split_once('-'))
                    .is_some_and(|(tag, id)| tag == version && !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        })?;
    Some(Release { version: version.into(), url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_the_published_platform_and_version_on_the_official_host() {
        let page = r#"<a href="/docs/changelog?tab=hub" title="View changelog">v2.35.2</a>
            <a href="/docs/changelog?tab=ide" title="View changelog">v2.8.0</a>
            <a href="https://example.test/antigravity-public/antigravity-hub/2.35.2-42/linux-x64/Antigravity.tar.gz">Other host</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.35.1-42/linux-x64/Antigravity.tar.gz">Older</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.35.2-43/linux-x64/Antigravity.tar.gz">Release</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.35.2-43/windows-arm/Antigravity-arm64.exe">WinArm</a>
            <a href="https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.8.0-99/windows-arm64/Antigravity%20IDE.exe">IdeArm</a>"#;
        let release = release_from_page(page, Target::App, "linux-x64").unwrap();
        assert_eq!(release.version, "2.35.2");
        assert!(release.url.path().contains("2.35.2-43"));
        assert!(release_from_page(page, Target::App, "windows-x64").is_none());
        assert_eq!(release_from_page(page, Target::App, "windows-arm64").unwrap().version, "2.35.2");
        assert_eq!(release_from_page(page, Target::Ide, "windows-arm64").unwrap().version, "2.8.0");
    }

    #[test]
    fn resolves_trailing_slash_changelog_chips_and_download_link_fallback() {
        let astro_page = r#"
            <a class="nav-version-chip" href="/docs/changelog/?tab=hub" title="View Antigravity App changelog" data-hub-latest-version>v2.41.1</a>
            <a class="nav-version-chip" href="/docs/changelog/?tab=extensions&amp;ide=vscode" title="View Visual Studio Code Changelog">v1.14.0</a>
            <a class="nav-version-chip" href="/docs/changelog/?tab=ide" title="View Antigravity IDE changelog" data-ide-latest-version>v2.10.0</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.41.1-6030960702128128/linux-x64/Antigravity.tar.gz">Hub Linux</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.41.1-6030960702128128/windows-x64/Antigravity-x64.exe">Hub Win</a>
            <a href="https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.10.0-5643617398816768/linux-x64/Antigravity%20IDE.tar.gz">IDE Linux</a>
            <a href="https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.10.0-5643617398816768/windows-x64/Antigravity%20IDE.exe">IDE Win</a>
        "#;
        assert_eq!(page_version(astro_page, "hub"), Some("2.41.1"));
        assert_eq!(page_version(astro_page, "ide"), Some("2.10.0"));
        assert_eq!(
            page_version(astro_page, "extensions&amp;ide=vscode"),
            Some("1.14.0")
        );
        assert_eq!(
            release_from_page(astro_page, Target::App, "linux-x64").unwrap().version,
            "2.41.1"
        );
        assert_eq!(
            release_from_page(astro_page, Target::App, "windows-x64").unwrap().version,
            "2.41.1"
        );
        assert_eq!(
            release_from_page(astro_page, Target::Ide, "linux-x64").unwrap().version,
            "2.10.0"
        );
        assert_eq!(
            release_from_page(astro_page, Target::Ide, "windows-x64").unwrap().version,
            "2.10.0"
        );

        let links_only_page = r#"
            <a href="https://evil.test/antigravity-public/antigravity-hub/9.99.9-1/linux-x64/Antigravity.tar.gz">Fake</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.40.0-111/linux-x64/Antigravity.tar.gz">Older</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.41.1-222/linux-x64/Antigravity.tar.gz">Newer</a>
            <a href="https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.9.0-111/windows-x64/Antigravity%20IDE.exe">Older IDE</a>
            <a href="https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.10.0-222/windows-x64/Antigravity%20IDE.exe">Newer IDE</a>
        "#;
        assert_eq!(page_version(links_only_page, "hub"), Some("2.41.1"));
        assert_eq!(page_version(links_only_page, "ide"), Some("2.10.0"));
        assert_eq!(
            page_version(links_only_page, "extensions&amp;ide=vscode"),
            None
        );
        assert_eq!(
            release_from_page(links_only_page, Target::App, "linux-x64").unwrap().version,
            "2.41.1"
        );
        assert_eq!(
            release_from_page(links_only_page, Target::Ide, "windows-x64").unwrap().version,
            "2.10.0"
        );
    }

    #[test]
    fn allows_only_official_https_download_redirects() {
        assert!(is_allowed_download_redirect(
            &Url::parse("https://antigravity.google:443/download/").unwrap()
        ));
        assert!(!is_allowed_download_redirect(
            &Url::parse("http://antigravity.google/download/").unwrap()
        ));
        assert!(!is_allowed_download_redirect(
            &Url::parse("https://evil.test/download/").unwrap()
        ));
    }
}
