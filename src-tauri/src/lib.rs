// Stay Awake is the Tauri application entry point.
#[cfg(desktop)]
mod app_windows;
mod commands;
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
mod setup;
#[cfg(desktop)]
mod shortcut;
#[cfg(test)]
mod test_support;
mod tray;
mod wifi;

use config::{AppConfig, JiggleMode};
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

/// Build and run the Tauri application (called from `main.rs`).
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Initialize logging as early as possible.
    let _ = env_logger::try_init();

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            #[cfg(desktop)]
            commands::save_config,
            #[cfg(desktop)]
            commands::get_engine_state,
            #[cfg(desktop)]
            commands::toggle_engine,
            commands::check_accessibility,
            commands::request_accessibility,
            commands::get_autostart_enabled,
            commands::set_autostart_enabled,
            commands::close_settings_window,
            commands::get_translation,
            #[cfg(desktop)]
            commands::set_language,
            commands::list_profiles,
            #[cfg(desktop)]
            commands::save_profile,
            #[cfg(desktop)]
            commands::load_profile,
            #[cfg(desktop)]
            commands::delete_profile,
            #[cfg(desktop)]
            commands::update_global_hotkey,
            commands::get_app_version,
            commands::get_platform_os,
            commands::get_current_wifi,
            commands::get_location_status,
            commands::request_location_permission,
            commands::get_networkmanager_status,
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
                let post_spawn_steps: Vec<setup::PostSpawnStep<'_>> = vec![Box::new(|| {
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
                let setup_result = setup::run_post_spawn_steps(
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
