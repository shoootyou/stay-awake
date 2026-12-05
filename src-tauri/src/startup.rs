use crate::config::{AppConfig, JiggleMode};
use crate::engine::Engine;
use crate::i18n::{self, Bundle as I18nBundle};
use crate::platform::{self, PermissionChecker};
use crate::tray::native::NativeTraySink;
use crate::tray::presentation::{startup_presentation, TrayRoute};
use crate::{owner, schedule, setup, shortcut, tray, wifi};
use std::sync::{Arc, Mutex};
use tauri::{Listener, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

fn load_config() -> AppConfig {
    AppConfig::load().unwrap_or_else(|_| {
        log::info!("No config found; using defaults");
        let cfg = AppConfig::default();
        let _ = cfg.save();
        cfg
    })
}

fn warn_if_mouse_modes_cannot_work(config: &AppConfig, has_accessibility: bool) {
    let needs_mouse = config.jiggle_mode != JiggleMode::PowerOnly;
    if needs_mouse && !has_accessibility {
        log::warn!(
            "Accessibility permission not granted — \
             mouse jiggle modes will not work until access is granted"
        );
    }
}

fn spawn_runtime(
    config: &Arc<Mutex<AppConfig>>,
    bundle: &Arc<Mutex<I18nBundle>>,
    clock: &Arc<dyn schedule::Clock>,
    sink: NativeTraySink,
) -> Result<owner::RuntimeHandle, String> {
    owner::RuntimeHandle::spawn(owner::OwnerStart {
        config: Arc::clone(config),
        bundle: Arc::clone(bundle),
        clock: Arc::clone(clock),
        backend_factory: Box::new(|config, clock| {
            Box::new(Engine::new_with_clock(
                platform::create_mouse_driver(),
                platform::create_power_inhibitor(),
                Arc::new(Mutex::new(config)),
                clock,
            ))
        }),
        sink: Box::new(sink),
    })
}

/// The Tauri setup hook: loads the configuration, wires the shared state, the tray and the
/// owner, then runs the steps that need the owner to exist.
pub(crate) fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let loaded_config = load_config();
    let shared_config: Arc<Mutex<AppConfig>> = Arc::new(Mutex::new(loaded_config.clone()));

    let bundle = i18n::create_bundle(&loaded_config.language);

    let clock: Arc<dyn schedule::Clock> = Arc::new(schedule::SystemClock);
    let initial_presentation = startup_presentation(&loaded_config, &bundle, clock.as_ref())?;
    let shared_bundle: Arc<Mutex<I18nBundle>> = Arc::new(Mutex::new(bundle));
    let perm_checker: Arc<dyn PermissionChecker> = Arc::from(platform::create_permission_checker());

    let has_accessibility = perm_checker.check_accessibility();
    warn_if_mouse_modes_cannot_work(&loaded_config, has_accessibility);

    // Managed mirrors are read by existing compatibility commands.
    app.manage(Arc::clone(&shared_config));
    app.manage(Arc::clone(&perm_checker));
    app.manage(Arc::clone(&shared_bundle));

    let wifi_monitor = wifi::WifiMonitor::new(Arc::clone(&shared_config), app.handle().clone());
    let shared_wifi_monitor: Arc<Mutex<wifi::WifiMonitor>> = Arc::new(Mutex::new(wifi_monitor));

    app.manage(Arc::clone(&shared_wifi_monitor));

    forward_wifi_state_to_owner(app);

    let sink = tray::install::install_tray(
        app,
        &loaded_config.language,
        &initial_presentation,
        &perm_checker,
        has_accessibility,
    )?;
    let runtime = spawn_runtime(&shared_config, &shared_bundle, &clock, sink)?;
    app.manage(runtime.clone());
    let post_spawn_steps: Vec<setup::PostSpawnStep<'_>> = vec![Box::new(|| {
        register_global_shortcut(app.handle(), &loaded_config.global_hotkey)?;
        app.handle()
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::AppleScript,
                None,
            ))
            .map_err(|error| format!("failed to install autostart plugin: {error}"))?;

        start_wifi_monitor(&shared_config, &shared_wifi_monitor)
    })];
    let setup_result = setup::run_post_spawn_steps(&runtime, post_spawn_steps, |runtime| {
        runtime.shutdown(owner::SHUTDOWN_TIMEOUT)
    });
    if let Err(error) = setup_result {
        return Err(error.into());
    }

    log::info!("Stay Awake initialised");
    Ok(())
}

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
