use crate::config::JiggleMode;
use crate::owner::{self, ConfigOrigin};
use crate::platform::PermissionChecker;
use crate::tray::presentation::TrayRoute;
use crate::{app_windows, exit};
use std::sync::Arc;
use tauri::menu::{MenuEvent, MenuItem};
use tauri::Manager;

/// Maps a tray mode-submenu item id to the jiggle mode it selects.
pub(crate) fn jiggle_mode_for_menu_id(id: &str) -> Option<JiggleMode> {
    match id {
        "mode_power" => Some(JiggleMode::PowerOnly),
        "mode_subtle" => Some(JiggleMode::MouseSubtle),
        "mode_zen" => Some(JiggleMode::MouseZen),
        "mode_circle" => Some(JiggleMode::MouseCircle),
        _ => None,
    }
}

pub(crate) fn on_menu_event(
    app: &tauri::AppHandle,
    event: &MenuEvent,
    perm_checker: &Arc<dyn PermissionChecker>,
    accessibility_item: &MenuItem<tauri::Wry>,
    accessibility_ok_text: &str,
) {
    let jiggle_mode = jiggle_mode_for_menu_id(event.id().as_ref());
    if let Some(jiggle_mode) = jiggle_mode {
        if let Some(runtime) = app.try_state::<owner::RuntimeHandle>() {
            let runtime = runtime.inner().clone();
            std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                let pending = runtime.update_config(
                    ConfigOrigin::Other,
                    |config| {
                        config.jiggle_mode = jiggle_mode;
                        Ok(())
                    },
                    |_, _| {},
                );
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
                    log::error!("Engine toggle could not reach runtime: {error}");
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
                if let Err(e) = perm_checker.request_accessibility() {
                    log::error!("Failed to request accessibility: {}", e);
                }
            }
            // Re-check — on Linux this is the sole action; on
            // macOS/Windows it re-checks after the user (potentially)
            // grants access via the OS dialog opened above.
            if perm_checker.check_accessibility() {
                let _ = accessibility_item.set_text(accessibility_ok_text);
                let _ = accessibility_item.set_enabled(false);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mode_submenu_id_selects_its_jiggle_mode() {
        for (id, expected) in [
            ("mode_power", JiggleMode::PowerOnly),
            ("mode_subtle", JiggleMode::MouseSubtle),
            ("mode_zen", JiggleMode::MouseZen),
            ("mode_circle", JiggleMode::MouseCircle),
        ] {
            assert_eq!(jiggle_mode_for_menu_id(id), Some(expected), "{id}");
        }
    }

    #[test]
    fn other_menu_ids_select_no_jiggle_mode() {
        for id in ["toggle_active", "mode", "quit", "mode_unknown", ""] {
            assert_eq!(jiggle_mode_for_menu_id(id), None, "{id:?}");
        }
    }
}
