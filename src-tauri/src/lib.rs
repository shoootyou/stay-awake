// Stay Awake is the Tauri application entry point.
#[cfg(desktop)]
mod app_windows;
mod config;
mod engine;
#[cfg(desktop)]
mod exit;
mod i18n;
#[cfg(desktop)]
mod owner;
mod platform;
mod runtime;
mod schedule;
#[cfg(desktop)]
mod shortcut;
#[cfg(test)]
mod test_support;
mod tray;
mod wifi;

use config::{AppConfig, JiggleMode, Profile};
use engine::Engine;
use i18n::Bundle as I18nBundle;
use platform::PermissionChecker;
use std::sync::{Arc, Mutex};
use tauri::Manager;
#[cfg(desktop)]
use tray::native::{
    is_appindicator_panic_message, tray_tint_for, NativeTraySink, NativeTrayTargets, TrayImages,
    TrayTint,
};
use tray::presentation::{
    accessibility_ok_key, accessibility_warn_key, build_tray_presentation_with_schedule,
    PresentationInput, TrayRoute,
};
use tray::route::{initial_runtime_snapshot, InitialSnapshotInput};

#[cfg(desktop)]
pub(crate) type PostSpawnStep<'a> = Box<dyn FnOnce() -> Result<(), String> + 'a>;

/// Runs post-spawn setup steps and shuts the owner down before returning the first failure.
#[cfg(desktop)]
pub(crate) fn run_post_spawn_steps<'a, I, S>(
    runtime: &owner::RuntimeHandle,
    steps: I,
    shutdown: S,
) -> Result<(), String>
where
    I: IntoIterator<Item = PostSpawnStep<'a>>,
    S: FnOnce(&owner::RuntimeHandle) -> Result<(), String>,
{
    for step in steps {
        if let Err(error) = step() {
            return match shutdown(runtime) {
                Ok(()) => Err(error),
                Err(cleanup_error) => {
                    Err(format!("{error}; owner shutdown failed: {cleanup_error}"))
                }
            };
        }
    }
    Ok(())
}

/// Return the current configuration to the frontend.
#[tauri::command]
fn get_config(config: tauri::State<'_, Arc<Mutex<AppConfig>>>) -> Result<AppConfig, String> {
    let cfg = config
        .lock()
        .map_err(|e| format!("Config lock poisoned: {}", e))?;
    Ok(cfg.clone())
}

/// Check whether accessibility permission is granted (macOS-specific).
#[tauri::command]
fn check_accessibility(
    checker: tauri::State<'_, Arc<dyn PermissionChecker>>,
) -> Result<bool, String> {
    Ok(checker.check_accessibility())
}

/// Open the OS accessibility settings so the user can grant permission.
#[tauri::command]
fn request_accessibility(
    checker: tauri::State<'_, Arc<dyn PermissionChecker>>,
) -> Result<(), String> {
    checker.request_accessibility()
}

/// Query the OS autostart manager for the current state.
#[tauri::command]
fn get_autostart_enabled(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

/// Enable or disable launch-at-login via the OS autostart manager.
#[tauri::command]
fn set_autostart_enabled(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    if enabled {
        manager.enable().map_err(|e| e.to_string())
    } else {
        manager.disable().map_err(|e| e.to_string())
    }
}

/// Hide the settings window (called from the settings webview on Save/Cancel).
#[tauri::command]
fn close_settings_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("settings") {
        win.hide().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn format_translation(bundle: &I18nBundle, key: &str, network: Option<&str>) -> String {
    let Some(network) = network else {
        return i18n::t(bundle, key);
    };

    let mut args = fluent_bundle::FluentArgs::new();
    args.set("network", network);
    i18n::t_with_args(bundle, key, Some(&args))
}

/// Return a translated string for the given message key.
#[tauri::command]
fn get_translation(
    key: String,
    network: Option<String>,
    bundle: tauri::State<'_, Arc<Mutex<I18nBundle>>>,
) -> Result<String, String> {
    let b = bundle
        .lock()
        .map_err(|e| format!("I18n lock poisoned: {}", e))?;
    Ok(format_translation(&b, &key, network.as_deref()))
}

/// Return all saved profiles.
#[tauri::command]
fn list_profiles(config: tauri::State<'_, Arc<Mutex<AppConfig>>>) -> Result<Vec<Profile>, String> {
    let cfg = config
        .lock()
        .map_err(|e| format!("Config lock poisoned: {}", e))?;
    Ok(cfg.profiles.clone())
}

/// Save the current settings as a named profile.
#[cfg(desktop)]
#[tauri::command]
async fn save_profile(
    name: String,
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<(), String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use owner::ConfigOrigin;

        let edit = move |config: &mut AppConfig| {
            let name = name.trim().to_string();
            if name.is_empty() || name.len() > 64 {
                return Err("Profile name must be 1–64 characters".to_owned());
            }
            if config.profiles.len() >= 50 && !config.profiles.iter().any(|p| p.name == name) {
                return Err("Maximum of 50 profiles reached".to_owned());
            }
            let profile = Profile {
                name: name.clone(),
                jiggle_mode: config.jiggle_mode.clone(),
                interval_secs: config.interval_secs,
                schedule_enabled: config.schedule_enabled,
                schedule_start_hour: config.schedule_start_hour,
                schedule_start_minute: config.schedule_start_minute,
                schedule_end_hour: config.schedule_end_hour,
                schedule_end_minute: config.schedule_end_minute,
                schedule_days: config.schedule_days.clone(),
            };
            if let Some(existing) = config.profiles.iter_mut().find(|p| p.name == name) {
                *existing = profile;
            } else {
                config.profiles.push(profile);
            }
            config.active_profile = name;
            Ok(())
        };
        let pending = runtime.update_config(ConfigOrigin::Other, edit, |_, _| {})?;
        pending
            .wait(owner::REQUEST_TIMEOUT)?
            .error
            .map_or(Ok(()), Err)
    })
    .await
    .map_err(|error| format!("profile save task failed: {error}"))?
}

#[cfg(desktop)]
#[tauri::command]
async fn toggle_engine(runtime: tauri::State<'_, owner::RuntimeHandle>) -> Result<String, String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let reply = runtime.request(TrayRoute::IpcToggle)?;
        let reply = reply.wait(owner::REQUEST_TIMEOUT)?;
        if let Some(error) = reply.error {
            return Err(error);
        }
        state_name(reply.snapshot)
    })
    .await
    .map_err(|error| format!("toggle task failed: {error}"))?
}

#[cfg(desktop)]
#[tauri::command]
async fn get_engine_state(
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<String, String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let reply = runtime.query()?.wait(owner::REQUEST_TIMEOUT)?;
        state_name(reply.snapshot)
    })
    .await
    .map_err(|error| format!("state query task failed: {error}"))?
}

#[cfg(desktop)]
#[tauri::command]
async fn save_config(
    app: tauri::AppHandle,
    new_config: AppConfig,
    runtime: tauri::State<'_, owner::RuntimeHandle>,
    monitor: tauri::State<'_, Arc<Mutex<wifi::WifiMonitor>>>,
) -> Result<(), String> {
    let runtime = runtime.inner().clone();
    let monitor = monitor.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use owner::ConfigOrigin;

        let edit = move |config: &mut AppConfig| {
            *config = new_config;
            Ok(())
        };
        let effects = move |previous: &AppConfig, candidate: &AppConfig| {
            apply_config_effects(&app, &monitor, previous, candidate);
        };
        let pending = runtime.update_config(ConfigOrigin::Settings, edit, effects)?;
        pending
            .wait(owner::REQUEST_TIMEOUT)?
            .error
            .map_or(Ok(()), Err)
    })
    .await
    .map_err(|error| format!("config save task failed: {error}"))?
}

#[cfg(desktop)]
fn apply_config_effects(
    app: &tauri::AppHandle,
    monitor: &Arc<Mutex<wifi::WifiMonitor>>,
    previous: &AppConfig,
    candidate: &AppConfig,
) {
    use tauri_plugin_autostart::ManagerExt;

    let manager = app.autolaunch();
    let autostart_result = if candidate.autostart {
        manager.enable()
    } else {
        manager.disable()
    };
    if let Err(error) = autostart_result {
        log::warn!("Failed to sync autostart: {error}");
    }

    let wifi_changed = previous.wifi_enabled() != candidate.wifi_enabled()
        || (candidate.wifi_enabled() && previous.wifi.networks != candidate.wifi.networks);
    if !wifi_changed {
        return;
    }
    match monitor.lock() {
        Ok(mut monitor) if candidate.wifi_enabled() => {
            if let Err(error) = monitor.restart() {
                log::warn!("WiFi monitor restart failed: {error}");
            }
        }
        Ok(mut monitor) => {
            if let Err(error) = monitor.stop() {
                log::warn!("WiFi monitor stop failed: {error}");
            }
        }
        Err(_) => log::error!("WiFi monitor lock poisoned"),
    }
}

#[cfg(desktop)]
#[tauri::command]
async fn load_profile(
    name: String,
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<(), String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use owner::ConfigOrigin;

        let edit = move |config: &mut AppConfig| {
            let profile = config
                .profiles
                .iter()
                .find(|profile| profile.name == name)
                .cloned()
                .ok_or_else(|| format!("Profile '{name}' not found"))?;
            config.jiggle_mode = profile.jiggle_mode;
            config.interval_secs = profile.interval_secs;
            config.schedule_enabled = profile.schedule_enabled;
            config.schedule_start_hour = profile.schedule_start_hour;
            config.schedule_start_minute = profile.schedule_start_minute;
            config.schedule_end_hour = profile.schedule_end_hour;
            config.schedule_end_minute = profile.schedule_end_minute;
            config.schedule_days = profile.schedule_days;
            config.active_profile = name;
            Ok(())
        };
        let pending = runtime.update_config(ConfigOrigin::Profile, edit, |_, _| {})?;
        pending
            .wait(owner::REQUEST_TIMEOUT)?
            .error
            .map_or(Ok(()), Err)
    })
    .await
    .map_err(|error| format!("profile load task failed: {error}"))?
}

#[cfg(desktop)]
#[tauri::command]
async fn set_language(
    language: String,
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<(), String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use owner::ConfigOrigin;

        let edit = move |config: &mut AppConfig| {
            config.language = language;
            Ok(())
        };
        let pending = runtime.update_config(ConfigOrigin::Language, edit, |_, _| {})?;
        pending
            .wait(owner::REQUEST_TIMEOUT)?
            .error
            .map_or(Ok(()), Err)
    })
    .await
    .map_err(|error| format!("language change task failed: {error}"))?
}

#[cfg(desktop)]
fn state_name(snapshot: Option<runtime::RuntimeSnapshot>) -> Result<String, String> {
    let snapshot = snapshot.ok_or_else(|| "runtime has no snapshot".to_owned())?;
    Ok(if snapshot.engine_active {
        "active"
    } else {
        "idle"
    }
    .to_owned())
}

/// Delete a named profile.
#[cfg(desktop)]
#[tauri::command]
async fn delete_profile(
    name: String,
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<(), String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use owner::ConfigOrigin;

        let edit = move |config: &mut AppConfig| {
            config.profiles.retain(|profile| profile.name != name);
            if config.active_profile == name {
                config.active_profile = "Default".to_owned();
            }
            Ok(())
        };
        let pending = runtime.update_config(ConfigOrigin::Other, edit, |_, _| {})?;
        pending
            .wait(owner::REQUEST_TIMEOUT)?
            .error
            .map_or(Ok(()), Err)
    })
    .await
    .map_err(|error| format!("profile deletion task failed: {error}"))?
}

/// Update the global hotkey at runtime: unregister the old shortcut, register
/// the new one, and persist the change.
#[cfg(desktop)]
#[tauri::command]
async fn update_global_hotkey(
    app: tauri::AppHandle,
    hotkey: String,
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<(), String> {
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use owner::ConfigOrigin;
        use tauri_plugin_global_shortcut::GlobalShortcutExt;

        let new_shortcut = shortcut::parse_shortcut_string(&hotkey)
            .ok_or_else(|| format!("Invalid shortcut: {hotkey}"))?;
        let shortcuts = app.global_shortcut();
        let _ = shortcuts.unregister_all();
        shortcuts
            .register(new_shortcut)
            .map_err(|error| format!("Failed to register shortcut: {error}"))?;
        let edit = move |config: &mut AppConfig| {
            config.global_hotkey = hotkey;
            Ok(())
        };
        let pending = runtime.update_config(ConfigOrigin::Other, edit, |_, _| {})?;
        pending
            .wait(owner::REQUEST_TIMEOUT)?
            .error
            .map_or(Ok(()), Err)
    })
    .await
    .map_err(|error| format!("hotkey update task failed: {error}"))?
}

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Return the compile-time target OS (`"linux"`, `"macos"`, `"windows"`) so the frontend can
/// branch on platform without relying on `navigator.platform` UA-sniffing, which is
/// deprecated and does not reliably distinguish Linux from Windows across webview engines.
/// Mirrors the `get_networkmanager_status` precedent of surfacing platform facts via a
/// backend-sourced command rather than frontend detection.
#[tauri::command]
fn get_platform_os() -> String {
    std::env::consts::OS.to_string()
}

/// Return the SSID of the currently connected WiFi network, or `None` if
/// disconnected. Delegates to the platform detection function on a blocking thread, since the
/// Linux one blocks on the D-Bus round trips.
#[tauri::command]
async fn get_current_wifi() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(wifi::detect_current_ssid)
        .await
        .map_err(|error| format!("WiFi detection task failed: {error}"))
}

/// Check Location Services authorization status for WiFi SSID reading.
#[tauri::command]
fn get_location_status() -> Result<String, String> {
    let status = wifi::get_location_status();
    match status {
        wifi::LocationStatus::NotDetermined => Ok("not_determined".to_string()),
        wifi::LocationStatus::Restricted => Ok("restricted".to_string()),
        wifi::LocationStatus::Denied => Ok("denied".to_string()),
        wifi::LocationStatus::Authorized => Ok("authorized".to_string()),
    }
}

/// Request Location Services permission for WiFi SSID detection.
#[tauri::command]
fn request_location_permission() -> Result<(), String> {
    wifi::request_location();
    Ok(())
}

/// Check NetworkManager availability for reactive WiFi monitoring on Linux.
/// Returns `"available"`, `"unavailable"`, or `"not_applicable"` (non-Linux platforms) — a
/// single consistent shape the frontend can branch on without needing its own platform
/// detection (there is no `tauri-plugin-os` dependency today).
#[tauri::command]
async fn get_networkmanager_status() -> Result<String, String> {
    let status = tauri::async_runtime::spawn_blocking(wifi::get_networkmanager_status)
        .await
        .map_err(|error| format!("NetworkManager status task failed: {error}"))?;
    match status {
        wifi::NetworkManagerStatus::Available => Ok("available".to_string()),
        wifi::NetworkManagerStatus::Unavailable => Ok("unavailable".to_string()),
        wifi::NetworkManagerStatus::NotApplicable => Ok("not_applicable".to_string()),
    }
}

#[cfg(test)]
fn is_within_schedule(cfg: &AppConfig) -> bool {
    cfg.schedule_enabled && engine::is_within_schedule(cfg)
}

/// Build and run the Tauri application (called from `main.rs`).
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Initialize logging as early as possible.
    let _ = env_logger::try_init();

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_config,
            #[cfg(desktop)]
            save_config,
            #[cfg(desktop)]
            get_engine_state,
            #[cfg(desktop)]
            toggle_engine,
            check_accessibility,
            request_accessibility,
            get_autostart_enabled,
            set_autostart_enabled,
            close_settings_window,
            get_translation,
            #[cfg(desktop)]
            set_language,
            list_profiles,
            #[cfg(desktop)]
            save_profile,
            #[cfg(desktop)]
            load_profile,
            #[cfg(desktop)]
            delete_profile,
            #[cfg(desktop)]
            update_global_hotkey,
            get_app_version,
            get_platform_os,
            get_current_wifi,
            get_location_status,
            request_location_permission,
            get_networkmanager_status,
        ])
        .plugin(tauri_plugin_single_instance::init(|_app, _args, _cwd| {
            log::info!("Another instance attempted to start -- focusing existing instance");
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            let loaded_config = AppConfig::load().unwrap_or_else(|_| {
                log::info!("No config found; using defaults");
                let cfg = AppConfig::default();
                let _ = cfg.save();
                cfg
            });
            let shared_config: Arc<Mutex<AppConfig>> = Arc::new(Mutex::new(loaded_config.clone()));

            let bundle = i18n::create_bundle(&loaded_config.language);

            let clock: Arc<dyn schedule::Clock> = Arc::new(schedule::SystemClock);
            let initial_snapshot = initial_runtime_snapshot(InitialSnapshotInput {
                config: &loaded_config,
                clock: clock.as_ref(),
            })?;
            let initial_presentation = build_tray_presentation_with_schedule(
                PresentationInput {
                    snapshot: &initial_snapshot,
                    mode: &loaded_config.mode,
                    bundle: &bundle,
                    locale: &loaded_config.language,
                    clock: clock.as_ref(),
                },
                runtime::schedule_owned(&loaded_config.mode, loaded_config.schedule_enabled),
            );
            let shared_bundle: Arc<Mutex<I18nBundle>> = Arc::new(Mutex::new(bundle));
            let perm_checker: Arc<dyn PermissionChecker> =
                Arc::from(platform::create_permission_checker());

            let has_accessibility = perm_checker.check_accessibility();
            let needs_mouse = loaded_config.jiggle_mode != JiggleMode::PowerOnly;
            if needs_mouse && !has_accessibility {
                log::warn!(
                    "Accessibility permission not granted — \
                     mouse jiggle modes will not work until access is granted"
                );
            }

            // Managed mirrors are read by existing compatibility commands.
            app.manage(Arc::clone(&shared_config));
            app.manage(Arc::clone(&perm_checker));
            app.manage(Arc::clone(&shared_bundle));

            let wifi_monitor =
                wifi::WifiMonitor::new(Arc::clone(&shared_config), app.handle().clone());
            let shared_wifi_monitor: Arc<Mutex<wifi::WifiMonitor>> =
                Arc::new(Mutex::new(wifi_monitor));

            app.manage(Arc::clone(&shared_wifi_monitor));

            // Local mirror of WifiStatePayload used only for deserialization.
            #[derive(serde::Deserialize)]
            struct WifiStateEvent {
                ssid: Option<String>,
                active: bool,
            }

            {
                use tauri::Listener;
                let app_handle = app.handle().clone();
                app.listen("wifi-state-changed", move |event| {
                    if let Ok(payload) = serde_json::from_str::<WifiStateEvent>(event.payload()) {
                        let _ = payload.active;
                        if let Some(runtime) = app_handle.try_state::<owner::RuntimeHandle>() {
                            if let Err(error) = runtime.post_wifi(owner::WifiObservation { ssid: payload.ssid }) {
                                log::error!("WiFi update could not reach runtime: {error}");
                            }
                        }
                    }
                });
            }

            #[cfg(desktop)]
            {
                use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
                use tauri::tray::TrayIconBuilder;

                // Resolve tray labels from the i18n bundle.
                let tray_bundle = i18n::create_bundle(&loaded_config.language);
                let tr = |id: &str| i18n::t(&tray_bundle, id);

                let toggle_item =
                    MenuItem::with_id(
                        app,
                        "toggle_active",
                        &initial_presentation.menu_text,
                        true,
                        None::<&str>,
                    )?;
                #[rustfmt::skip]
                let toggle_hint = MenuItem::with_id(app, "toggle_hint", &initial_presentation.hint_text, false, None::<&str>)?;
                #[rustfmt::skip]
                let mode_info = MenuItem::with_id(app, "mode_info", &initial_presentation.mode_text, false, None::<&str>)?;

                let mode_power = MenuItem::with_id(
                    app,
                    "mode_power",
                    tr("tray-mode-power"),
                    true,
                    None::<&str>,
                )?;
                let mode_subtle = MenuItem::with_id(
                    app,
                    "mode_subtle",
                    tr("tray-mode-subtle"),
                    true,
                    None::<&str>,
                )?;
                let mode_zen =
                    MenuItem::with_id(app, "mode_zen", tr("tray-mode-zen"), true, None::<&str>)?;

                let mode_circle = MenuItem::with_id(
                    app,
                    "mode_circle",
                    tr("tray-mode-circle"),
                    true,
                    None::<&str>,
                )?;

                let mode_submenu = Submenu::with_id_and_items(
                    app,
                    "mode",
                    tr("tray-mode"),
                    true,
                    &[&mode_power, &mode_subtle, &mode_zen, &mode_circle],
                )?;

                // Accessibility permission indicator.
                let (acc_text, acc_enabled) = if has_accessibility {
                    (
                        format!("\u{1f7e2} {}", tr(accessibility_ok_key())),
                        false,
                    )
                } else {
                    (
                        format!("\u{26a0}\u{fe0f} {}", tr(accessibility_warn_key())),
                        true,
                    )
                };
                let accessibility_item = MenuItem::with_id(
                    app,
                    "grant_accessibility",
                    acc_text,
                    acc_enabled,
                    None::<&str>,
                )?;

                let sep0 = PredefinedMenuItem::separator(app)?;
                let sep1 = PredefinedMenuItem::separator(app)?;
                let sep2 = PredefinedMenuItem::separator(app)?;
                let sep3 = PredefinedMenuItem::separator(app)?;
                let sep4 = PredefinedMenuItem::separator(app)?;
                let settings_item =
                    MenuItem::with_id(app, "settings", tr("tray-settings"), true, None::<&str>)?;
                let about_item =
                    MenuItem::with_id(app, "about", tr("tray-about"), true, None::<&str>)?;
                let quit_item =
                    MenuItem::with_id(app, "quit", tr("tray-quit"), true, None::<&str>)?;

                let menu = Menu::with_items(
                    app,
                    &[
                        &toggle_item,
                        &toggle_hint,
                        &sep0,
                        &mode_info,
                        &sep1,
                        &mode_submenu,
                        &sep2,
                        &accessibility_item,
                        &sep3,
                        &settings_item,
                        &about_item,
                        &sep4,
                        &quit_item,
                    ],
                )?;

                let acc_ok_text = format!("\u{1f7e2} {}", tr(accessibility_ok_key()));

                let perm_for_tray = Arc::clone(&perm_checker);
                let accessibility_clone = accessibility_item.clone();

                let tray_images = TrayImages::load()?;

                // Under `panic = "abort"` (release profile), a missing
                // libayatana-appindicator3 causes an unavoidable abort inside
                // TrayIconBuilder::build(). This does NOT prevent the abort — it only
                // makes the failure actionable by naming the missing package on stderr
                // before the process goes down.
                #[cfg(target_os = "linux")]
                {
                    let previous_hook = std::panic::take_hook();
                    std::panic::set_hook(Box::new(move |info| {
                        previous_hook(info);
                        let message = info
                            .payload()
                            .downcast_ref::<String>()
                            .map(String::as_str)
                            .or_else(|| info.payload().downcast_ref::<&str>().copied());
                        if let Some(message) = message {
                            if is_appindicator_panic_message(message) {
                                eprintln!(
                                    "the system tray library is missing — install libayatana-appindicator3-1"
                                );
                            }
                        }
                    }));
                }

                let tray = TrayIconBuilder::with_id("main")
                    .icon(match tray_tint_for(initial_presentation.icon) {
                        TrayTint::Full => tray_images.full.clone(),
                        TrayTint::Dimmed => tray_images.dimmed.clone(),
                    })
                    .tooltip(&initial_presentation.tooltip)
                    .menu(&menu)
                    .show_menu_on_left_click(true);
                let tray = tray
                    .on_menu_event(move |app, event| {
                        use owner::ConfigOrigin;

                        let jiggle_mode = match event.id().as_ref() {
                            "mode_power" => {
                                Some(JiggleMode::PowerOnly)
                            }
                            "mode_subtle" => {
                                Some(JiggleMode::MouseSubtle)
                            }
                            "mode_zen" => {
                                Some(JiggleMode::MouseZen)
                            }
                            "mode_circle" => {
                                Some(JiggleMode::MouseCircle)
                            }
                            _ => None,
                        };
                        if let Some(jiggle_mode) = jiggle_mode {
                            if let Some(runtime) = app.try_state::<owner::RuntimeHandle>() {
                                let runtime = runtime.inner().clone();
                                std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                                    let pending = runtime.update_config(ConfigOrigin::Other,
                                        |config| {
                                            config.jiggle_mode = jiggle_mode;
                                            Ok(())
                                        }, |_, _| {});
                                    let result = pending
                                        .and_then(|pending| pending.wait(owner::REQUEST_TIMEOUT))
                                        .and_then(|reply| reply.error.map_or(Ok(()), Err));
                                    if let Err(error) = result {
                                        log::error!("Jiggle mode update failed: {error}");
                                    }
                                }));
                            }
                            return;
                        }

                        match event.id().as_ref() {
                            "toggle_active" => {
                                if let Some(runtime) = app.try_state::<owner::RuntimeHandle>() {
                                    if let Err(error) = runtime.post(TrayRoute::TrayToggle) {
                                        log::error!(
                                            "Engine toggle could not reach runtime: {error}"
                                        );
                                    }
                                }
                            }
                            "grant_accessibility" => {
                                // On Linux there is no OS permission dialog to trigger — the
                                // gating condition is whether `xdotool` is present on `PATH`,
                                // which the user can only fix from a terminal. Calling
                                // `request_accessibility()` there is a no-op; clicking this
                                // item is a genuine re-check instead.
                                #[cfg(not(target_os = "linux"))]
                                {
                                    if let Err(e) = perm_for_tray.request_accessibility() {
                                        log::error!("Failed to request accessibility: {}", e);
                                    }
                                }
                                // Re-check — on Linux this is the sole action; on
                                // macOS/Windows it re-checks after the user (potentially)
                                // grants access via the OS dialog opened above.
                                if perm_for_tray.check_accessibility() {
                                    let _ = accessibility_clone.set_text(&acc_ok_text);
                                    let _ = accessibility_clone.set_enabled(false);
                                }
                            }
                            "settings" => {
                                app_windows::show_settings_window(app);
                            }
                            "about" => {
                                app_windows::show_about_window(app);
                            }
                            "quit" => {
                                if let Err(error) = exit::request_app_exit(app, 0) {
                                    log::error!("Failed to request app exit: {error}");
                                }
                            }
                            _ => {}
                        }
                    })
                    .build(app)?;

                let sink = NativeTraySink::new(
                    app.handle().clone(),
                    NativeTrayTargets {
                        tray,
                        status_item: toggle_item.clone(),
                        hint_item: toggle_hint.clone(),
                        mode_item: mode_info.clone(),
                        images: tray_images,
                    },
                );
                sink.apply_initial(&initial_presentation)?;
                let runtime = owner::RuntimeHandle::spawn(owner::OwnerStart {
                    config: Arc::clone(&shared_config),
                    bundle: Arc::clone(&shared_bundle),
                    clock: Arc::clone(&clock),
                    backend_factory: Box::new(|config, clock| {
                        Box::new(Engine::new_with_clock(
                            platform::create_mouse_driver(),
                            platform::create_power_inhibitor(),
                            Arc::new(Mutex::new(config)),
                            clock,
                        ))
                    }),
                    sink: Box::new(sink),
                })?;
                app.manage(runtime.clone());
                let post_spawn_steps: Vec<PostSpawnStep<'_>> = vec![Box::new(|| {
                        use tauri_plugin_global_shortcut::{
                            Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState,
                        };

                        let shortcut = shortcut::parse_shortcut_string(&loaded_config.global_hotkey)
                            .unwrap_or_else(|| {
                                log::warn!(
                                    "Could not parse hotkey \"{}\"; using default CmdOrCtrl+Shift+J",
                                    loaded_config.global_hotkey
                                );
                                #[cfg(target_os = "macos")]
                                let modifier = Modifiers::META;
                                #[cfg(not(target_os = "macos"))]
                                let modifier = Modifiers::CONTROL;
                                Shortcut::new(Some(modifier | Modifiers::SHIFT), Code::KeyJ)
                            });

                        app.handle()
                            .plugin(
                                tauri_plugin_global_shortcut::Builder::new()
                                    .with_handler(move |app, _shortcut, event| {
                                        if matches!(event.state(), ShortcutState::Pressed) {
                                            if let Some(runtime) =
                                                app.try_state::<owner::RuntimeHandle>()
                                            {
                                                if let Err(error) = runtime.post(TrayRoute::Hotkey) {
                                                    log::error!(
                                                        "Hotkey could not reach runtime: {error}"
                                                    );
                                                }
                                            }
                                        }
                                    })
                                    .build(),
                            )
                            .map_err(|error| {
                                format!("failed to install global shortcut plugin: {error}")
                            })?;
                        app.global_shortcut().register(shortcut).map_err(|error| {
                            format!("failed to register global shortcut: {error}")
                        })?;
                        app.handle()
                            .plugin(tauri_plugin_autostart::init(
                                tauri_plugin_autostart::MacosLauncher::AppleScript,
                                None,
                            ))
                            .map_err(|error| format!("failed to install autostart plugin: {error}"))?;

                        let wifi_enabled = shared_config
                            .lock()
                            .map_err(|error| format!("Config lock: {error}"))?
                            .wifi_enabled();
                        if wifi_enabled {
                            let mut monitor = shared_wifi_monitor
                                .lock()
                                .map_err(|error| format!("Monitor lock: {error}"))?;
                            if let Err(error) = monitor.start() {
                                log::warn!("WiFi monitor startup failed: {error}");
                            }
                        }
                        Ok(())
                    })];
                let setup_result = run_post_spawn_steps(
                    &runtime,
                    post_spawn_steps,
                    |runtime| runtime.shutdown(owner::SHUTDOWN_TIMEOUT),
                );
                if let Err(error) = setup_result {
                    return Err(error.into());
                }
            }

            log::info!("Stay Awake initialised");
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(
            #[allow(unused_variables)]
            |app, event| {
                match &event {
                    tauri::RunEvent::ExitRequested { api, code, .. } => {
                        if code.is_none() {
                            api.prevent_exit();
                        }
                        #[cfg(desktop)]
                        if code.is_some() {
                            match app.try_state::<owner::RuntimeHandle>() {
                                Some(runtime) if runtime.exit_ready() => {}
                                Some(_) => {
                                    api.prevent_exit();
                                    if let Err(error) = exit::request_app_exit(app, code.unwrap_or(0)) {
                                        log::error!("Failed to request app exit: {error}");
                                    }
                                }
                                None => {
                                    api.prevent_exit();
                                    log::error!("Exit requested before runtime initialization");
                                }
                            }
                        }
                    }
                    #[cfg(desktop)]
                    tauri::RunEvent::Exit
                        if app
                            .try_state::<owner::RuntimeHandle>()
                            .is_some_and(|runtime| !runtime.exit_ready()) =>
                    {
                        log::error!("Application exited before runtime shutdown completed");
                    }
                    #[cfg(target_os = "macos")]
                    tauri::RunEvent::Ready => {
                        // Set Accessory policy AFTER Tauri finishes setup,
                        // otherwise Tauri overrides it during initialization.
                        app_windows::configure_macos_app();
                    }
                    #[cfg(target_os = "macos")]
                    tauri::RunEvent::WindowEvent {
                        event: tauri::WindowEvent::Destroyed,
                        ..
                    } => {
                        // When all windows are closed, revert to Accessory (hide from Dock).
                        let has_visible_windows = app
                            .webview_windows()
                            .values()
                            .any(|w| w.is_visible().unwrap_or(false));
                        if !has_visible_windows {
                            app_windows::set_macos_accessory_app();
                        }
                    }
                    _ => {}
                }
            },
        );
}

#[cfg(test)]
mod core_helper_tests {
    /*
     * @spec-handoff
     * @interface is_within_schedule()
     * @interface format_translation(Bundle, key, network) -> String
     * @behavior
     *   - Disabled schedules do not permit scheduled autostart.
     *   - Network names are passed to Fluent as arguments without JavaScript-style expansion.
     */
    use super::*;

    #[test]
    fn disabled_schedule_does_not_trigger_scheduled_autostart() {
        let config = AppConfig {
            schedule_enabled: false,
            ..AppConfig::default()
        };
        assert!(!is_within_schedule(&config));
    }

    #[test]
    fn translation_arguments_keep_network_names_literal_in_english_and_spanish() {
        for locale in ["en", "es"] {
            for network in ["$&", "$$", "$1", "<b>x</b>"] {
                let rendered = format_translation(
                    &i18n::create_bundle(locale),
                    "settings-wifi-remove-label",
                    Some(network),
                );
                assert_eq!(
                    rendered.matches(network).count(),
                    1,
                    "{locale} must include {network:?} exactly once"
                );
                assert!(!rendered.contains("{ $network }"));
                assert!(!rendered.contains('\u{2068}') && !rendered.contains('\u{2069}'));
            }
        }
    }
}

/*
 * @spec-handoff
 * @interface run_post_spawn_steps; state_name()
 * @behavior
 *   - A setup step that fails after the owner spawns shuts the owner down first.
 *   - The IPC state name follows the owner snapshot.
 */
#[cfg(test)]
mod native_wiring_contract_tests {
    use super::*;
    use crate::test_support::SetupClock;
    use crate::tray::presentation::{TrayPresentation, TrayRoute};
    use crate::tray::route::{initial_runtime_snapshot, InitialSnapshotInput, TraySink};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    const TEST_EVENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    struct ActiveSetupBackend {
        active: Arc<AtomicBool>,
        released: mpsc::Sender<()>,
    }

    impl runtime::EngineBackend for ActiveSetupBackend {
        fn start(&mut self) -> Result<(), String> {
            self.active.store(true, Ordering::Release);
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            self.active.store(false, Ordering::Release);
            self.released
                .send(())
                .map_err(|_| "release observer disconnected".to_owned())
        }

        fn is_active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }

        fn set_jiggle_policy(&mut self, _: runtime::JigglePolicy) {}
    }

    struct SetupSink;

    impl TraySink for SetupSink {
        fn publish(&mut self, _: TrayRoute, _: &TrayPresentation) -> Result<(), String> {
            Ok(())
        }
    }

    fn active_setup_runtime(released: mpsc::Sender<()>) -> (owner::RuntimeHandle, Arc<AtomicBool>) {
        let active = Arc::new(AtomicBool::new(false));
        let backend_active = active.clone();
        let runtime = owner::RuntimeHandle::spawn(owner::OwnerStart {
            config: Arc::new(Mutex::new(AppConfig {
                mode: config::AppMode::AlwaysOn,
                ..AppConfig::default()
            })),
            bundle: Arc::new(Mutex::new(i18n::create_bundle("en"))),
            clock: Arc::new(SetupClock),
            backend_factory: Box::new(move |_, _| {
                Box::new(ActiveSetupBackend {
                    active: backend_active,
                    released,
                })
            }),
            sink: Box::new(SetupSink),
        })
        .expect("active setup owner spawns");
        assert!(
            runtime
                .query()
                .expect("startup query sends")
                .wait(TEST_EVENT_TIMEOUT)
                .expect("startup query replies")
                .snapshot
                .expect("startup snapshot exists")
                .engine_active,
            "the fake backend is active before setup failure"
        );
        (runtime, active)
    }

    #[test]
    fn post_spawn_failure_releases_an_active_owner_after_dropping_each_setup_guard() {
        for label in ["config", "monitor"] {
            let (released, release_receiver) = mpsc::channel();
            let (runtime, active) = active_setup_runtime(released);
            let guard = Arc::new(Mutex::new(()));
            let step_guard = guard.clone();
            let shutdown_guard = guard.clone();
            let error = format!("{label} lock failed");
            let expected = error.clone();
            let steps: Vec<PostSpawnStep<'_>> = vec![Box::new(move || {
                let held = step_guard.lock().expect("setup guard locks");
                drop(held);
                Err(error)
            })];
            let result = run_post_spawn_steps(&runtime, steps, move |runtime| {
                drop(
                    shutdown_guard
                        .try_lock()
                        .expect("setup guard drops before shutdown"),
                );
                runtime.shutdown(owner::SHUTDOWN_TIMEOUT)?;
                release_receiver
                    .recv_timeout(TEST_EVENT_TIMEOUT)
                    .expect("active backend releases before setup returns");
                Ok(())
            });
            assert_eq!(result, Err(expected), "{label} failure remains primary");
            assert!(
                !active.load(Ordering::Acquire),
                "{label} failure returns only after releasing the active backend"
            );
        }
    }

    #[test]
    fn post_spawn_success_runs_all_steps_without_shutdown() {
        let (released, _release_receiver) = mpsc::channel();
        let (runtime, _) = active_setup_runtime(released);
        let ran = Arc::new(AtomicBool::new(false));
        let step_ran = ran.clone();
        let steps: Vec<PostSpawnStep<'_>> = vec![Box::new(move || {
            step_ran.store(true, Ordering::Release);
            Ok(())
        })];
        let result = run_post_spawn_steps(&runtime, steps, |_| {
            panic!("successful post-spawn steps must not shut down the owner")
        });
        assert_eq!(result, Ok(()));
        assert!(ran.load(Ordering::Acquire));
        runtime
            .shutdown(owner::SHUTDOWN_TIMEOUT)
            .expect("test owner cleanup succeeds");
    }

    #[test]
    fn post_spawn_returns_the_step_error_before_a_shutdown_error() {
        let (released, _release_receiver) = mpsc::channel();
        let (runtime, _) = active_setup_runtime(released);
        let steps: Vec<PostSpawnStep<'_>> = vec![Box::new(|| Err("config lock failed".to_owned()))];
        let result =
            run_post_spawn_steps(&runtime, steps, |_| Err("monitor lock failed".to_owned()));
        assert_eq!(
            result,
            Err("config lock failed; owner shutdown failed: monitor lock failed".to_owned())
        );
        runtime
            .shutdown(owner::SHUTDOWN_TIMEOUT)
            .expect("test owner cleanup succeeds");
    }

    #[cfg(desktop)]
    #[test]
    fn ipc_state_name_follows_the_owner_snapshot() {
        let idle = initial_runtime_snapshot(InitialSnapshotInput {
            config: &AppConfig::default(),
            clock: &SetupClock,
        })
        .expect("a default schedule resolves");
        let active = runtime::RuntimeSnapshot {
            engine_active: true,
            ..idle.clone()
        };

        assert_eq!(state_name(Some(idle)), Ok("idle".to_owned()));
        assert_eq!(state_name(Some(active)), Ok("active".to_owned()));
        assert_eq!(state_name(None), Err("runtime has no snapshot".to_owned()));
    }
}
