use crate::config::JiggleMode;
use crate::i18n;
use crate::owner::{self, ConfigOrigin};
use crate::platform::PermissionChecker;
use crate::tray::presentation::{
    accessibility_ok_key, accessibility_warn_key, TrayPresentation, TrayRoute,
};
use crate::{app_windows, exit};
use std::sync::Arc;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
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

pub(crate) struct TrayMenu {
    pub(crate) menu: Menu<tauri::Wry>,
    pub(crate) toggle_item: MenuItem<tauri::Wry>,
    pub(crate) toggle_hint: MenuItem<tauri::Wry>,
    pub(crate) mode_info: MenuItem<tauri::Wry>,
    pub(crate) accessibility_item: MenuItem<tauri::Wry>,
    pub(crate) accessibility_ok_text: String,
}

pub(crate) fn build_tray_menu(
    app: &tauri::App,
    bundle: &i18n::Bundle,
    presentation: &TrayPresentation,
    has_accessibility: bool,
) -> tauri::Result<TrayMenu> {
    // Resolve tray labels from the i18n bundle.
    let tr = |id: &str| i18n::t(bundle, id);

    let toggle_item = MenuItem::with_id(
        app,
        "toggle_active",
        &presentation.menu_text,
        true,
        None::<&str>,
    )?;
    #[rustfmt::skip]
    let toggle_hint = MenuItem::with_id(app, "toggle_hint", &presentation.hint_text, false, None::<&str>)?;
    #[rustfmt::skip]
    let mode_info = MenuItem::with_id(app, "mode_info", &presentation.mode_text, false, None::<&str>)?;

    let mode_power =
        MenuItem::with_id(app, "mode_power", tr("tray-mode-power"), true, None::<&str>)?;
    let mode_subtle = MenuItem::with_id(
        app,
        "mode_subtle",
        tr("tray-mode-subtle"),
        true,
        None::<&str>,
    )?;
    let mode_zen = MenuItem::with_id(app, "mode_zen", tr("tray-mode-zen"), true, None::<&str>)?;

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
        (format!("\u{1f7e2} {}", tr(accessibility_ok_key())), false)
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
    let about_item = MenuItem::with_id(app, "about", tr("tray-about"), true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", tr("tray-quit"), true, None::<&str>)?;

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

    let accessibility_ok_text = format!("\u{1f7e2} {}", tr(accessibility_ok_key()));
    Ok(TrayMenu {
        menu,
        toggle_item,
        toggle_hint,
        mode_info,
        accessibility_item,
        accessibility_ok_text,
    })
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
