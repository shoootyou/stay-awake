use crate::config::{AppConfig, JiggleMode};
use crate::engine::Engine;
use crate::i18n::{self, Bundle as I18nBundle};
use crate::platform::{self, PermissionChecker};
use crate::tray::native::NativeTraySink;
use crate::tray::presentation::{startup_presentation, TrayRoute};
use crate::{owner, schedule, shortcut, tray, wifi};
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

pub(crate) type PostSpawnStep<'a> = Box<dyn FnOnce() -> Result<(), String> + 'a>;

/// Runs post-spawn setup steps and shuts the owner down before returning the first failure.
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
    let post_spawn_steps: Vec<PostSpawnStep<'_>> = vec![Box::new(|| {
        register_global_shortcut(app.handle(), &loaded_config.global_hotkey)?;
        app.handle()
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::AppleScript,
                None,
            ))
            .map_err(|error| format!("failed to install autostart plugin: {error}"))?;

        start_wifi_monitor(&shared_config, &shared_wifi_monitor)
    })];
    let setup_result = run_post_spawn_steps(&runtime, post_spawn_steps, |runtime| {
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

#[cfg(test)]
mod post_spawn_tests {
    /*
     * @spec-handoff
     * @interface run_post_spawn_steps()
     * @behavior
     *   - A setup step that fails after the owner spawns shuts the owner down first.
     */
    use super::*;
    use crate::config::{self, AppConfig};
    use crate::i18n;
    use crate::runtime;
    use crate::test_support::SetupClock;
    use crate::tray::presentation::{TrayPresentation, TrayRoute};
    use crate::tray::route::TraySink;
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
}
