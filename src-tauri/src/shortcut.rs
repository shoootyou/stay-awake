use crate::owner;
use crate::tray::presentation::TrayRoute;
use tauri::Manager;

/// Parse a human-readable shortcut string like `"CmdOrCtrl+Shift+J"` into a
/// [`Shortcut`] that can be registered with the global-shortcut plugin.
pub(crate) fn parse_shortcut_string(s: &str) -> Option<tauri_plugin_global_shortcut::Shortcut> {
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    if parts.is_empty() {
        return None;
    }

    let mut mods: Option<Modifiers> = None;
    let mut add_mod = |m: Modifiers| {
        mods = Some(match mods {
            Some(existing) => existing | m,
            None => m,
        });
    };

    for part in &parts[..parts.len().saturating_sub(1)] {
        match part.to_lowercase().as_str() {
            "ctrl" | "control" => add_mod(Modifiers::CONTROL),
            "cmd" | "meta" | "super" | "command" => add_mod(Modifiers::META),
            "cmdorctrl" | "commandorcontrol" => {
                #[cfg(target_os = "macos")]
                add_mod(Modifiers::META);
                #[cfg(not(target_os = "macos"))]
                add_mod(Modifiers::CONTROL);
            }
            "shift" => add_mod(Modifiers::SHIFT),
            "alt" | "option" => add_mod(Modifiers::ALT),
            _ => return None,
        }
    }

    let key_str = parts.last()?.to_uppercase();
    let code = match key_str.as_str() {
        "A" => Code::KeyA,
        "B" => Code::KeyB,
        "C" => Code::KeyC,
        "D" => Code::KeyD,
        "E" => Code::KeyE,
        "F" => Code::KeyF,
        "G" => Code::KeyG,
        "H" => Code::KeyH,
        "I" => Code::KeyI,
        "J" => Code::KeyJ,
        "K" => Code::KeyK,
        "L" => Code::KeyL,
        "M" => Code::KeyM,
        "N" => Code::KeyN,
        "O" => Code::KeyO,
        "P" => Code::KeyP,
        "Q" => Code::KeyQ,
        "R" => Code::KeyR,
        "S" => Code::KeyS,
        "T" => Code::KeyT,
        "U" => Code::KeyU,
        "V" => Code::KeyV,
        "W" => Code::KeyW,
        "X" => Code::KeyX,
        "Y" => Code::KeyY,
        "Z" => Code::KeyZ,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "F1" => Code::F1,
        "F2" => Code::F2,
        "F3" => Code::F3,
        "F4" => Code::F4,
        "F5" => Code::F5,
        "F6" => Code::F6,
        "F7" => Code::F7,
        "F8" => Code::F8,
        "F9" => Code::F9,
        "F10" => Code::F10,
        "F11" => Code::F11,
        "F12" => Code::F12,
        "SPACE" => Code::Space,
        "ENTER" | "RETURN" => Code::Enter,
        "ESCAPE" | "ESC" => Code::Escape,
        "TAB" => Code::Tab,
        _ => return None,
    };

    Some(Shortcut::new(mods, code))
}

/// The configured hotkey, or CmdOrCtrl+Shift+J when it does not parse.
fn shortcut_or_default(hotkey: &str) -> tauri_plugin_global_shortcut::Shortcut {
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    parse_shortcut_string(hotkey).unwrap_or_else(|| {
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
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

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
    /*
     * @spec-handoff
     * @interface parse_shortcut_string()
     * @behavior
     *   - Shortcut aliases produce the same registered shortcut and invalid parts are rejected.
     * @edge-cases
     *   - Empty or unknown shortcut parts are invalid.
     */
    use super::*;

    #[cfg(desktop)]
    #[test]
    fn shortcut_parser_accepts_aliases_and_rejects_unknown_parts() {
        use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

        let cmd_or_ctrl = if cfg!(target_os = "macos") {
            Modifiers::SUPER
        } else {
            Modifiers::CONTROL
        };
        assert_eq!(
            parse_shortcut_string("CmdOrCtrl + Shift + J"),
            Some(Shortcut::new(
                Some(cmd_or_ctrl | Modifiers::SHIFT),
                Code::KeyJ
            ))
        );
        assert_eq!(parse_shortcut_string("Ctrl+Hyper+J"), None);
        assert_eq!(parse_shortcut_string(""), None);
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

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
