use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Cli,
    App,
    Ide,
    Extension,
}

#[derive(Clone, Serialize)]
pub struct Installation {
    pub target: Target,
    pub path: String,
    pub version: Option<String>,
}

pub fn scan() -> Vec<Installation> {
    let mut installations = Vec::new();
    let mut seen = HashSet::new();
    for directory in path_directories() {
        let cli_name = if cfg!(windows) { "agy.exe" } else { "agy" };
        let cli = directory.join(cli_name);
        if executable(&cli) {
            add(&mut installations, &mut seen, Target::Cli, cli, None);
        }
        for name in search_executables() {
            let candidate = directory.join(name);
            if executable(&candidate) {
                for path in fs::canonicalize(&candidate).iter().chain(std::iter::once(&candidate)) {
                    for parent in path.ancestors().skip(1).take(3) {
                        inspect_desktop(&mut installations, &mut seen, parent);
                    }
                }
            }
        }
    }

    for path in desktop_locations() {
        inspect_desktop(&mut installations, &mut seen, &path);
    }

    if let Some(home) = home() {
        for profile in [".vscode", ".vscode-insiders"] {
            let directory = home.join(profile).join("extensions");
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            let obsolete = manifest(&directory.join(".obsolete"));
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with("google.google-antigravity-")
                    || obsolete.as_ref().and_then(|value| value.get(name.as_ref())).and_then(Value::as_bool) == Some(true)
                {
                    continue;
                }
                let Some(manifest) = manifest(&path.join("package.json")) else {
                    continue;
                };
                if text(&manifest, "publisher") == Some("google")
                    && text(&manifest, "name") == Some("google-antigravity")
                {
                    add(&mut installations, &mut seen, Target::Extension, path,
                        text(&manifest, "version").map(str::to_owned));
                }
            }
        }
    }

    installations
}

fn add(
    installations: &mut Vec<Installation>,
    seen: &mut HashSet<(Target, PathBuf)>,
    target: Target,
    path: PathBuf,
    version: Option<String>,
) {
    let Ok(canonical) = path.canonicalize() else { return };
    if seen.insert((target, canonical)) {
        installations.push(Installation {
            target,
            path: path.to_string_lossy().into_owned(),
            version,
        });
    }
}

fn home() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

pub fn path_directories() -> Vec<PathBuf> {
    let mut paths: Vec<_> = env::var_os("PATH").iter().flat_map(env::split_paths)
        .filter(|path| path.is_absolute()).collect();
    if let Some(default) = default_cli_path() {
        if let Some(directory) = default.parent() {
            paths.push(directory.to_owned());
        }
    }
    paths
}

pub fn default_cli_path() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(PathBuf::from(env::var_os("LOCALAPPDATA")?).join("agy").join("bin").join("agy.exe"))
    } else {
        Some(home()?.join(".local/bin/agy"))
    }
}

pub fn search_executables() -> [&'static str; 3] {
    if cfg!(windows) {
        ["Antigravity.exe", "Antigravity IDE.exe", "antigravity-ide.exe"]
    } else {
        ["antigravity", "Antigravity", "antigravity-ide"]
    }
}

pub fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else { return false };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn manifest(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn asar_manifest(path: &Path) -> Option<Value> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = fs::File::open(path).ok()?;
    let mut prefix = [0u8; 16];
    file.read_exact(&mut prefix).ok()?;
    let word = |offset| u32::from_le_bytes(prefix[offset..offset + 4].try_into().unwrap()) as u64;
    let header_length = word(4);
    let json_length = word(12);
    if word(0) != 4 || !(8..=16 * 1024 * 1024).contains(&header_length)
        || word(8) != header_length - 4 || json_length > header_length - 8
    {
        return None;
    }
    let mut json = vec![0u8; json_length as usize];
    file.read_exact(&mut json).ok()?;
    let header: Value = serde_json::from_slice(&json).ok()?;
    let entry = header.get("files")?.get("package.json")?;
    if entry.get("unpacked").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let length = entry.get("size")?.as_u64()?;
    let offset = entry.get("offset")?.as_str()?.parse::<u64>().ok()?;
    let start = (8 + header_length).checked_add(offset)?;
    if length > 1024 * 1024 || start.checked_add(length)? > file.metadata().ok()?.len() {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut package = vec![0u8; length as usize];
    file.read_exact(&mut package).ok()?;
    serde_json::from_slice(&package).ok()
}

fn text<'a>(manifest: &'a Value, field: &str) -> Option<&'a str> {
    manifest.get(field)?.as_str().filter(|value| !value.is_empty())
}

fn inspect_desktop(
    installations: &mut Vec<Installation>,
    seen: &mut HashSet<(Target, PathBuf)>,
    path: &Path,
) {
    if let Some(installation) = desktop_installation(path) {
        add(installations, seen, installation.target, path.to_owned(), installation.version);
    }
}

pub fn desktop_installation(path: &Path) -> Option<Installation> {
    if !search_executables().iter().any(|name| executable(&path.join(name))) {
        return None;
    }
    let resources = path.join("resources");
    let app = resources.join("app");
    let unpacked_package = manifest(&app.join("package.json"));
    let archive_package = if unpacked_package.is_none() {
        asar_manifest(&resources.join("app.asar"))
            .or_else(|| asar_manifest(&resources.join("app.asar.disabled")))
    } else {
        None
    };
    let package = unpacked_package.as_ref().or(archive_package.as_ref());
    let product = manifest(&app.join("product.json"));
    let name = product.as_ref().and_then(|value| text(value, "applicationName"))
        .or_else(|| package.and_then(|value| text(value, "name")));
    let target = match name {
        Some("antigravity") => Target::App,
        Some("antigravity-ide" | "Antigravity IDE") => Target::Ide,
        _ => return None,
    };
    let release_version = match target {
        Target::Ide => product.as_ref().and_then(|value| text(value, "ideVersion")),
        Target::App => package.and_then(|value| text(value, "version")),
        _ => None,
    };
    let version = release_version.map(str::to_owned).or_else(|| {
        let value = fs::read_to_string(path.join("version")).ok()?;
        let value = value.trim();
        let version = value.split_once('-')
            .filter(|(_, build)| !build.is_empty() && build.bytes().all(|byte| byte.is_ascii_digit()))
            .map_or(value, |(version, _)| version);
        (!version.is_empty()).then(|| version.to_owned())
    }).or_else(|| package.and_then(|value| text(value, "version")).map(str::to_owned));
    Some(Installation {
        target,
        path: path.to_string_lossy().into_owned(),
        version,
    })
}

#[cfg(target_os = "linux")]
fn desktop_locations() -> Vec<PathBuf> {
    let mut data_dirs: Vec<_> = env::var_os("XDG_DATA_DIRS").iter()
        .flat_map(env::split_paths).filter(|path| path.is_absolute()).collect();
    if data_dirs.is_empty() {
        data_dirs.extend([PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")]);
    }
    let mut roots = vec![PathBuf::from("/opt"), PathBuf::from("/usr/share"), PathBuf::from("/usr/lib")];
    if let Some(home) = home() {
        let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from)
            .filter(|path| path.is_absolute()).unwrap_or_else(|| home.join(".local/share"));
        let legacy_managed = data.join("app.agy-toolkit.desktop/desktop");
        data_dirs.insert(0, data);
        roots.extend([
            home.join(".local/opt"),
            home.join(".local/lib"),
            home.join("Applications"),
            home.join("Apps"),
            home.join("opt"),
            legacy_managed,
        ]);
    }
    roots.extend(data_dirs.iter().cloned());
    let entries = data_dirs.into_iter().map(|path| path.join("applications")).chain([
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
    ]);
    let mut locations = Vec::new();
    let mut visited = HashSet::new();
    for root in roots {
        if !visited.insert(root.clone()) {
            continue;
        }
        if let Ok(children) = fs::read_dir(root) {
            locations.extend(children.flatten().filter(|child| {
                child.file_name().to_string_lossy().to_ascii_lowercase().starts_with("antigravity")
            }).map(|child| child.path()));
        }
    }
    for directory in entries {
        if !visited.insert(directory.clone()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(directory) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.contains("antigravity") || !name.ends_with(".desktop") {
                continue;
            }
            let Ok(entry) = fs::read_to_string(entry.path()) else { continue };
            if let Some(path) = desktop_entry_executable(&entry) {
                locations.extend(path.ancestors().skip(1).take(3).map(Path::to_owned));
                if let Ok(real) = path.canonicalize() {
                    locations.extend(real.ancestors().skip(1).take(3).map(Path::to_owned));
                }
            }
        }
    }
    locations
}

#[cfg(target_os = "linux")]
pub(crate) fn desktop_entry_executable(entry: &str) -> Option<&Path> {
    let mut lines = entry.lines().map(str::trim);
    lines.find(|line| *line == "[Desktop Entry]")?;
    lines.take_while(|line| !line.starts_with('['))
        .find_map(|line| line.strip_prefix("Exec=").and_then(desktop_exec))
}

#[cfg(target_os = "linux")]
fn desktop_exec(command: &str) -> Option<&Path> {
    let command = command.trim_start();
    let executable = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"')?.0
    } else {
        command.split_whitespace().next()?
    };
    let path = Path::new(executable);
    path.is_absolute().then_some(path)
}

#[cfg(windows)]
fn desktop_locations() -> Vec<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    use winreg::RegKey;

    let mut roots: Vec<_> = ["ProgramFiles", "ProgramFiles(x86)"]
        .iter().filter_map(env::var_os).map(PathBuf::from).collect();
    if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        roots.push(local.join("Programs"));
        roots.push(local);
    }
    if let Some(home) = home() {
        roots.push(home.join("Apps"));
        roots.push(home.join("scoop").join("apps"));
    }
    roots.push(PathBuf::from(r"C:\Tools"));
    let mut locations: Vec<_> = roots.into_iter().flat_map(|root| {
        ["Antigravity", "Antigravity IDE", "antigravity-ide", "antigravity"].map(|name| root.join(name))
    }).collect();

    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let root = RegKey::predef(hive);
            let flags = KEY_READ | view;
            let app_paths = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
            for name in search_executables() {
                if let Ok(entry) = root.open_subkey_with_flags(format!(r"{app_paths}\{name}"), flags) {
                    if let Ok(path) = entry.get_value::<String, _>("") {
                        add_registry_file_locations(&mut locations, path.trim().trim_matches('"'));
                    }
                }
            }

            let Ok(uninstall) = root.open_subkey_with_flags(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", flags,
            ) else { continue };
            for id in uninstall.enum_keys().flatten() {
                let Ok(entry) = uninstall.open_subkey_with_flags(&id, flags) else { continue };
                let Ok(display_name) = entry.get_value::<String, _>("DisplayName") else { continue };
                if !display_name.to_ascii_lowercase().contains("antigravity") {
                    continue;
                }
                if let Ok(path) = entry.get_value::<String, _>("InstallLocation") {
                    if let Some(path) = absolute_registry_path(path.trim().trim_matches('"')) {
                        locations.push(path);
                    }
                }
                if let Ok(icon) = entry.get_value::<String, _>("DisplayIcon") {
                    if let Some(file) = display_icon_file(&icon) {
                        add_registry_file_locations(&mut locations, file);
                    }
                }
            }
        }
    }
    locations
}

#[cfg(windows)]
fn add_registry_file_locations(locations: &mut Vec<PathBuf>, file: &str) {
    if let Some(file) = absolute_registry_path(file) {
        locations.extend(file.ancestors().skip(1).take(4).map(Path::to_owned));
    }
}

#[cfg(windows)]
fn absolute_registry_path(value: &str) -> Option<PathBuf> {
    let mut expanded = String::new();
    let mut rest = value;
    while let Some((before, name_and_rest)) = rest.split_once('%') {
        let Some((name, after)) = name_and_rest.split_once('%') else { break };
        expanded.push_str(before);
        if let Ok(replacement) = env::var(name) {
            expanded.push_str(&replacement);
        } else {
            expanded.push('%');
            expanded.push_str(name);
            expanded.push('%');
        }
        rest = after;
    }
    expanded.push_str(rest);
    let path = PathBuf::from(expanded);
    path.is_absolute().then_some(path)
}

#[cfg(any(windows, test))]
fn display_icon_file(icon: &str) -> Option<&str> {
    let icon = icon.trim();
    if let Some(quoted) = icon.strip_prefix('"') {
        return quoted.split_once('"').map(|(path, _)| path);
    }
    Some(icon.rsplit_once(',').filter(|(_, index)| index.trim().parse::<i32>().is_ok())
        .map_or(icon, |(path, _)| path.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_package_metadata_from_electron_asar() {
        let package = br#"{"name":"antigravity","version":"2.35.2"}"#;
        let json = serde_json::to_vec(&serde_json::json!({
            "files": {"package.json": {"size": package.len(), "offset": "3"}}
        })).unwrap();
        let padded = (json.len() + 3) & !3;
        let mut asar = Vec::new();
        for word in [4, 8 + padded, 4 + padded, json.len()] {
            asar.extend((word as u32).to_le_bytes());
        }
        asar.extend(json);
        asar.resize(16 + padded, 0);
        asar.extend(b"foo");
        asar.extend(package);
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("resources")).unwrap();
        fs::write(root.path().join("resources/app.asar"), asar).unwrap();
        fs::write(root.path().join("version"), "44.9.1").unwrap();
        let executable = root.path().join(search_executables()[0]);
        fs::write(&executable, []).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let installation = desktop_installation(root.path()).unwrap();
        assert!(installation.target == Target::App);
        assert_eq!(installation.version.as_deref(), Some("2.35.2"));
    }

    #[test]
    fn prefers_unpacked_package_version_over_electron_runtime_version_file() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("resources/app")).unwrap();
        fs::write(
            root.path().join("resources/app/package.json"),
            br#"{"name":"antigravity","version":"2.35.2"}"#,
        )
        .unwrap();
        fs::write(root.path().join("version"), "44.9.1").unwrap();
        let executable = root.path().join(search_executables()[0]);
        fs::write(&executable, []).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let installation = desktop_installation(root.path()).unwrap();
        assert_eq!(installation.target, Target::App);
        assert_eq!(installation.version.as_deref(), Some("2.35.2"));
    }

    #[test]
    fn preserves_display_icon_paths_with_spaces_and_commas() {
        assert_eq!(display_icon_file(r#""D:\Tools, Inc\Antigravity.exe",0"#), Some(r"D:\Tools, Inc\Antigravity.exe"));
        assert_eq!(display_icon_file(r"D:\Tools, Inc\Antigravity.exe, -1"), Some(r"D:\Tools, Inc\Antigravity.exe"));
        assert_eq!(display_icon_file(r"D:\Tools, Inc\App.ico"), Some(r"D:\Tools, Inc\App.ico"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_entry_uses_main_launcher_inside_quotes() {
        let entry = "[Desktop Entry]\nExec=\"/home/user/My Apps/antigravity\" %U\n[Desktop Action New]\nExec=/wrong/path";
        assert_eq!(desktop_entry_executable(entry), Some(Path::new("/home/user/My Apps/antigravity")));
        assert_eq!(desktop_entry_executable("[Desktop Entry]\nExec=relative\n[Desktop Action New]\nExec=/wrong/path"), None);
    }
}
