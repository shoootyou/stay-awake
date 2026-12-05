use super::menu;
#[cfg(target_os = "linux")]
use super::native::is_appindicator_panic_message;
use super::native::{tray_tint_for, NativeTraySink, NativeTrayTargets, TrayImages, TrayTint};
use super::presentation::TrayPresentation;
use crate::i18n;
use crate::platform::PermissionChecker;
use std::sync::Arc;
use tauri::tray::TrayIconBuilder;

/// Builds the tray icon and its menu, and returns the sink that paints them.
pub(crate) fn install_tray(
    app: &tauri::App,
    language: &str,
    presentation: &TrayPresentation,
    perm_checker: &Arc<dyn PermissionChecker>,
    has_accessibility: bool,
) -> Result<NativeTraySink, Box<dyn std::error::Error>> {
    let tray_bundle = i18n::create_bundle(language);
    let menu::TrayMenu {
        menu,
        toggle_item,
        toggle_hint,
        mode_info,
        accessibility_item,
        accessibility_ok_text: acc_ok_text,
    } = menu::build_tray_menu(app, &tray_bundle, presentation, has_accessibility)?;

    let perm_for_tray = Arc::clone(perm_checker);
    let accessibility_clone = accessibility_item.clone();

    let tray_images = TrayImages::load()?;

    #[cfg(target_os = "linux")]
    install_panic_hook();

    let tray = TrayIconBuilder::with_id("main")
        .icon(match tray_tint_for(presentation.icon) {
            TrayTint::Full => tray_images.full.clone(),
            TrayTint::Dimmed => tray_images.dimmed.clone(),
        })
        .tooltip(&presentation.tooltip)
        .menu(&menu)
        .show_menu_on_left_click(true);
    let tray = tray
        .on_menu_event(move |app, event| {
            menu::on_menu_event(
                app,
                &event,
                &perm_for_tray,
                &accessibility_clone,
                &acc_ok_text,
            )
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
    sink.apply_initial(presentation)?;
    Ok(sink)
}

/// Under `panic = "abort"` (release profile), a missing
/// libayatana-appindicator3 causes an unavoidable abort inside
/// TrayIconBuilder::build(). This does NOT prevent the abort — it only
/// makes the failure actionable by naming the missing package on stderr
/// before the process goes down.
#[cfg(target_os = "linux")]
pub(crate) fn install_panic_hook() {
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
