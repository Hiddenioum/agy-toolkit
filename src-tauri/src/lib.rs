pub mod discovery;
pub mod installs;
pub mod migration;
pub mod net;
pub mod patches;
pub mod profiles;
pub mod releases;
pub mod updater;

use discovery::Installation;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Manager};

#[derive(Default)]
struct ProfileState(Mutex<Option<profiles::Profiles>>);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedWindowState {
    width: f64,
    height: f64,
    x: Option<i32>,
    y: Option<i32>,
    #[serde(default)]
    maximized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MonitorRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ReconciledWindow {
    min_w: f64,
    min_h: f64,
    width: f64,
    height: f64,
    position: Option<(i32, i32)>,
    maximized: bool,
}

struct WindowTracker {
    path: PathBuf,
    started_at: std::time::Instant,
    is_wayland: bool,
    inner: Mutex<(SavedWindowState, u64)>,
}

impl WindowTracker {
    fn load(data_dir: &Path, initial_fallback: (f64, f64)) -> Arc<Self> {
        let path = data_dir.join("window-state.json");
        let is_wayland = cfg!(target_os = "linux")
            && std::env::var_os("WAYLAND_DISPLAY").is_some()
            && std::env::var("GDK_BACKEND").ok().as_deref() != Some("x11");
        let mut loaded = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<SavedWindowState>(&bytes).ok())
            .filter(|s| s.width >= 600.0 && s.height >= 400.0)
            .unwrap_or(SavedWindowState {
                width: initial_fallback.0,
                height: initial_fallback.1,
                x: None,
                y: None,
                maximized: false,
            });
        if is_wayland {
            loaded.x = None;
            loaded.y = None;
        }
        Arc::new(Self {
            path,
            started_at: std::time::Instant::now(),
            is_wayland,
            inner: Mutex::new((loaded, 0)),
        })
    }

    fn flush_now(&self) {
        let snapshot = match self.inner.lock() {
            Ok(guard) => guard.0.clone(),
            Err(_) => return,
        };
        if snapshot.width < 600.0 || snapshot.height < 400.0 {
            return;
        }
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    fn record_and_schedule_save(self: &Arc<Self>, update: impl FnOnce(&mut SavedWindowState)) {
        let next_gen = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let before = guard.0.clone();
            update(&mut guard.0);
            if guard.0 == before {
                return;
            }
            guard.1 = guard.1.wrapping_add(1);
            guard.1
        };
        let tracker = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            let should_write = tracker
                .inner
                .lock()
                .map(|g| g.1 == next_gen)
                .unwrap_or(false);
            if should_write {
                tracker.flush_now();
            }
        });
    }
}

fn monitor_bounds_for_min_and_default(mon: MonitorRect) -> (f64, f64, f64, f64) {
    let scale = if mon.scale > 0.1 { mon.scale } else { 1.0 };
    let logical_w = (mon.width as f64) / scale;
    let logical_h = (mon.height as f64) / scale;
    let min_w = 860.0_f64.min((logical_w * 0.90).floor()).max(720.0);
    let min_h = (min_w / 1.6)
        .round()
        .min((logical_h * 0.86).floor())
        .max(460.0);

    let max_init_h = (logical_h * 0.84).floor();
    let mut init_w = (logical_w * 0.76).round().clamp(min_w, 1152.0);
    let mut init_h = (init_w / 1.6).round();
    if init_h > max_init_h {
        init_h = max_init_h.max(min_h);
        init_w = (init_h * 1.6).round().max(min_w);
    }
    (min_w, min_h, init_w, init_h)
}

fn reconcile_window_geometry(
    saved: Option<&SavedWindowState>,
    monitors: &[MonitorRect],
    primary_idx: usize,
) -> Option<ReconciledWindow> {
    if monitors.is_empty() {
        return None;
    }
    let fallback_mon = monitors
        .get(primary_idx)
        .copied()
        .unwrap_or(monitors[0]);

    let Some(state) = saved.filter(|s| s.width >= 600.0 && s.height >= 400.0) else {
        let (min_w, min_h, init_w, init_h) = monitor_bounds_for_min_and_default(fallback_mon);
        return Some(ReconciledWindow {
            min_w,
            min_h,
            width: init_w,
            height: init_h,
            position: None,
            maximized: false,
        });
    };

    // Check if saved position is valid (ignore Windows minimized sentinel <= -30000)
    if let (Some(sx), Some(sy)) = (state.x, state.y) {
        if sx > -25_000 && sy > -25_000 {
            // Find a connected monitor where at least a 140x36px portion of the top titlebar is reachable
            let matched = monitors.iter().copied().find(|m| {
                let scale = if m.scale > 0.1 { m.scale } else { 1.0 };
                let phys_w = ((state.width * scale).round() as i32).max(400);
                let mx2 = m.x.saturating_add(m.width as i32);
                let my2 = m.y.saturating_add(m.height as i32);
                let overlap_x = sx.saturating_add(phys_w).min(mx2) - sx.max(m.x);
                let titlebar_bottom = sy.saturating_add(42);
                let overlap_y = titlebar_bottom.min(my2) - sy.max(m.y);
                overlap_x >= 140 && overlap_y >= 24
            });

            if let Some(mon) = matched {
                let scale = if mon.scale > 0.1 { mon.scale } else { 1.0 };
                let logical_mw = (mon.width as f64) / scale;
                let logical_mh = (mon.height as f64) / scale;
                let (min_w, min_h, _, _) = monitor_bounds_for_min_and_default(mon);

                let width = state.width.clamp(min_w, logical_mw.max(min_w));
                let height = state.height.clamp(min_h, logical_mh.max(min_h));
                let phys_w = (width * scale).round() as i32;
                let mon_right = mon.x.saturating_add(mon.width as i32);
                let mon_bottom = mon.y.saturating_add(mon.height as i32);

                let min_x = mon.x - phys_w + 160;
                let max_x = (mon_right - 160).max(min_x);
                let clamped_x = sx.clamp(min_x, max_x);
                let max_y = (mon_bottom - 80).max(mon.y);
                let clamped_y = sy.clamp(mon.y, max_y);

                return Some(ReconciledWindow {
                    min_w,
                    min_h,
                    width,
                    height,
                    position: Some((clamped_x, clamped_y)),
                    maximized: state.maximized,
                });
            }
        }
    }

    // Saved monitor was disconnected (or no position saved yet): clamp saved size to primary monitor and center!
    let scale = if fallback_mon.scale > 0.1 {
        fallback_mon.scale
    } else {
        1.0
    };
    let max_w = ((fallback_mon.width as f64) / scale * 0.94).floor();
    let max_h = ((fallback_mon.height as f64) / scale * 0.90).floor();
    let (min_w, min_h, _, _) = monitor_bounds_for_min_and_default(fallback_mon);
    let width = state.width.clamp(min_w, max_w.max(min_w));
    let height = state.height.clamp(min_h, max_h.max(min_h));

    Some(ReconciledWindow {
        min_w,
        min_h,
        width,
        height,
        position: None,
        maximized: state.maximized,
    })
}

#[tauri::command]
async fn scan_installations(app: tauri::AppHandle) -> Result<Vec<Installation>, String> {
    let cache = app.path().app_cache_dir().ok();
    tauri::async_runtime::spawn_blocking(move || {
        installs::scan_with_versions_cached(cache.as_deref())
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
async fn latest_versions() -> Result<BTreeMap<&'static str, String>, String> {
    tauri::async_runtime::spawn_blocking(releases::latest_versions)
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn manage_desktop(
    app: tauri::AppHandle,
    target: discovery::Target,
    action: installs::DesktopAction,
    path: Option<String>,
    close_running: Option<bool>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    let allow_close = close_running.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        installs::manage_desktop(&app, target, action, path, allow_close, sudo_password)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn manage_extension(
    app: tauri::AppHandle,
    action: installs::ExtensionAction,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || installs::manage_extension(&app, action))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn validate_proxy(proxy: installs::Proxy) -> Result<(), String> {
    installs::validate_proxy(&proxy)
}

#[tauri::command]
async fn detect_active_proxies() -> Result<Vec<net::DetectedLocalProxy>, String> {
    tauri::async_runtime::spawn_blocking(net::detect_active_proxies)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn open_installation(
    target: discovery::Target,
    path: String,
    proxy: Option<installs::Proxy>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || installs::open_installation(target, &path, proxy))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn open_install_folder(path: String) -> Result<(), String> {
    installs::open_install_folder(&path)
}

#[tauri::command]
fn open_verification_url(url: String) -> Result<(), String> {
    installs::open_verification_url(&url)
}

#[tauri::command]
async fn install_cli(
    app: tauri::AppHandle,
    sudo_password: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || installs::cli::install_cli(&app, sudo_password))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn update_cli(
    app: tauri::AppHandle,
    path: Option<String>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        installs::cli::update_cli(&app, path, sudo_password)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn uninstall_cli(
    app: tauri::AppHandle,
    path: Option<String>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        installs::cli::uninstall_cli(&app, path, sudo_password)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn patch_status() -> Result<patches::PatchStatus, String> {
    tauri::async_runtime::spawn_blocking(patches::status)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn set_region_patch(
    target: discovery::Target,
    enabled: bool,
    close_running: Option<bool>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    let allow_close = close_running.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        patches::set_region_patch(target, enabled, allow_close, sudo_password.as_deref())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn set_rtl_patch(
    target: discovery::Target,
    enabled: bool,
    sudo_password: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        patches::set_rtl_patch(target, enabled, sudo_password.as_deref())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn set_target_proxy(
    target: discovery::Target,
    enabled: bool,
    proxy: Option<installs::Proxy>,
    close_running: Option<bool>,
    sudo_password: Option<String>,
) -> Result<String, String> {
    if let Some(ref p) = proxy {
        installs::validate_proxy(p)?;
    }
    let allow_close = close_running.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        patches::set_target_proxy(
            target,
            enabled,
            proxy.as_ref(),
            allow_close,
            sudo_password.as_deref(),
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn scan_profiles(app: tauri::AppHandle) -> Result<profiles::Profiles, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let emitter = app.clone();
        let refreshed = profiles::refresh_sequential(&cache, &data, move |snapshot| {
            let _ = emitter.emit("profile-updated", snapshot);
        });
        if let Ok(mut guard) = app.state::<ProfileState>().0.lock() {
            *guard = Some(refreshed.clone());
        }
        refreshed
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
async fn cached_profiles(app: tauri::AppHandle) -> Result<profiles::Profiles, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<ProfileState>()
            .0
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_else(|| profiles::cached(&cache, &data))
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
async fn sync_profiles_if_changed(
    app: tauri::AppHandle,
) -> Result<Option<profiles::Profiles>, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let emitter = app.clone();
        let maybe_updated = profiles::sync_if_changed(&cache, &data, move |snapshot| {
            let _ = emitter.emit("profile-updated", snapshot);
        });
        if let Some(ref refreshed) = maybe_updated {
            if let Ok(mut guard) = app.state::<ProfileState>().0.lock() {
                *guard = Some(refreshed.clone());
            }
        }
        maybe_updated
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
async fn running_session_apps() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(profiles::running_session_apps)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn save_profile(app: tauri::AppHandle, email: String) -> Result<profiles::Profiles, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let log_app = app.clone();
        let updated = profiles::save_account(&cache, &data, &email, |msg, level| {
            installs::emit_log(&log_app, msg, level);
        })?;
        if let Ok(mut guard) = app.state::<ProfileState>().0.lock() {
            *guard = Some(updated.clone());
        }
        Ok(updated)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn delete_profile(app: tauri::AppHandle, email: String) -> Result<profiles::Profiles, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let updated = profiles::delete_account(&cache, &data, &email)?;
        if let Ok(mut guard) = app.state::<ProfileState>().0.lock() {
            *guard = Some(updated.clone());
        }
        Ok(updated)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn switch_profile(
    app: tauri::AppHandle,
    email: String,
    close_running: Option<bool>,
    save_current: Option<bool>,
) -> Result<profiles::Profiles, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    let allow_close = close_running.unwrap_or(false);
    let preserve_saved = save_current.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let log_app = app.clone();
        let updated = profiles::switch_account(
            &cache,
            &data,
            &email,
            allow_close,
            preserve_saved,
            |msg, level| {
                installs::emit_log(&log_app, msg, level);
            },
        )?;
        if let Ok(mut guard) = app.state::<ProfileState>().0.lock() {
            *guard = Some(updated.clone());
        }
        Ok(updated)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn fetch_profile_quota(
    app: tauri::AppHandle,
    email: String,
    force: Option<bool>,
) -> Result<profiles::ProfileQuota, String> {
    let cache = app.path().app_cache_dir().map_err(|error| error.to_string())?;
    let data = app.path().app_data_dir().map_err(|error| error.to_string())?;
    let force_refresh = force.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        profiles::fetch_quota(&cache, &data, &email, force_refresh)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
    Drag,
}

#[tauri::command]
fn window_action(window: tauri::WebviewWindow, action: WindowAction) -> Result<bool, String> {
    let result = match action {
        WindowAction::Minimize => window.minimize(),
        WindowAction::ToggleMaximize => match window.is_maximized() {
            Ok(true) => window.unmaximize(),
            Ok(false) => window.maximize(),
            Err(error) => Err(error),
        },
        WindowAction::Close => return window.close().map(|()| false).map_err(|e| e.to_string()),
        WindowAction::Drag => window.start_dragging(),
    };
    result.map_err(|error| error.to_string())?;
    window.is_maximized().map_err(|error| error.to_string())
}

#[tauri::command]
fn is_window_maximized(window: tauri::WebviewWindow) -> Result<bool, String> {
    window.is_maximized().map_err(|error| error.to_string())
}

#[tauri::command]
fn app_about_info() -> updater::AppAboutInfo {
    updater::about_info()
}

#[tauri::command]
async fn check_app_update(force: Option<bool>) -> Result<updater::AppUpdateInfo, String> {
    let force_check = force.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || updater::check_for_updates(force_check))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn prepare_app_update(app: tauri::AppHandle) -> Result<updater::AppUpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(move || updater::prepare_update(&app))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn install_app_update(
    app: tauri::AppHandle,
    sudo_password: Option<String>,
) -> Result<(), String> {
    if let Some(tracker) = app.try_state::<Arc<WindowTracker>>() {
        tracker.flush_now();
    }
    tauri::async_runtime::spawn_blocking(move || {
        updater::install_update(&app, sudo_password.as_deref())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn quit_application(app: tauri::AppHandle) {
    if let Some(tracker) = app.try_state::<Arc<WindowTracker>>() {
        tracker.flush_now();
    }
    updater::apply_staged_update_on_exit();
    app.exit(0);
}

#[tauri::command]
async fn check_migration_plan() -> Result<migration::MigrationPlan, String> {
    tauri::async_runtime::spawn_blocking(migration::check_plan)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn run_migration(
    app: tauri::AppHandle,
    sudo_password: Option<String>,
) -> Result<migration::MigrationOutcome, String> {
    if let Some(tracker) = app.try_state::<Arc<WindowTracker>>() {
        tracker.flush_now();
    }
    tauri::async_runtime::spawn_blocking(move || {
        migration::run_migration(&app, sudo_password.as_deref())
    })
    .await
    .map_err(|error| error.to_string())?
}

pub fn print_installations() {
    println!(
        "{}",
        serde_json::to_string_pretty(&installs::scan_with_versions()).expect("serialize scan")
    );
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(ProfileState::default())
        .setup(|app| {
            std::thread::spawn(profiles::warm_oauth_clients);
            if let Ok(data_dir) = app.path().app_data_dir() {
                if let Some(window) = app.get_webview_window("main") {
                    let raw_monitors = window.available_monitors().unwrap_or_default();
                    let primary_pos = window
                        .primary_monitor()
                        .ok()
                        .flatten()
                        .or_else(|| window.current_monitor().ok().flatten())
                        .map(|m| (m.position().x, m.position().y));

                    let mut rects: Vec<MonitorRect> = raw_monitors
                        .iter()
                        .map(|m| MonitorRect {
                            x: m.position().x,
                            y: m.position().y,
                            width: m.size().width,
                            height: m.size().height,
                            scale: m.scale_factor(),
                        })
                        .collect();

                    if rects.is_empty() {
                        if let Some(mon) = window
                            .current_monitor()
                            .ok()
                            .flatten()
                            .or_else(|| window.primary_monitor().ok().flatten())
                        {
                            rects.push(MonitorRect {
                                x: mon.position().x,
                                y: mon.position().y,
                                width: mon.size().width,
                                height: mon.size().height,
                                scale: mon.scale_factor(),
                            });
                        }
                    }

                    let primary_idx = primary_pos
                        .and_then(|(px, py)| rects.iter().position(|r| r.x == px && r.y == py))
                        .unwrap_or(0);

                    let default_size = rects
                        .get(primary_idx)
                        .copied()
                        .map(|m| {
                            let (_, _, iw, ih) = monitor_bounds_for_min_and_default(m);
                            (iw, ih)
                        })
                        .unwrap_or((1040.0, 650.0));

                    let tracker = WindowTracker::load(&data_dir, default_size);
                    let saved = tracker.inner.lock().ok().map(|g| g.0.clone());
                    app.manage(Arc::clone(&tracker));

                    if let Some(plan) =
                        reconcile_window_geometry(saved.as_ref(), &rects, primary_idx)
                    {
                        let _ = window
                            .set_min_size(Some(tauri::LogicalSize::new(plan.min_w, plan.min_h)));
                        let _ = window.set_size(tauri::LogicalSize::new(plan.width, plan.height));
                        if let Some((px, py)) = plan.position.filter(|_| !tracker.is_wayland) {
                            let _ = window.set_position(tauri::PhysicalPosition::new(px, py));
                        } else {
                            let _ = window.center();
                        }
                        if plan.maximized {
                            let _ = window.maximize();
                        }
                    }
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Moved(_) => {
                    let maximized = window.is_maximized().unwrap_or(false);
                    if matches!(event, tauri::WindowEvent::Resized(_)) {
                        let _ = window.emit("window-maximized", maximized);
                    }
                    let minimized = window.is_minimized().unwrap_or(false);
                    if minimized {
                        return;
                    }
                    if let Some(tracker) = window.app_handle().try_state::<Arc<WindowTracker>>() {
                        // Ignore initial window-manager map/configure noise during the first 600ms
                        if tracker.started_at.elapsed() < Duration::from_millis(600) {
                            return;
                        }
                        if maximized {
                            tracker.record_and_schedule_save(|s| {
                                s.maximized = true;
                            });
                        } else {
                            let scale = window.scale_factor().unwrap_or(1.0);
                            // Frameless windows (`decorations: false`): `outer_size` matches `set_size` on both GTK and Windows
                            let raw_size = if cfg!(target_os = "linux") {
                                window.outer_size().or_else(|_| window.inner_size())
                            } else {
                                window.inner_size().or_else(|_| window.outer_size())
                            };
                            let logical = raw_size.ok().map(|sz| sz.to_logical::<f64>(scale));
                            let pos = (!tracker.is_wayland)
                                .then(|| window.outer_position().ok())
                                .flatten();
                            tracker.record_and_schedule_save(|s| {
                                s.maximized = false;
                                if let Some(sz) = logical {
                                    if sz.width >= 600.0 && sz.height >= 400.0 {
                                        s.width = sz.width.round();
                                        s.height = sz.height.round();
                                    }
                                }
                                if let Some(p) = pos {
                                    if p.x > -25_000 && p.y > -25_000 {
                                        s.x = Some(p.x);
                                        s.y = Some(p.y);
                                    }
                                }
                            });
                        }
                    }
                }
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
                    if let Some(tracker) = window.app_handle().try_state::<Arc<WindowTracker>>() {
                        tracker.flush_now();
                    }
                    if matches!(event, tauri::WindowEvent::Destroyed) {
                        updater::apply_staged_update_on_exit();
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            scan_installations,
            latest_versions,
            manage_desktop,
            manage_extension,
            validate_proxy,
            detect_active_proxies,
            open_installation,
            open_install_folder,
            open_verification_url,
            install_cli,
            update_cli,
            uninstall_cli,
            patch_status,
            set_region_patch,
            set_rtl_patch,
            set_target_proxy,
            cached_profiles,
            scan_profiles,
            sync_profiles_if_changed,
            running_session_apps,
            save_profile,
            delete_profile,
            switch_profile,
            fetch_profile_quota,
            window_action,
            is_window_maximized,
            app_about_info,
            check_app_update,
            prepare_app_update,
            install_app_update,
            quit_application,
            check_migration_plan,
            run_migration,
        ])
        .build(tauri::generate_context!())
        .expect("build AGY Toolkit")
        .run(|app_handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(tracker) = app_handle.try_state::<Arc<WindowTracker>>() {
                    tracker.flush_now();
                }
                updater::apply_staged_update_on_exit();
            }
        });
}

#[cfg(test)]
mod window_geometry_tests {
    use super::*;

    #[test]
    fn preserves_position_on_connected_secondary_monitor_and_recovers_when_unplugged() {
        let laptop = MonitorRect {
            x: 0,
            y: 0,
            width: 1366,
            height: 768,
            scale: 1.0,
        };
        let external = MonitorRect {
            x: 1366,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
        };

        let saved_on_external = SavedWindowState {
            width: 1220.0,
            height: 820.0,
            x: Some(1520),
            y: Some(90),
            maximized: false,
        };

        // 1. Both monitors connected: restores exact position & size on the external monitor
        let dual =
            reconcile_window_geometry(Some(&saved_on_external), &[laptop, external], 0).unwrap();
        assert_eq!(dual.width, 1220.0);
        assert_eq!(dual.height, 820.0);
        assert_eq!(dual.position, Some((1520, 90)));

        // 2. External monitor unplugged (only 1366x768 laptop remains):
        //    Position resets to None (centered on laptop) and oversized 820px height clamps cleanly to fit 768p!
        let single =
            reconcile_window_geometry(Some(&saved_on_external), &[laptop], 0).unwrap();
        assert_eq!(single.position, None);
        assert_eq!(single.width, 1220.0);
        assert!(single.height <= (768.0_f64 * 0.90).floor());
        assert!(single.height >= single.min_h);
    }

    #[test]
    fn clamps_partially_offscreen_window_and_ignores_windows_minimized_coords() {
        let laptop = MonitorRect {
            x: 0,
            y: 0,
            width: 1366,
            height: 768,
            scale: 1.0,
        };
        let minimized_sentinel = SavedWindowState {
            width: 1000.0,
            height: 620.0,
            x: Some(-32000),
            y: Some(-32000),
            maximized: true,
        };
        let recovered = reconcile_window_geometry(Some(&minimized_sentinel), &[laptop], 0).unwrap();
        assert_eq!(recovered.position, None);
        assert!(recovered.maximized);
    }
}
