use crate::config::{AppConfig, Profile};
use crate::i18n::{self, Bundle as I18nBundle};
use crate::platform::PermissionChecker;
#[cfg(desktop)]
use crate::tray::presentation::TrayRoute;
use crate::wifi;
#[cfg(desktop)]
use crate::{owner, runtime, shortcut};
use std::sync::{Arc, Mutex};
use tauri::Manager;

/// Return the current configuration to the frontend.
#[tauri::command]
pub(crate) fn get_config(
    config: tauri::State<'_, Arc<Mutex<AppConfig>>>,
) -> Result<AppConfig, String> {
    let cfg = config
        .lock()
        .map_err(|e| format!("Config lock poisoned: {}", e))?;
    Ok(cfg.clone())
}

/// Check whether accessibility permission is granted (macOS-specific).
#[tauri::command]
pub(crate) fn check_accessibility(
    checker: tauri::State<'_, Arc<dyn PermissionChecker>>,
) -> Result<bool, String> {
    Ok(checker.check_accessibility())
}

/// Open the OS accessibility settings so the user can grant permission.
#[tauri::command]
pub(crate) fn request_accessibility(
    checker: tauri::State<'_, Arc<dyn PermissionChecker>>,
) -> Result<(), String> {
    checker.request_accessibility()
}

/// Query the OS autostart manager for the current state.
#[tauri::command]
pub(crate) fn get_autostart_enabled(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

/// Enable or disable launch-at-login via the OS autostart manager.
#[tauri::command]
pub(crate) fn set_autostart_enabled(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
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
pub(crate) fn close_settings_window(app: tauri::AppHandle) -> Result<(), String> {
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
pub(crate) fn get_translation(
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
pub(crate) fn list_profiles(
    config: tauri::State<'_, Arc<Mutex<AppConfig>>>,
) -> Result<Vec<Profile>, String> {
    let cfg = config
        .lock()
        .map_err(|e| format!("Config lock poisoned: {}", e))?;
    Ok(cfg.profiles.clone())
}

/// Save the current settings as a named profile.
#[cfg(desktop)]
#[tauri::command]
pub(crate) async fn save_profile(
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
pub(crate) async fn toggle_engine(
    runtime: tauri::State<'_, owner::RuntimeHandle>,
) -> Result<String, String> {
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
pub(crate) async fn get_engine_state(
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
pub(crate) async fn save_config(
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
pub(crate) async fn load_profile(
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
pub(crate) async fn set_language(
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
pub(crate) async fn delete_profile(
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
pub(crate) async fn update_global_hotkey(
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
pub(crate) fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Return the compile-time target OS (`"linux"`, `"macos"`, `"windows"`) so the frontend can
/// branch on platform without relying on `navigator.platform` UA-sniffing, which is
/// deprecated and does not reliably distinguish Linux from Windows across webview engines.
/// Mirrors the `get_networkmanager_status` precedent of surfacing platform facts via a
/// backend-sourced command rather than frontend detection.
#[tauri::command]
pub(crate) fn get_platform_os() -> String {
    std::env::consts::OS.to_string()
}

/// Return the SSID of the currently connected WiFi network, or `None` if
/// disconnected. Delegates to the platform detection function on a blocking thread, since the
/// Linux one blocks on the D-Bus round trips.
#[tauri::command]
pub(crate) async fn get_current_wifi() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(wifi::detect_current_ssid)
        .await
        .map_err(|error| format!("WiFi detection task failed: {error}"))
}

/// Check Location Services authorization status for WiFi SSID reading.
#[tauri::command]
pub(crate) fn get_location_status() -> Result<String, String> {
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
pub(crate) fn request_location_permission() -> Result<(), String> {
    wifi::request_location();
    Ok(())
}

/// Check NetworkManager availability for reactive WiFi monitoring on Linux.
/// Returns `"available"`, `"unavailable"`, or `"not_applicable"` (non-Linux platforms) — a
/// single consistent shape the frontend can branch on without needing its own platform
/// detection (there is no `tauri-plugin-os` dependency today).
#[tauri::command]
pub(crate) async fn get_networkmanager_status() -> Result<String, String> {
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
mod tests {
    /*
     * @spec-handoff
     * @interface format_translation(Bundle, key, network) -> String; state_name()
     * @behavior
     *   - Network names are passed to Fluent as arguments without JavaScript-style expansion.
     *   - The IPC state name follows the owner snapshot.
     */
    use super::*;
    use crate::test_support::SetupClock;
    use crate::tray::route::{initial_runtime_snapshot, InitialSnapshotInput};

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
