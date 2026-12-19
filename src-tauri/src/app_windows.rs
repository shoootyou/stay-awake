use tauri::Manager;

/// Show the settings window, creating it dynamically if the config-defined
/// instance was closed by the user.
pub(crate) fn show_settings_window(app: &tauri::AppHandle) {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    #[cfg(target_os = "macos")]
    set_macos_regular_app();

    if let Some(win) = app.get_webview_window("settings") {
        let _ = win.show();
        let _ = win.set_focus();
    } else {
        match WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings.html".into()))
            .title("Stay Awake Settings")
            .inner_size(480.0, 720.0)
            .resizable(false)
            .center()
            .build()
        {
            Ok(win) => {
                let _ = win.set_focus();
            }
            Err(e) => log::error!("Failed to create settings window: {}", e),
        }
    }
}

/// What reached the running app, as far as the Settings window is concerned. Tauri's
/// `RunEvent::Reopen` cannot be built outside macOS, so the choice is made over this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only the macOS run event handler builds Reopen and Other"
    )
)]
enum Wakeup {
    /// A second copy of the app was started and handed over to this one.
    SecondInstance,
    /// The Dock icon was clicked or the app was opened again from Finder.
    Reopen,
    /// Any other run event.
    Other,
}

/// A second start and a Reopen bring Settings forward: the app has no other window to show.
fn opens_settings(wakeup: Wakeup) -> bool {
    matches!(wakeup, Wakeup::SecondInstance | Wakeup::Reopen)
}

#[cfg(target_os = "macos")]
fn wakeup_of(event: &tauri::RunEvent) -> Wakeup {
    match event {
        tauri::RunEvent::Reopen { .. } => Wakeup::Reopen,
        _ => Wakeup::Other,
    }
}

/// Called on the thread of the single-instance plugin, which is not the main thread.
pub(crate) fn on_second_instance(app: &tauri::AppHandle) {
    log::info!("Another instance attempted to start -- opening Settings in the running one");
    if opens_settings(Wakeup::SecondInstance) {
        let handle = app.clone();
        if let Err(e) = app.run_on_main_thread(move || show_settings_window(&handle)) {
            log::error!("Failed to open settings for the second instance: {}", e);
        }
    }
}

/// Show the About window with version and author information.
pub(crate) fn show_about_window(app: &tauri::AppHandle) {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    #[cfg(target_os = "macos")]
    set_macos_regular_app();

    if let Some(win) = app.get_webview_window("about") {
        let _ = win.show();
        let _ = win.set_focus();
    } else {
        match WebviewWindowBuilder::new(app, "about", WebviewUrl::App("about.html".into()))
            .title("About Stay Awake")
            .inner_size(360.0, 340.0)
            .resizable(false)
            .center()
            .build()
        {
            Ok(win) => {
                let _ = win.set_focus();
            }
            Err(e) => log::error!("Failed to create about window: {}", e),
        }
    }
}

/// Configure the macOS app as an Accessory (no Dock icon, no menu bar).
/// Must be called before the Tauri builder runs.
#[cfg(target_os = "macos")]
fn configure_macos_app() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSMenu};

    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let empty_menu = NSMenu::new(mtm);
        app.setMainMenu(Some(&empty_menu));
    }
}

/// Temporarily promote to Regular app (shows in Dock + Cmd-Tab with proper icon).
#[cfg(target_os = "macos")]
fn set_macos_regular_app() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSImage};
    use objc2_foundation::NSData;

    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        // Set the app icon programmatically (works even in dev mode without a bundle).
        let icon_bytes = include_bytes!("../icons/icon.png");
        let data =
            unsafe { NSData::dataWithBytes_length(icon_bytes.as_ptr().cast(), icon_bytes.len()) };
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            unsafe { app.setApplicationIconImage(Some(&image)) };
        }
    }
}

/// Demote back to Accessory (hides from Dock + Cmd-Tab).
#[cfg(target_os = "macos")]
fn set_macos_accessory_app() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
}

/// Keeps the app out of the Dock: Accessory policy once Tauri is ready, and again when the
/// last window closes.
#[cfg(target_os = "macos")]
pub(crate) fn on_run_event(app: &tauri::AppHandle, event: &tauri::RunEvent) {
    match event {
        tauri::RunEvent::Ready => {
            // Set Accessory policy AFTER Tauri finishes setup,
            // otherwise Tauri overrides it during initialization.
            configure_macos_app();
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
                set_macos_accessory_app();
            }
        }
        _ => {}
    }
    if opens_settings(wakeup_of(event)) {
        show_settings_window(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_instance_opens_settings() {
        assert!(opens_settings(Wakeup::SecondInstance));
    }

    #[test]
    fn a_macos_reopen_opens_settings() {
        assert!(opens_settings(Wakeup::Reopen));
    }

    #[test]
    fn any_other_run_event_leaves_settings_alone() {
        assert!(!opens_settings(Wakeup::Other));
    }
}
