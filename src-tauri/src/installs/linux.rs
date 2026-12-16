use super::privilege::{
    self, can_unlink_or_replace_in_parent, is_dir_writable, is_tree_writable_by_user, AuthMethod,
};
use super::{
    download_to_file_with_progress, emit_log, emit_progress, DesktopAction, ProgressGuard,
    ERR_TARGET_RUNNING,
};
use crate::discovery::{self, Target};
use crate::releases;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use url::Url;

const MAX_DOWNLOAD: u64 = 600 * 1024 * 1024;

fn product_info(target: Target) -> Option<(&'static str, &'static str, &'static str)> {
    match target {
        Target::App => Some(("antigravity", "Antigravity", "antigravity")),
        Target::Ide => Some(("antigravity-ide", "Antigravity IDE", "antigravity-ide")),
        _ => None,
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn default_install_dir(name: &str) -> Result<PathBuf, String> {
    let home = home_dir().ok_or("HOME directory is not set.")?;
    Ok(home.join(".local/opt").join(name))
}

fn lock(data_dir: &Path, name: &str) -> Result<File, String> {
    fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join(format!(".{name}.lock")))
        .map_err(|error| format!("Could not open installation lock: {error}"))?;
    lock.try_lock()
        .map_err(|error| format!("Another operation is already running for {name}: {error}"))?;
    Ok(lock)
}

pub fn action(
    app: &AppHandle,
    target: Target,
    op: DesktopAction,
    requested_path: Option<&str>,
    close_running: bool,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    let (slug, display_name, bin_name) =
        product_info(target).ok_or("Only desktop applications use this installer.")?;
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let _lock = lock(&data_dir, slug)?;

    let scanned = discovery::scan();
    let existing = scanned
        .iter()
        .find(|item| {
            item.target == target
                && requested_path.map_or(true, |wanted| item.path == wanted)
        })
        .or_else(|| scanned.iter().find(|item| item.target == target));

    match op {
        DesktopAction::Remove => {
            let inst = existing.ok_or_else(|| format!("{display_name} is not installed."))?;
            let destination = PathBuf::from(&inst.path);
            ensure_stopped(&destination, display_name, close_running)?;
            uninstall_desktop(app, &destination, slug, display_name, sudo_password)
        }
        DesktopAction::Install => {
            if existing.is_some() {
                return Err(format!(
                    "{display_name} is already installed. Use Update to upgrade it."
                ));
            }
            let _guard = ProgressGuard::new(app, target);
            let destination = default_install_dir(slug)?;
            install_or_update(
                app,
                &data_dir,
                target,
                slug,
                display_name,
                bin_name,
                &destination,
                false,
                sudo_password,
            )
        }
        DesktopAction::Update => {
            let inst = existing
                .ok_or_else(|| format!("{display_name} is not installed yet."))?;
            let destination = PathBuf::from(&inst.path);
            ensure_stopped(&destination, display_name, close_running)?;
            let _guard = ProgressGuard::new(app, target);
            install_or_update(
                app,
                &data_dir,
                target,
                slug,
                display_name,
                bin_name,
                &destination,
                true,
                sudo_password,
            )
        }
    }
}

fn ensure_stopped(path: &Path, display_name: &str, close_running: bool) -> Result<(), String> {
    let pids = running_pids(path);
    if pids.is_empty() {
        return Ok(());
    }
    if !close_running {
        return Err(format!("{ERR_TARGET_RUNNING}{display_name}"));
    }
    terminate_pids(&pids, path);
    if !running_pids(path).is_empty() {
        return Err(format!(
            "Could not close running {display_name} processes automatically. Please close it and try again."
        ));
    }
    Ok(())
}

fn running_pids(path: &Path) -> Vec<u32> {
    let Ok(canonical) = path.canonicalize() else {
        return Vec::new();
    };
    let my_pid = std::process::id();
    let Ok(processes) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in processes.flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        if let Ok(exe) = fs::read_link(entry.path().join("exe")) {
            let clean_exe = exe
                .to_str()
                .and_then(|s| s.strip_suffix(" (deleted)"))
                .map(PathBuf::from)
                .unwrap_or(exe);
            if clean_exe.starts_with(&canonical) {
                out.push(pid);
            }
        }
    }
    out
}

fn terminate_pids(pids: &[u32], path: &Path) {
    for &pid in pids {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + Duration::from_millis(3200);
    while Instant::now() < deadline {
        if running_pids(path).is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    for pid in running_pids(path) {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    std::thread::sleep(Duration::from_millis(150));
}

#[derive(Clone, Copy)]
enum SwapStrategy {
    UserParentRename,
    UserInDirSwap,
    Elevated(AuthMethod),
}

fn choose_swap_strategy(
    destination: &Path,
    installed: bool,
    display_name: &str,
    sudo_password: Option<&str>,
) -> Result<SwapStrategy, String> {
    if !installed {
        if let Some(existing_parent) = destination.ancestors().skip(1).find(|p| p.exists()) {
            if is_dir_writable(existing_parent) {
                return Ok(SwapStrategy::UserParentRename);
            }
        }
        let method = privilege::verify_elevation(
            sudo_password,
            &format!(
                "Administrator privileges are required to install {display_name} into {}.",
                destination.display()
            ),
        )?;
        return Ok(SwapStrategy::Elevated(method));
    }

    let tree_writable = is_tree_writable_by_user(destination);
    if tree_writable && can_unlink_or_replace_in_parent(destination) {
        return Ok(SwapStrategy::UserParentRename);
    }
    if tree_writable && is_dir_writable(destination) {
        // e.g. /opt/antigravity is owned by current user while /opt is root-owned
        return Ok(SwapStrategy::UserInDirSwap);
    }

    let method = privilege::verify_elevation(
        sudo_password,
        &format!(
            "Administrator privileges are required to update {display_name} in {}.",
            destination.display()
        ),
    )?;
    Ok(SwapStrategy::Elevated(method))
}

#[allow(clippy::too_many_arguments)]
fn install_or_update(
    app: &AppHandle,
    data_dir: &Path,
    target: Target,
    slug: &str,
    display_name: &str,
    bin_name: &str,
    destination: &Path,
    installed: bool,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    let strategy = choose_swap_strategy(destination, installed, display_name, sudo_password)?;

    emit_progress(app, target, "Checking latest release…", Some(0), None, None, None);
    let release = releases::desktop_release(target)?;
    if installed
        && discovery::desktop_installation(destination)
            .and_then(|item| item.version)
            .as_deref()
            == Some(release.version.as_str())
    {
        return Ok(format!("{display_name} v{} is already up to date.", release.version));
    }

    let patch_snapshot = crate::patches::snapshot_for_target(target);

    emit_log(
        app,
        format!(
            "{} {display_name} v{}…",
            if installed { "Updating" } else { "Installing" },
            release.version
        ),
        "info",
    );

    let staging_parent = match strategy {
        SwapStrategy::UserParentRename if installed => destination
            .parent()
            .filter(|p| p.is_dir())
            .unwrap_or(data_dir)
            .to_path_buf(),
        _ => {
            fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
            data_dir.to_path_buf()
        }
    };

    let work = tempfile::tempdir_in(&staging_parent)
        .or_else(|_| tempfile::tempdir_in(data_dir))
        .map_err(|e| format!("Could not create staging directory: {e}"))?;
    let archive = work.path().join("package.tar.gz");
    download_to_file_with_progress(
        app,
        target,
        &release.url,
        &archive,
        MAX_DOWNLOAD,
        official_archive,
    )?;

    emit_progress(app, target, "Extracting and verifying package…", Some(93), None, None, None);
    let unpacked = work.path().join("unpacked");
    fs::create_dir(&unpacked).map_err(|e| e.to_string())?;
    let package = unpack(&archive, &unpacked, target, &release.version)?;

    if installed && !running_pids(destination).is_empty() {
        return Err(format!(
            "{display_name} was started while downloading. Close it and try again."
        ));
    }

    emit_progress(app, target, "Applying files to disk…", Some(97), None, None, None);
    match strategy {
        SwapStrategy::UserParentRename => {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
            }
            swap_via_parent(&package, destination, slug, installed)?;
        }
        SwapStrategy::UserInDirSwap => {
            swap_inside_dir(&package, destination)?;
        }
        SwapStrategy::Elevated(method) => {
            swap_elevated(method, sudo_password, &package, destination, installed)?;
        }
    }

    ensure_user_shortcuts(destination, slug, display_name, bin_name, !installed);

    for warn in crate::patches::restore_for_target(target, &patch_snapshot, sudo_password) {
        emit_log(app, warn, "warn");
    }

    Ok(format!(
        "{} {display_name} v{}",
        if installed { "Updated" } else { "Installed" },
        release.version
    ))
}

fn swap_via_parent(
    package: &Path,
    destination: &Path,
    slug: &str,
    installed: bool,
) -> Result<(), String> {
    let parent = destination.parent().ok_or("Invalid destination path.")?;
    // Ensure package is on the same filesystem as destination for atomic rename
    let local_stage_holder;
    let stage_path = if fs::rename(package, parent.join(format!(".{slug}.stage-probe"))).is_ok() {
        let probed = parent.join(format!(".{slug}.stage-probe"));
        local_stage_holder = None;
        probed
    } else {
        let holder = tempfile::tempdir_in(parent)
            .map_err(|e| format!("Could not stage in {}: {e}", parent.display()))?;
        let target_copy = holder.path().join("pkg");
        copy_tree(package, &target_copy)
            .map_err(|e| format!("Could not copy staged package: {e}"))?;
        local_stage_holder = Some(holder);
        target_copy
    };

    let backup = parent.join(format!(".{slug}.agy-backup"));
    let _ = fs::remove_dir_all(&backup);

    if installed {
        fs::rename(destination, &backup)
            .map_err(|e| format!("Could not move previous installation: {e}"))?;
    }
    if let Err(err) = fs::rename(&stage_path, destination) {
        let _ = fs::remove_dir_all(&stage_path);
        if installed {
            let _ = fs::rename(&backup, destination);
        }
        drop(local_stage_holder);
        return Err(format!("Could not activate new installation: {err}"));
    }
    if installed {
        let _ = fs::remove_dir_all(&backup);
    }
    drop(local_stage_holder);
    Ok(())
}

fn swap_inside_dir(package: &Path, destination: &Path) -> Result<(), String> {
    let backup = destination.join(".agy-prev-backup");
    let stage = destination.join(".agy-next-stage");
    let _ = fs::remove_dir_all(&backup);
    let _ = fs::remove_dir_all(&stage);

    copy_tree(package, &stage).map_err(|e| format!("Could not stage files in {}: {e}", destination.display()))?;
    fs::create_dir_all(&backup).map_err(|e| e.to_string())?;

    let mut moved_old = Vec::new();
    for entry in fs::read_dir(destination).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name == ".agy-prev-backup" || name == ".agy-next-stage" {
            continue;
        }
        let from = destination.join(&name);
        let to = backup.join(&name);
        if let Err(err) = fs::rename(&from, &to) {
            for prev_name in moved_old {
                let _ = fs::rename(backup.join(&prev_name), destination.join(&prev_name));
            }
            let _ = fs::remove_dir_all(&stage);
            let _ = fs::remove_dir_all(&backup);
            return Err(format!("Could not prepare in-place update: {err}"));
        }
        moved_old.push(name);
    }

    let mut moved_new = Vec::new();
    for entry in fs::read_dir(&stage).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let from = stage.join(&name);
        let to = destination.join(&name);
        if let Err(err) = fs::rename(&from, &to) {
            for new_name in moved_new {
                let _ = fs::remove_dir_all(destination.join(&new_name));
                let _ = fs::remove_file(destination.join(&new_name));
            }
            for prev_name in moved_old {
                let _ = fs::rename(backup.join(&prev_name), destination.join(&prev_name));
            }
            let _ = fs::remove_dir_all(&stage);
            let _ = fs::remove_dir_all(&backup);
            return Err(format!("Could not finalize in-place update: {err}"));
        }
        moved_new.push(name);
    }

    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_dir_all(&backup);
    Ok(())
}

fn swap_elevated(
    method: AuthMethod,
    sudo_password: Option<&str>,
    package: &Path,
    destination: &Path,
    installed: bool,
) -> Result<(), String> {
    let parent = destination.parent().ok_or("Invalid destination path.")?;
    let owner_spec = if installed {
        fs::metadata(destination)
            .map(|m| format!("{}:{}", m.uid(), m.gid()))
            .unwrap_or_else(|_| "0:0".into())
    } else {
        "0:0".into()
    };

    let script = r#"
src="$1"
parent="$2"
dest="$3"
owner="$4"
stage="$parent/.agy-elevated-stage.$$"
backup="$parent/.agy-elevated-backup.$$"
mkdir -p "$parent"
rm -rf "$stage" "$backup"
cp -a "$src" "$stage"
chown -R "$owner" "$stage"
if [ -e "$dest" ]; then
    mv "$dest" "$backup"
fi
if mv "$stage" "$dest"; then
    rm -rf "$backup"
else
    rm -rf "$stage"
    if [ -e "$backup" ]; then
        mv "$backup" "$dest"
    fi
    exit 1
fi
"#;

    privilege::run_elevated_sh(
        method,
        sudo_password,
        script,
        &[
            package.as_os_str(),
            parent.as_os_str(),
            destination.as_os_str(),
            OsStr::new(&owner_spec),
        ],
        "desktop installation",
    )
}

pub(crate) fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    if meta.is_symlink() {
        let target = fs::read_link(src)?;
        symlink(target, dst)?;
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o777))?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(src, dst)?;
    fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o777))?;
    Ok(())
}

fn find_bundled_icon(destination: &Path, slug: &str) -> Option<PathBuf> {
    let candidates = [
        destination.join("resources/app/resources/linux/code.png"),
        destination.join("resources/app/resources/linux/icon.png"),
        destination.join(format!("{slug}.png")),
        destination.join("resources/icon.png"),
        destination.join("usr/share/pixmaps").join(format!("{slug}.png")),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn ensure_user_shortcuts(
    destination: &Path,
    slug: &str,
    display_name: &str,
    bin_name: &str,
    fresh_install: bool,
) {
    let Some(home) = home_dir() else {
        return;
    };
    let existing_shortcuts = find_matching_desktop_files(destination);
    if existing_shortcuts.is_empty() || fresh_install {
        let apps_dir = home.join(".local/share/applications");
        if fs::create_dir_all(&apps_dir).is_ok() {
            let exec_path = destination.join(bin_name);
            let exec_str = if exec_path.to_string_lossy().contains(' ') {
                format!("\"{}\" %U", exec_path.display())
            } else {
                format!("{} %U", exec_path.display())
            };
            let icon_val = find_bundled_icon(destination, slug)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| slug.to_owned());
            let categories = if slug == "antigravity-ide" {
                "Development;IDE;"
            } else {
                "Development;"
            };
            let content = format!(
                "[Desktop Entry]\nVersion=1.0\nName={display_name}\nComment=Agentic Development Platform\nExec={exec_str}\nIcon={icon_val}\nTerminal=false\nType=Application\nCategories={categories}\nStartupWMClass={slug}\nMimeType=x-scheme-handler/{slug};\n"
            );
            let _ = fs::write(apps_dir.join(format!("{slug}.desktop")), content);
        }
    }

    if fresh_install {
        let bin_dir = home.join(".local/bin");
        if fs::create_dir_all(&bin_dir).is_ok() {
            let link_path = bin_dir.join(bin_name);
            if link_path.symlink_metadata().is_err() {
                let _ = symlink(destination.join(bin_name), link_path);
            }
        }
    }
}

pub(crate) fn has_running_in_dir(path: &Path) -> bool {
    !running_pids(path).is_empty()
}

pub(crate) fn stop_running_in_dir(path: &Path) {
    let pids = running_pids(path);
    if !pids.is_empty() {
        terminate_pids(&pids, path);
    }
}

pub(crate) fn write_desktop_user_shortcuts(
    destination: &Path,
    slug: &str,
    display_name: &str,
    bin_name: &str,
) {
    let Some(home) = home_dir() else {
        return;
    };
    let apps_dir = home.join(".local/share/applications");
    if fs::create_dir_all(&apps_dir).is_ok() {
        let exec_path = destination.join(bin_name);
        let exec_str = if exec_path.to_string_lossy().contains(' ') {
            format!("\"{}\" %U", exec_path.display())
        } else {
            format!("{} %U", exec_path.display())
        };
        let icon_val = find_bundled_icon(destination, slug)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| slug.to_owned());
        let categories = if slug == "antigravity-ide" {
            "Development;IDE;"
        } else {
            "Development;"
        };
        let content = format!(
            "[Desktop Entry]\nVersion=1.0\nName={display_name}\nComment=Agentic Development Platform\nExec={exec_str}\nIcon={icon_val}\nTerminal=false\nType=Application\nCategories={categories}\nStartupWMClass={slug}\nMimeType=x-scheme-handler/{slug};\n"
        );
        let _ = fs::write(apps_dir.join(format!("{slug}.desktop")), content);
    }

    let bin_dir = home.join(".local/bin");
    if fs::create_dir_all(&bin_dir).is_ok() {
        let link_path = bin_dir.join(bin_name);
        if link_path
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_symlink())
        {
            let _ = fs::remove_file(&link_path);
        }
        if link_path.symlink_metadata().is_err() {
            let _ = symlink(destination.join(bin_name), link_path);
        }
    }
}

pub(crate) fn desktop_install_removal_needs_root(destination: &Path) -> bool {
    if system_owning_package(destination).is_some() {
        return true;
    }
    if !can_unlink_or_replace_in_parent(destination) || !is_tree_writable_by_user(destination) {
        return true;
    }
    find_matching_desktop_files(destination)
        .into_iter()
        .chain(find_matching_symlinks(destination))
        .any(|item| !can_unlink_or_replace_in_parent(&item))
}

pub(crate) fn remove_desktop_install_at(
    destination: &Path,
    slug: &str,
    display_name: &str,
    auth: Option<AuthMethod>,
    sudo_password: Option<&str>,
) -> Result<(), String> {
    if destination.parent().is_none() || destination == Path::new("/") {
        return Err("Refused to remove unsafe root directory.".into());
    }

    let sys_pkg = system_owning_package(destination);
    let shortcuts = find_matching_desktop_files(destination);
    let symlinks = find_matching_symlinks(destination);
    let dest_needs_root =
        !can_unlink_or_replace_in_parent(destination) || !is_tree_writable_by_user(destination);

    let mut user_files = Vec::new();
    let mut root_files = Vec::new();
    for item in shortcuts.into_iter().chain(symlinks) {
        if can_unlink_or_replace_in_parent(&item) {
            user_files.push(item);
        } else {
            root_files.push(item);
        }
    }

    for file in &user_files {
        let _ = fs::remove_file(file);
    }

    let needs_elevation = sys_pkg.is_some() || dest_needs_root || !root_files.is_empty();
    if needs_elevation {
        let method = auth.ok_or_else(|| {
            format!(
                "Administrator privileges are required to remove old {display_name} files at {}.",
                destination.display()
            )
        })?;
        let (mgr_tag, pkg_arg) = sys_pkg
            .map(|(m, p)| (m.as_tag(), p))
            .unwrap_or(("", String::new()));
        let dest_arg = if dest_needs_root || !pkg_arg.is_empty() {
            destination.as_os_str().to_os_string()
        } else {
            OsString::new()
        };

        if !dest_needs_root && destination.exists() {
            fs::remove_dir_all(destination)
                .map_err(|e| format!("Could not remove {}: {e}", destination.display()))?;
        }

        let mut args: Vec<OsString> = vec![
            OsString::from(mgr_tag),
            OsString::from(&pkg_arg),
            dest_arg,
        ];
        args.extend(root_files.iter().map(|p| p.as_os_str().to_os_string()));
        let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();

        let script = r#"
mgr="$1"
pkg="$2"
dest="$3"
shift 3
if [ -n "$pkg" ]; then
    case "$mgr" in
        dpkg) DEBIAN_FRONTEND=noninteractive dpkg --remove "$pkg" >/dev/null 2>&1 || true ;;
        rpm) rpm -e "$pkg" >/dev/null 2>&1 || true ;;
        pacman) pacman -R --noconfirm "$pkg" >/dev/null 2>&1 || true ;;
    esac
fi
if [ -n "$dest" ] && [ "$dest" != "/" ] && [ -e "$dest" ]; then
    rm -rf -- "$dest"
fi
if [ "$#" -gt 0 ]; then
    rm -f -- "$@"
fi
"#;
        privilege::run_elevated_sh(
            method,
            sudo_password,
            script,
            &arg_refs,
            &format!("remove old {display_name}"),
        )?;
    } else if destination.exists() {
        fs::remove_dir_all(destination)
            .map_err(|e| format!("Could not remove {}: {e}", destination.display()))?;
    }

    if let Some(parent) = destination.parent() {
        if is_dir_writable(parent) {
            let _ = fs::remove_dir_all(parent.join(format!(".{slug}.agy-backup")));
        }
    }
    Ok(())
}

fn find_matching_desktop_files(destination: &Path) -> Vec<PathBuf> {
    let canonical_dest = destination.canonicalize().ok();
    let mut dirs = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
    ];
    if let Some(home) = home_dir() {
        dirs.insert(0, home.join(".local/share/applications"));
        dirs.push(home.join("Desktop"));
    }

    let mut matched = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(exec_path) = discovery::desktop_entry_executable(&text) else {
                continue;
            };
            let points_here = exec_path.starts_with(destination)
                || canonical_dest.as_ref().is_some_and(|canon| {
                    exec_path.starts_with(canon)
                        || exec_path
                            .canonicalize()
                            .is_ok_and(|real_exec| real_exec.starts_with(canon))
                });
            if points_here && !matched.contains(&path) {
                matched.push(path);
            }
        }
    }
    matched
}

fn find_matching_symlinks(destination: &Path) -> Vec<PathBuf> {
    let canonical_dest = destination.canonicalize().ok();
    let mut dirs = vec![PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")];
    if let Some(home) = home_dir() {
        dirs.insert(0, home.join(".local/bin"));
    }

    let mut matched = Vec::new();
    for dir in dirs {
        for name in ["antigravity", "Antigravity", "antigravity-ide"] {
            let candidate = dir.join(name);
            let Ok(meta) = candidate.symlink_metadata() else {
                continue;
            };
            if !meta.is_symlink() {
                continue;
            }
            let Ok(link_target) = fs::read_link(&candidate) else {
                continue;
            };
            let resolved = if link_target.is_absolute() {
                link_target
            } else {
                dir.join(link_target)
            };
            let points_here = resolved.starts_with(destination)
                || canonical_dest.as_ref().is_some_and(|canon| {
                    resolved.starts_with(canon)
                        || resolved
                            .canonicalize()
                            .is_ok_and(|real| real.starts_with(canon))
                });
            if points_here && !matched.contains(&candidate) {
                matched.push(candidate);
            }
        }
    }
    matched
}

#[derive(Clone, Copy)]
enum SystemPkgManager {
    Dpkg,
    Rpm,
    Pacman,
}

impl SystemPkgManager {
    fn as_tag(self) -> &'static str {
        match self {
            Self::Dpkg => "dpkg",
            Self::Rpm => "rpm",
            Self::Pacman => "pacman",
        }
    }
}

fn system_owning_package(destination: &Path) -> Option<(SystemPkgManager, String)> {
    let canonical = destination.canonicalize().ok()?;

    if let Ok(out) = Command::new("dpkg")
        .arg("-S")
        .arg(&canonical)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout);
            if let Some(pkg) = line
                .lines()
                .next()
                .and_then(|l| l.split(':').next())
                .map(str::trim)
                .filter(|p| p.starts_with("antigravity"))
            {
                return Some((SystemPkgManager::Dpkg, pkg.to_owned()));
            }
        }
    }

    if let Ok(out) = Command::new("rpm")
        .args(["-qf", "--queryformat", "%{NAME}\n"])
        .arg(&canonical)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout);
            if let Some(pkg) = line
                .lines()
                .next()
                .map(str::trim)
                .filter(|p| p.starts_with("antigravity"))
            {
                return Some((SystemPkgManager::Rpm, pkg.to_owned()));
            }
        }
    }

    if let Ok(out) = Command::new("pacman")
        .arg("-Qoq")
        .arg(&canonical)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout);
            if let Some(pkg) = line
                .lines()
                .next()
                .map(str::trim)
                .filter(|p| p.starts_with("antigravity"))
            {
                return Some((SystemPkgManager::Pacman, pkg.to_owned()));
            }
        }
    }

    None
}

fn uninstall_desktop(
    app: &AppHandle,
    destination: &Path,
    slug: &str,
    display_name: &str,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    if destination.parent().is_none() || destination == Path::new("/") {
        return Err("Refused to remove unsafe root directory.".into());
    }

    let sys_pkg = system_owning_package(destination);
    let shortcuts = find_matching_desktop_files(destination);
    let symlinks = find_matching_symlinks(destination);

    let dest_needs_root =
        !can_unlink_or_replace_in_parent(destination) || !is_tree_writable_by_user(destination);

    let mut user_files = Vec::new();
    let mut root_files = Vec::new();
    for item in shortcuts.into_iter().chain(symlinks.into_iter()) {
        if can_unlink_or_replace_in_parent(&item) {
            user_files.push(item);
        } else {
            root_files.push(item);
        }
    }

    let needs_elevation = sys_pkg.is_some() || dest_needs_root || !root_files.is_empty();
    let auth_method = if needs_elevation {
        let reason = format!(
            "Administrator privileges are required to completely remove {display_name} and its system shortcuts."
        );
        Some(privilege::verify_elevation(sudo_password, &reason)?)
    } else {
        None
    };

    for file in &user_files {
        let _ = fs::remove_file(file);
    }

    if let Some(method) = auth_method {
        let (mgr_tag, pkg_arg) = sys_pkg
            .map(|(m, p)| (m.as_tag(), p))
            .unwrap_or(("", String::new()));
        let dest_arg = if dest_needs_root || !pkg_arg.is_empty() {
            destination.as_os_str().to_os_string()
        } else {
            OsString::new()
        };

        if !dest_needs_root && destination.exists() {
            fs::remove_dir_all(destination)
                .map_err(|e| format!("Could not remove {}: {e}", destination.display()))?;
        }

        let mut args: Vec<OsString> = vec![
            OsString::from(mgr_tag),
            OsString::from(&pkg_arg),
            dest_arg,
        ];
        args.extend(root_files.iter().map(|p| p.as_os_str().to_os_string()));
        let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();

        let script = r#"
mgr="$1"
pkg="$2"
dest="$3"
shift 3
if [ -n "$pkg" ]; then
    case "$mgr" in
        dpkg) DEBIAN_FRONTEND=noninteractive dpkg --remove "$pkg" >/dev/null 2>&1 || true ;;
        rpm) rpm -e "$pkg" >/dev/null 2>&1 || true ;;
        pacman) pacman -R --noconfirm "$pkg" >/dev/null 2>&1 || true ;;
    esac
fi
if [ -n "$dest" ] && [ "$dest" != "/" ] && [ -e "$dest" ]; then
    rm -rf -- "$dest"
fi
if [ "$#" -gt 0 ]; then
    rm -f -- "$@"
fi
"#;
        privilege::run_elevated_sh(
            method,
            sudo_password,
            script,
            &arg_refs,
            &format!("uninstall {display_name}"),
        )?;
    } else if destination.exists() {
        fs::remove_dir_all(destination)
            .map_err(|e| format!("Could not remove {}: {e}", destination.display()))?;
    }

    // Also clean up any stale backup sibling if writable
    if let Some(parent) = destination.parent() {
        let _ = fs::remove_dir_all(parent.join(format!(".{slug}.agy-backup")));
    }

    emit_log(
        app,
        format!("Removed {display_name} and shortcuts (user settings and profiles kept)."),
        "ok",
    );
    Ok(format!("Uninstalled {display_name}"))
}

fn official_archive(url: &Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !url.path().ends_with(".tar.gz")
    {
        return false;
    }
    match url.host_str() {
        Some("storage.googleapis.com") => {
            url.path().starts_with("/antigravity-public/antigravity-hub/")
        }
        Some("edgedl.me.gvt1.com") => {
            url.path().starts_with("/edgedl/release2/j0qc3/antigravity/stable/")
        }
        _ => false,
    }
}

fn unpack(archive: &Path, output: &Path, target: Target, version: &str) -> Result<PathBuf, String> {
    let result = Command::new("tar")
        .args([
            "--extract",
            "--no-same-owner",
            "--no-same-permissions",
            "--keep-old-files",
            "--file",
        ])
        .arg(archive)
        .arg("--directory")
        .arg(output)
        .env_remove("TAR_OPTIONS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("Could not start tar: {error}"))?;
    if !result.status.success() {
        return Err(format!(
            "Could not extract the desktop installer: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    let mut entries = fs::read_dir(output).map_err(|error| error.to_string())?;
    let package = entries
        .next()
        .ok_or("The desktop installer archive is empty.")?
        .map_err(|error| error.to_string())?
        .path();
    if entries.next().is_some() || !package.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err("The desktop installer archive has an unexpected directory layout.".into());
    }
    let canonical = package.canonicalize().map_err(|error| error.to_string())?;
    verify_tree(&canonical, &canonical)
        .map_err(|error| format!("Invalid desktop installer archive: {error}"))?;
    let found = discovery::desktop_installation(&package)
        .ok_or("The desktop installer did not contain a recognized Antigravity application.")?;
    if found.target != target || found.version.as_deref() != Some(version) {
        return Err(
            "The extracted application does not match the requested product and version.".into(),
        );
    }
    Ok(package)
}

fn verify_tree(root: &Path, path: &Path) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if metadata.is_symlink() {
        let target = fs::read_link(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("A link has no parent directory."))?;
        let mut depth = parent
            .strip_prefix(root)
            .map_err(io::Error::other)?
            .components()
            .count();
        for component in target.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(_) => depth += 1,
                Component::ParentDir if depth > 0 => depth -= 1,
                _ => {
                    return Err(io::Error::other(
                        "The archive contains a link outside the package.",
                    ))
                }
            }
        }
        if !path.canonicalize()?.starts_with(root) {
            return Err(io::Error::other(
                "The archive contains a link outside the package.",
            ));
        }
        return Ok(());
    }
    if !metadata.is_dir() && (!metadata.is_file() || metadata.nlink() != 1) {
        return Err(io::Error::other(
            "The archive contains a special file or hard link.",
        ));
    }
    let mode = metadata.mode() & 0o7777;
    if mode & 0o7000 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            verify_tree(root, &child?.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_in_place_inside_user_owned_dir_when_parent_is_locked() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("antigravity");
        let pkg = root.path().join("pkg");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("old.txt"), "v1").unwrap();
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("new.txt"), "v2").unwrap();

        swap_inside_dir(&pkg, &dest).unwrap();
        assert!(!dest.join("old.txt").exists());
        assert_eq!(fs::read_to_string(dest.join("new.txt")).unwrap(), "v2");
    }

    #[test]
    fn rejects_extracted_symlinks_to_siblings() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("package");
        fs::create_dir(&package).unwrap();
        fs::write(root.path().join("sibling"), "outside").unwrap();
        symlink("../sibling", package.join("link")).unwrap();
        assert!(verify_tree(&package, &package).is_err());
    }

    #[test]
    fn stages_only_the_expected_product_and_version() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("package");
        fs::create_dir_all(package.join("resources/app")).unwrap();
        fs::write(
            package.join("resources/app/package.json"),
            br#"{"name":"antigravity","version":"7.8.9"}"#,
        )
        .unwrap();
        let executable = package.join("antigravity");
        fs::write(&executable, []).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let archive = root.path().join("fixture.tar.gz");
        let status = Command::new("tar")
            .args(["--create", "--gzip", "--file"])
            .arg(&archive)
            .arg("--directory")
            .arg(root.path())
            .arg("package")
            .env_remove("TAR_OPTIONS")
            .status()
            .unwrap();
        assert!(status.success());

        let output = root.path().join("output");
        fs::create_dir(&output).unwrap();
        assert_eq!(
            unpack(&archive, &output, Target::App, "7.8.9").unwrap(),
            output.join("package")
        );

        let other_output = root.path().join("other-output");
        fs::create_dir(&other_output).unwrap();
        let error = unpack(&archive, &other_output, Target::App, "7.8.10").unwrap_err();
        assert!(error.contains("does not match"));
    }
}
