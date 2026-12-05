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
#[cfg(desktop)]
mod startup;
#[cfg(test)]
mod test_support;
mod tray;
mod wifi;

#[cfg(target_os = "macos")]
use tauri::Manager;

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
        .setup(startup::setup)
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| on_run_event(app, &event));
}

/// Routes Tauri run events to the modules that own them.
#[allow(unused_variables)]
fn on_run_event(app: &tauri::AppHandle, event: &tauri::RunEvent) {
    #[cfg(desktop)]
    exit::on_run_event(app, event);
    #[cfg(not(desktop))]
    if let tauri::RunEvent::ExitRequested {
        api, code: None, ..
    } = event
    {
        api.prevent_exit();
    }
    #[cfg(target_os = "macos")]
    match event {
        tauri::RunEvent::Ready => {
            // Set Accessory policy AFTER Tauri finishes setup,
            // otherwise Tauri overrides it during initialization.
            app_windows::configure_macos_app();
        }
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
}
