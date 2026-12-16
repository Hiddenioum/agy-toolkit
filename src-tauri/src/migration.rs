use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationTaskItem {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub from_path: Option<String>,
    pub to_path: Option<String>,
    pub requires_password: bool,
    pub will_close_running: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationPlan {
    pub needed: bool,
    pub requires_password: bool,
    pub has_running_apps: bool,
    pub summary: String,
    pub items: Vec<MigrationTaskItem>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationOutcome {
    pub restarted: bool,
    pub summary: String,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MigrationProgressEvent {
    phase: String,
    percent: Option<u8>,
    done: bool,
}

#[cfg(not(target_os = "linux"))]
pub fn check_plan() -> MigrationPlan {
    MigrationPlan::default()
}

#[cfg(not(target_os = "linux"))]
pub fn run_migration(
    _app: &tauri::AppHandle,
    _sudo_password: Option<&str>,
) -> Result<MigrationOutcome, String> {
    Ok(MigrationOutcome {
        restarted: false,
        summary: String::new(),
    })
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use super::*;
    use crate::discovery::{self, Installation, Target};
    use crate::installs::{linux as linux_inst, privilege};
    use crate::patches;
    use crate::updater::{self, InstallKind};
    use std::fs::{self, File};
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use tauri::{AppHandle, Emitter, Manager};

    struct DesktopMigrationCandidate {
        slug: &'static str,
        display_name: &'static str,
        bin_name: &'static str,
        src: PathBuf,
        dest: PathBuf,
        requires_password: bool,
        will_close_running: bool,
    }

    struct CliMigrationCandidate {
        src: PathBuf,
        dest: PathBuf,
        requires_password: bool,
    }

    struct ResolvedPlan {
        public_plan: MigrationPlan,
        self_kind: Option<InstallKind>,
        desktops: Vec<DesktopMigrationCandidate>,
        cli: Option<CliMigrationCandidate>,
        home: Option<PathBuf>,
    }

    fn home_dir() -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn emit_progress(app: &AppHandle, phase: impl Into<String>, percent: Option<u8>, done: bool) {
        let _ = app.emit(
            "migration-progress",
            MigrationProgressEvent {
                phase: phase.into(),
                percent,
                done,
            },
        );
    }

    struct ProgressGuard(AppHandle);
    impl Drop for ProgressGuard {
        fn drop(&mut self) {
            emit_progress(&self.0, String::new(), None, true);
        }
    }

    fn resolved_current_exe() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let raw = exe.to_string_lossy();
        Some(
            raw.strip_suffix(" (deleted)")
                .map(PathBuf::from)
                .unwrap_or(exe),
        )
    }

    fn is_same_location(a: &Path, b: &Path) -> bool {
        if a == b {
            return true;
        }
        match (a.canonicalize(), b.canonicalize()) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }

    fn is_under_home_local(path: &Path, home: &Path) -> bool {
        let user_local = home.join(".local");
        let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let canon_local = user_local.canonicalize().unwrap_or(user_local);
        path.starts_with(&canon_local) || canon.starts_with(&canon_local)
    }

    fn find_desktop_candidate(
        installs: &[Installation],
        target: Target,
        slug: &'static str,
        display_name: &'static str,
        bin_name: &'static str,
        home: &Path,
    ) -> Option<DesktopMigrationCandidate> {
        let dest = home.join(".local/opt").join(slug);
        if discovery::desktop_installation(&dest).is_some() {
            return None;
        }
        let item = installs
            .iter()
            .filter(|i| i.target == target)
            .find(|i| !is_under_home_local(Path::new(&i.path), home))?;
        let src = PathBuf::from(&item.path);
        if is_same_location(&src, &dest) {
            return None;
        }
        let requires_password = linux_inst::desktop_install_removal_needs_root(&src);
        let will_close_running = linux_inst::has_running_in_dir(&src);
        Some(DesktopMigrationCandidate {
            slug,
            display_name,
            bin_name,
            src,
            dest,
            requires_password,
            will_close_running,
        })
    }

    fn find_cli_candidate(installs: &[Installation], home: &Path) -> Option<CliMigrationCandidate> {
        let dest = home.join(".local/bin/agy");
        let user_bin_dir = home.join(".local/bin");
        if dest.exists() && !dest.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return None;
        }
        let item = installs.iter().filter(|i| i.target == Target::Cli).find(|i| {
            let p = Path::new(&i.path);
            !p.components().any(|c| c.as_os_str() == ".gemini")
                && !p.starts_with(&user_bin_dir)
                && !is_under_home_local(p, home)
        })?;
        let src = PathBuf::from(&item.path);
        if is_same_location(&src, &dest) {
            return None;
        }
        let real = patches::real_binary_path(&src);
        let needs_root = !privilege::can_unlink_or_replace_in_parent(&src)
            || (real.is_file() && !privilege::can_unlink_or_replace_in_parent(&real));
        Some(CliMigrationCandidate {
            src,
            dest,
            requires_password: needs_root,
        })
    }

    fn build_resolved_plan() -> ResolvedPlan {
        let kind = updater::detect_install_kind();
        if kind == InstallKind::DevBuild {
            return ResolvedPlan {
                public_plan: MigrationPlan::default(),
                self_kind: None,
                desktops: Vec::new(),
                cli: None,
                home: None,
            };
        }

        let Some(home) = home_dir() else {
            return ResolvedPlan {
                public_plan: MigrationPlan::default(),
                self_kind: None,
                desktops: Vec::new(),
                cli: None,
                home: None,
            };
        };

        let mut items = Vec::new();
        let mut self_kind = None;

        if matches!(kind, InstallKind::LinuxDeb | InstallKind::LinuxRpm) {
            let from_exe = resolved_current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "/usr/bin/agy-toolkit".to_owned());
            let dest_dir = home.join(".local/opt/agy-toolkit");
            let pkg_label = if kind == InstallKind::LinuxDeb {
                ".deb"
            } else {
                ".rpm"
            };
            items.push(MigrationTaskItem {
                id: "self".into(),
                title: "Move AGY Toolkit to user directory (~/.local)".into(),
                detail: format!(
                    "Copy AGY Toolkit to {}, create ~/.local launcher & shortcut, and remove the old {pkg_label} system package.",
                    dest_dir.display()
                ),
                from_path: Some(from_exe),
                to_path: Some(dest_dir.display().to_string()),
                requires_password: true,
                will_close_running: false,
            });
            self_kind = Some(kind);
        }

        let installs = discovery::scan();
        let mut desktops = Vec::new();
        for (target, slug, display_name, bin_name) in [
            (Target::App, "antigravity", "Antigravity", "antigravity"),
            (
                Target::Ide,
                "antigravity-ide",
                "Antigravity IDE",
                "antigravity-ide",
            ),
        ] {
            if let Some(cand) =
                find_desktop_candidate(&installs, target, slug, display_name, bin_name, &home)
            {
                let close_note = if cand.will_close_running {
                    " (running app will be closed first)"
                } else {
                    ""
                };
                items.push(MigrationTaskItem {
                    id: format!("desktop:{slug}"),
                    title: format!("Move {display_name} to user directory"),
                    detail: format!(
                        "Move {} to {} keeping all patches intact{close_note}.",
                        cand.src.display(),
                        cand.dest.display()
                    ),
                    from_path: Some(cand.src.display().to_string()),
                    to_path: Some(cand.dest.display().to_string()),
                    requires_password: cand.requires_password,
                    will_close_running: cand.will_close_running,
                });
                desktops.push(cand);
            }
        }

        let cli = find_cli_candidate(&installs, &home);
        if let Some(ref cand) = cli {
            items.push(MigrationTaskItem {
                id: "cli".into(),
                title: "Move Antigravity CLI to ~/.local/bin/agy".into(),
                detail: format!(
                    "Move {} to {} and remove the old system binary.",
                    cand.src.display(),
                    cand.dest.display()
                ),
                from_path: Some(cand.src.display().to_string()),
                to_path: Some(cand.dest.display().to_string()),
                requires_password: cand.requires_password,
                will_close_running: false,
            });
        }

        let needed = !items.is_empty();
        let requires_password = items.iter().any(|i| i.requires_password);
        let has_running_apps = items.iter().any(|i| i.will_close_running);
        let summary = if needed {
            "AGY Toolkit updated. To enable password-free automatic background updates on Linux, the following items should move into your user folder (~/.local):".to_owned()
        } else {
            String::new()
        };

        ResolvedPlan {
            public_plan: MigrationPlan {
                needed,
                requires_password,
                has_running_apps,
                summary,
                items,
            },
            self_kind,
            desktops,
            cli,
            home: Some(home),
        }
    }

    pub fn check_plan() -> MigrationPlan {
        build_resolved_plan().public_plan
    }

    fn verify_elf_executable(path: &Path) -> Result<(), String> {
        let mut magic = [0u8; 4];
        let mut f =
            File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
        let n = f
            .read(&mut magic)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        if n < 4 || &magic != b"\x7fELF" {
            return Err(format!(
                "{} is not a valid ELF executable.",
                path.display()
            ));
        }
        Ok(())
    }

    fn migrate_desktop_app(
        cand: &DesktopMigrationCandidate,
        auth: Option<privilege::AuthMethod>,
        sudo_password: Option<&str>,
    ) -> Result<(), String> {
        linux_inst::stop_running_in_dir(&cand.src);

        let dest_parent = cand
            .dest
            .parent()
            .ok_or("Invalid user install parent directory.")?;
        fs::create_dir_all(dest_parent)
            .map_err(|e| format!("Could not create {}: {e}", dest_parent.display()))?;

        let stage_holder = tempfile::tempdir_in(dest_parent)
            .map_err(|e| format!("Could not stage {} migration: {e}", cand.display_name))?;
        let staged_dir = stage_holder.path().join(cand.slug);
        linux_inst::copy_tree(&cand.src, &staged_dir).map_err(|e| {
            format!(
                "Could not copy {} to {}: {e}",
                cand.src.display(),
                dest_parent.display()
            )
        })?;

        let staged_bin = staged_dir.join(cand.bin_name);
        let staged_real = patches::real_binary_path(&staged_bin);
        if !staged_bin.is_file() && !staged_real.is_file() {
            return Err(format!(
                "Copied {} installation is missing {}.",
                cand.display_name, cand.bin_name
            ));
        }

        fs::rename(&staged_dir, &cand.dest).map_err(|e| {
            format!(
                "Could not activate {} at {}: {e}",
                cand.display_name,
                cand.dest.display()
            )
        })?;
        drop(stage_holder);

        let dest_bin = cand.dest.join(cand.bin_name);
        let dest_real = patches::real_binary_path(&dest_bin);
        if !dest_bin.is_file() && !dest_real.is_file() {
            return Err(format!(
                "Destination verification failed for {}.",
                cand.display_name
            ));
        }

        linux_inst::write_desktop_user_shortcuts(
            &cand.dest,
            cand.slug,
            cand.display_name,
            cand.bin_name,
        );

        linux_inst::remove_desktop_install_at(
            &cand.src,
            cand.slug,
            cand.display_name,
            auth,
            sudo_password,
        )?;

        Ok(())
    }

    fn migrate_cli(
        cand: &CliMigrationCandidate,
        auth: Option<privilege::AuthMethod>,
        sudo_password: Option<&str>,
    ) -> Result<(), String> {
        let dest_parent = cand
            .dest
            .parent()
            .ok_or("Invalid ~/.local/bin directory.")?;
        fs::create_dir_all(dest_parent)
            .map_err(|e| format!("Could not create {}: {e}", dest_parent.display()))?;

        let src_real = patches::real_binary_path(&cand.src);
        let dest_real = patches::real_binary_path(&cand.dest);
        let src_proxy_sidecar = patches::proxy_sidecar_path(&cand.src);
        let dest_proxy_sidecar = patches::proxy_sidecar_path(&cand.dest);
        let mut src_region_os = src_real.as_os_str().to_os_string();
        src_region_os.push(".agy-region.json");
        let src_region = PathBuf::from(src_region_os);
        let mut dest_region_os = dest_real.as_os_str().to_os_string();
        dest_region_os.push(".agy-region.json");
        let dest_region = PathBuf::from(dest_region_os);

        let copy_one = |from: &Path, to: &Path, executable: bool| -> Result<(), String> {
            let mut tmp = tempfile::NamedTempFile::new_in(dest_parent)
                .map_err(|e| format!("Could not stage {}: {e}", to.display()))?;
            let mut src_f = File::open(from)
                .map_err(|e| format!("Could not read {}: {e}", from.display()))?;
            std::io::copy(&mut src_f, &mut tmp)
                .map_err(|e| format!("Could not copy {}: {e}", from.display()))?;
            if executable {
                fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755))
                    .map_err(|e| e.to_string())?;
            } else {
                fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o644))
                    .map_err(|e| e.to_string())?;
            }
            tmp.persist(to)
                .map_err(|e| format!("Could not write {}: {}", to.display(), e.error))?;
            Ok(())
        };

        if cand.src.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            let resolved = cand.src.canonicalize().map_err(|e| e.to_string())?;
            copy_one(&resolved, &cand.dest, true)?;
        } else {
            copy_one(&cand.src, &cand.dest, true)?;
        }
        if src_real.is_file() {
            copy_one(&src_real, &dest_real, true)?;
        }
        if src_proxy_sidecar.is_file() {
            copy_one(&src_proxy_sidecar, &dest_proxy_sidecar, false)?;
        }
        if src_region.is_file() {
            copy_one(&src_region, &dest_region, false)?;
        }

        if !cand.dest.is_file() {
            return Err("CLI verification failed in ~/.local/bin.".into());
        }

        let mut old_paths = vec![cand.src.clone()];
        if src_real.is_file() {
            old_paths.push(src_real);
        }
        if src_proxy_sidecar.is_file() {
            old_paths.push(src_proxy_sidecar);
        }
        if src_region.is_file() {
            old_paths.push(src_region);
        }

        let mut root_old = Vec::new();
        for p in old_paths {
            if privilege::can_unlink_or_replace_in_parent(&p) {
                let _ = fs::remove_file(&p);
            } else {
                root_old.push(p);
            }
        }
        if !root_old.is_empty() {
            let method = auth.ok_or("Administrator privileges are required to remove old CLI.")?;
            let refs: Vec<&std::ffi::OsStr> = root_old.iter().map(|p| p.as_os_str()).collect();
            privilege::run_elevated_sh(
                method,
                sudo_password,
                r#"rm -f -- "$@""#,
                &refs,
                "remove old Antigravity CLI",
            )?;
        }
        Ok(())
    }

    fn copy_self_and_remove_old_package(
        app: &AppHandle,
        self_kind: InstallKind,
        home: &Path,
        auth: Option<privilege::AuthMethod>,
        sudo_password: Option<&str>,
    ) -> Result<PathBuf, String> {
        let current_exe = resolved_current_exe()
            .ok_or("Could not resolve the current AGY Toolkit executable path.")?;
        verify_elf_executable(&current_exe)?;

        let dest_dir = home.join(".local/opt/agy-toolkit");
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("Could not create {}: {e}", dest_dir.display()))?;
        let dest_exe = dest_dir.join("agy-toolkit");
        let staged_exe = dest_dir.join(".agy-toolkit.new");

        {
            let mut src_f = File::open(&current_exe)
                .map_err(|e| format!("Could not read {}: {e}", current_exe.display()))?;
            let mut dst_f = File::create(&staged_exe)
                .map_err(|e| format!("Could not write {}: {e}", staged_exe.display()))?;
            std::io::copy(&mut src_f, &mut dst_f)
                .map_err(|e| format!("Could not copy AGY Toolkit: {e}"))?;
        }
        fs::set_permissions(&staged_exe, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("Could not set executable permission: {e}"))?;
        verify_elf_executable(&staged_exe)?;

        fs::rename(&staged_exe, &dest_exe)
            .map_err(|e| format!("Could not finalize {}: {e}", dest_exe.display()))?;
        updater::write_user_desktop_assets(&dest_dir, home)?;

        if !dest_exe.is_file() {
            return Err("AGY Toolkit binary verification failed in ~/.local.".into());
        }

        let method = auth.ok_or("Administrator privileges are required to remove the old system package.")?;
        let remove_script = match self_kind {
            InstallKind::LinuxDeb => {
                r#"DEBIAN_FRONTEND=noninteractive dpkg --remove agy-toolkit >/dev/null 2>&1 || DEBIAN_FRONTEND=noninteractive dpkg --purge agy-toolkit"#
            }
            InstallKind::LinuxRpm => r#"rpm -e agy-toolkit"#,
            _ => return Err("Unsupported old package type.".into()),
        };
        privilege::run_elevated_sh(
            method,
            sudo_password,
            remove_script,
            &[],
            "remove old AGY Toolkit system package",
        )?;

        if let Ok(cache_dir) = app.path().app_cache_dir() {
            let _ = fs::remove_dir_all(cache_dir.join("self-update"));
        }

        Ok(dest_exe)
    }

    pub fn run_migration(
        app: &AppHandle,
        sudo_password: Option<&str>,
    ) -> Result<MigrationOutcome, String> {
        let plan = build_resolved_plan();
        if !plan.public_plan.needed {
            return Ok(MigrationOutcome {
                restarted: false,
                summary: "All installations are already inside your user directory.".into(),
            });
        }
        let Some(home) = plan.home else {
            return Err("HOME directory is not set.".into());
        };

        let auth = if plan.public_plan.requires_password {
            Some(privilege::verify_elevation(
                sudo_password,
                "Administrator privileges are required once to clean up the old system installation paths.",
            )?)
        } else {
            None
        };

        let _guard = ProgressGuard(app.clone());
        let total_steps = plan.desktops.len()
            + usize::from(plan.cli.is_some())
            + usize::from(plan.self_kind.is_some());
        let mut done_steps = 0usize;
        let pct_for = |step: usize, total: usize| -> u8 {
            if total == 0 {
                100
            } else {
                (((step * 90) / total) + 5).min(98) as u8
            }
        };

        let mut moved_labels = Vec::new();

        for cand in &plan.desktops {
            emit_progress(
                app,
                format!("Moving {} to ~/.local…", cand.display_name),
                Some(pct_for(done_steps, total_steps)),
                false,
            );
            migrate_desktop_app(cand, auth, sudo_password)?;
            moved_labels.push(cand.display_name.to_owned());
            done_steps += 1;
        }

        if let Some(ref cand) = plan.cli {
            emit_progress(
                app,
                "Moving Antigravity CLI to ~/.local/bin…",
                Some(pct_for(done_steps, total_steps)),
                false,
            );
            migrate_cli(cand, auth, sudo_password)?;
            moved_labels.push("Antigravity CLI".to_owned());
            done_steps += 1;
        }

        if let Some(self_kind) = plan.self_kind {
            emit_progress(
                app,
                "Installing AGY Toolkit into ~/.local and removing old package…",
                Some(pct_for(done_steps, total_steps).max(90)),
                false,
            );
            let new_exe =
                copy_self_and_remove_old_package(app, self_kind, &home, auth, sudo_password)?;
            moved_labels.push("AGY Toolkit".to_owned());

            emit_progress(app, "Restarting from ~/.local…", Some(100), false);
            Command::new(&new_exe)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Migration completed, but could not relaunch AGY Toolkit: {e}"))?;

            app.exit(0);
            return Ok(MigrationOutcome {
                restarted: true,
                summary: format!("Moved {} to ~/.local.", moved_labels.join(", ")),
            });
        }

        emit_progress(app, "Migration complete.", Some(100), false);
        Ok(MigrationOutcome {
            restarted: false,
            summary: format!("Moved {} to ~/.local.", moved_labels.join(", ")),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;

        #[test]
        fn copy_tree_keeps_symlinks_modes_and_patch_sidecars() {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("src-app");
            let dst = root.path().join("dst-app");
            fs::create_dir_all(src.join("resources/bin")).unwrap();

            let real_bin = src.join("resources/bin/language_server.real");
            fs::write(&real_bin, b"\x7fELF_mock_ls").unwrap();
            fs::set_permissions(&real_bin, fs::Permissions::from_mode(0o755)).unwrap();

            let sidecar = src.join("resources/bin/language_server.agy-proxy.json");
            fs::write(&sidecar, br#"{"protocol":"socks5","host":"127.0.0.1","port":10808}"#)
                .unwrap();

            symlink("language_server.real", src.join("resources/bin/ls-link")).unwrap();

            linux_inst::copy_tree(&src, &dst).unwrap();

            let copied_bin = dst.join("resources/bin/language_server.real");
            assert_eq!(fs::read(&copied_bin).unwrap(), b"\x7fELF_mock_ls");
            assert_eq!(
                fs::metadata(&copied_bin).unwrap().permissions().mode() & 0o777,
                0o755
            );
            assert!(dst.join("resources/bin/language_server.agy-proxy.json").is_file());
            let link_meta = dst.join("resources/bin/ls-link").symlink_metadata().unwrap();
            assert!(link_meta.is_symlink());
            assert_eq!(
                fs::read_link(dst.join("resources/bin/ls-link")).unwrap(),
                PathBuf::from("language_server.real")
            );
        }

        #[test]
        fn write_user_desktop_assets_creates_icon_launcher_and_desktop_entry() {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().join("home");
            let install_dir = home.join(".local/opt/agy-toolkit");
            fs::create_dir_all(&install_dir).unwrap();
            let exe = install_dir.join("agy-toolkit");
            fs::write(&exe, b"\x7fELF_mock_toolkit").unwrap();
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();

            updater::write_user_desktop_assets(&install_dir, &home).unwrap();

            assert!(install_dir.join("icon.png").is_file());
            assert!(home
                .join(".local/share/icons/hicolor/128x128/apps/agy-toolkit.png")
                .is_file());
            let bin_link = home.join(".local/bin/agy-toolkit");
            assert!(bin_link.symlink_metadata().unwrap().is_symlink());
            assert_eq!(fs::read_link(&bin_link).unwrap(), exe);
            let desktop = fs::read_to_string(
                home.join(".local/share/applications/AGY Toolkit.desktop"),
            )
            .unwrap();
            assert!(desktop.contains(&format!("Exec={}", exe.display())));
            assert!(desktop.contains(&format!("Icon={}", install_dir.join("icon.png").display())));
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux_impl::{check_plan, run_migration};
