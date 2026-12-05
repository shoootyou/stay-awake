use crate::config::AppConfig;
use crate::owner;
use crate::shortcut;
use crate::tray::presentation::TrayRoute;
use crate::wifi;
use std::sync::Mutex;
use tauri::{Listener, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

/// Local mirror of WifiStatePayload used only for deserialization.
#[derive(serde::Deserialize)]
struct WifiStateEvent {
    ssid: Option<String>,
    active: bool,
}

/// The SSID carried by a `wifi-state-changed` payload; the owner decides what it means.
fn wifi_observation(payload: &str) -> Option<owner::WifiObservation> {
    let payload = serde_json::from_str::<WifiStateEvent>(payload).ok()?;
    let _ = payload.active;
    Some(owner::WifiObservation { ssid: payload.ssid })
}

/// Forwards the Wi-Fi monitor's state events to the owner. Install it before the monitor
/// starts so the first event is not lost.
pub(crate) fn forward_wifi_state_to_owner(app: &tauri::App) {
    let app_handle = app.handle().clone();
    app.listen("wifi-state-changed", move |event| {
        if let Some(observation) = wifi_observation(event.payload()) {
            if let Some(runtime) = app_handle.try_state::<owner::RuntimeHandle>() {
                if let Err(error) = runtime.post_wifi(observation) {
                    log::error!("WiFi update could not reach runtime: {error}");
                }
            }
        }
    });
}

/// Starts the Wi-Fi monitor when the configured mode needs it. A failed start is logged, not
/// fatal; only a poisoned lock fails the setup.
pub(crate) fn start_wifi_monitor(
    config: &Mutex<AppConfig>,
    monitor: &Mutex<wifi::WifiMonitor>,
) -> Result<(), String> {
    let wifi_enabled = config
        .lock()
        .map_err(|error| format!("Config lock: {error}"))?
        .wifi_enabled();
    if wifi_enabled {
        let mut monitor = monitor
            .lock()
            .map_err(|error| format!("Monitor lock: {error}"))?;
        if let Err(error) = monitor.start() {
            log::warn!("WiFi monitor startup failed: {error}");
        }
    }
    Ok(())
}

/// The configured hotkey, or CmdOrCtrl+Shift+J when it does not parse.
fn shortcut_or_default(hotkey: &str) -> Shortcut {
    shortcut::parse_shortcut_string(hotkey).unwrap_or_else(|| {
        log::warn!("Could not parse hotkey \"{hotkey}\"; using default CmdOrCtrl+Shift+J");
        #[cfg(target_os = "macos")]
        let modifier = Modifiers::META;
        #[cfg(not(target_os = "macos"))]
        let modifier = Modifiers::CONTROL;
        Shortcut::new(Some(modifier | Modifiers::SHIFT), Code::KeyJ)
    })
}

/// Installs the global shortcut plugin, whose handler posts a hotkey route to the owner, and
/// registers the configured hotkey.
pub(crate) fn register_global_shortcut(app: &tauri::AppHandle, hotkey: &str) -> Result<(), String> {
    let shortcut = shortcut_or_default(hotkey);

    app.plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |app, _shortcut, event| {
                if matches!(event.state(), ShortcutState::Pressed) {
                    if let Some(runtime) = app.try_state::<owner::RuntimeHandle>() {
                        if let Err(error) = runtime.post(TrayRoute::Hotkey) {
                            log::error!("Hotkey could not reach runtime: {error}");
                        }
                    }
                }
            })
            .build(),
    )
    .map_err(|error| format!("failed to install global shortcut plugin: {error}"))?;
    app.global_shortcut()
        .register(shortcut)
        .map_err(|error| format!("failed to register global shortcut: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_shortcut() -> Shortcut {
        let modifier = if cfg!(target_os = "macos") {
            Modifiers::META
        } else {
            Modifiers::CONTROL
        };
        Shortcut::new(Some(modifier | Modifiers::SHIFT), Code::KeyJ)
    }

    #[test]
    fn a_wifi_event_yields_its_ssid_or_none_when_disconnected() {
        assert_eq!(
            wifi_observation(r#"{"ssid":"Office","active":true}"#),
            Some(owner::WifiObservation {
                ssid: Some("Office".to_owned())
            })
        );
        assert_eq!(
            wifi_observation(r#"{"ssid":null,"active":false}"#),
            Some(owner::WifiObservation { ssid: None })
        );
    }

    #[test]
    fn a_malformed_wifi_event_is_ignored() {
        for payload in [
            "",
            "not json",
            r#"{"ssid":"Office"}"#,
            r#"{"ssid":3,"active":true}"#,
        ] {
            assert_eq!(wifi_observation(payload), None, "{payload:?}");
        }
    }

    #[test]
    fn a_parsable_hotkey_is_registered_as_configured() {
        assert_eq!(
            shortcut_or_default("Alt+K"),
            Shortcut::new(Some(Modifiers::ALT), Code::KeyK)
        );
    }

    #[test]
    fn an_unparsable_hotkey_falls_back_to_the_default() {
        for hotkey in ["Ctrl+Hyper+J", "", "Ctrl+"] {
            assert_eq!(
                shortcut_or_default(hotkey),
                default_shortcut(),
                "{hotkey:?}"
            );
        }
    }
}
