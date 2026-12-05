use crate::owner;
use crate::shortcut;
use crate::tray::presentation::TrayRoute;
use tauri::Manager;
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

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
