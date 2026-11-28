use crate::{discovery::Target, net};
use std::collections::BTreeMap;
use std::io::Read;
use url::Url;

const DOWNLOADS: &str = "https://antigravity.google/download";
const MAX_PAGE: u64 = 2 * 1024 * 1024;

pub(crate) struct Release {
    pub version: String,
    pub url: Url,
}

fn download_page() -> Result<String, String> {
    let response = net::http_client()?.get(DOWNLOADS).send().and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("Could not read Antigravity releases: {error}"))?;
    let mut page = String::new();
    response.take(MAX_PAGE + 1).read_to_string(&mut page).map_err(|error| error.to_string())?;
    if page.len() as u64 > MAX_PAGE {
        return Err("Antigravity release information exceeded its size limit.".into());
    }
    Ok(page)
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
    let href = format!("href=\"/docs/changelog?tab={tab}\"");
    let (_, rest) = page.split_once(&href)?;
    let (_, rest) = rest.split_once('>')?;
    let (text, _) = rest.split_once('<')?;
    let version = text.trim().strip_prefix('v')?;
    numeric_version(version).then_some(version)
}

fn numeric_version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    (2..=4).contains(&parts.len()) && parts.into_iter().all(|part| part.parse::<u32>().is_ok())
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
}
