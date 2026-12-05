use super::route::{initial_runtime_snapshot, InitialSnapshotInput};
use crate::config::{AppConfig, AppMode};
use crate::{i18n, runtime, schedule};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayRoute {
    Startup,
    TrayToggle,
    Hotkey,
    IpcToggle,
    Tick,
    WifiChanged { active: bool },
    ConfigChanged { policy_changed: bool },
    ProfileLoaded { policy_changed: bool },
    LanguageChanged,
    Resume,
    Quit,
}

impl TrayRoute {
    pub(crate) fn lifecycle_event(self) -> Option<runtime::LifecycleEvent> {
        match self {
            Self::Startup => Some(runtime::LifecycleEvent::Startup),
            Self::TrayToggle | Self::Hotkey | Self::IpcToggle => {
                Some(runtime::LifecycleEvent::TrayToggle)
            }
            Self::Tick => Some(runtime::LifecycleEvent::Tick),
            Self::WifiChanged { active } => Some(runtime::LifecycleEvent::WifiChanged { active }),
            Self::ConfigChanged { policy_changed } | Self::ProfileLoaded { policy_changed } => {
                Some(runtime::LifecycleEvent::ConfigChanged { policy_changed })
            }
            Self::LanguageChanged => None,
            Self::Resume => Some(runtime::LifecycleEvent::Resume),
            Self::Quit => Some(runtime::LifecycleEvent::Quit),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrayPresentation {
    pub(crate) status: runtime::TrayStatus,
    pub(crate) menu_text: String,
    pub(crate) hint_text: String,
    pub(crate) mode_text: String,
    pub(crate) tooltip: String,
    pub(crate) icon: runtime::TrayIcon,
}

pub(crate) struct PresentationInput<'a> {
    pub(crate) snapshot: &'a runtime::RuntimeSnapshot,
    pub(crate) mode: &'a AppMode,
    pub(crate) bundle: &'a i18n::Bundle,
    pub(crate) locale: &'a str,
    pub(crate) clock: &'a dyn schedule::Clock,
}

fn mode_menu_label(mode: &AppMode, bundle: &i18n::Bundle) -> String {
    let mode_key = match mode {
        AppMode::Manual | AppMode::Scheduled => "tray-app-mode-manual",
        AppMode::AlwaysOn => "tray-app-mode-always-on",
        AppMode::WiFi => "tray-app-mode-wifi",
    };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("mode", i18n::t(bundle, mode_key));
    i18n::t_with_args(bundle, "tray-app-mode", Some(&args))
}

pub(crate) fn build_tray_presentation_with_schedule(
    input: PresentationInput<'_>,
    schedule_owned: bool,
) -> TrayPresentation {
    let after_click = tray_toggle_presentation(input.snapshot, schedule_owned);
    build_tray_presentation_with_target(input, after_click)
}

fn build_tray_presentation_with_target(
    input: PresentationInput<'_>,
    after_click: runtime::TrayStatus,
) -> TrayPresentation {
    let status = input.snapshot.status;
    let mut tooltip = i18n::t(input.bundle, status.tooltip_key());
    if matches!(
        status,
        runtime::TrayStatus::Waiting
            | runtime::TrayStatus::Paused
            | runtime::TrayStatus::ActiveOverride
    ) {
        let suffix = match input.snapshot.window.next.as_ref() {
            Some(next) => {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set(
                    "when",
                    i18n::format_next_window(i18n::NextWindowInput {
                        when: input.clock.to_local(next.start),
                        locale: input.locale,
                    }),
                );
                i18n::t_with_args(input.bundle, "tray-next-window", Some(&args))
            }
            None => i18n::t(input.bundle, "tray-no-next-window"),
        };
        tooltip.push_str(" (");
        tooltip.push_str(&suffix);
        tooltip.push(')');
    }
    let menu_lines = status_menu_lines(status, after_click, input.bundle);
    TrayPresentation {
        status,
        menu_text: menu_lines.primary,
        hint_text: menu_lines.hint,
        mode_text: mode_menu_label(input.mode, input.bundle),
        tooltip,
        icon: status.icon(),
    }
}

/// The tray frame painted before the owner starts: the pre-start inactive engine under the
/// loaded configuration.
pub(crate) fn startup_presentation(
    config: &AppConfig,
    bundle: &i18n::Bundle,
    clock: &dyn schedule::Clock,
) -> Result<TrayPresentation, String> {
    let snapshot = initial_runtime_snapshot(InitialSnapshotInput { config, clock })?;
    Ok(build_tray_presentation_with_schedule(
        PresentationInput {
            snapshot: &snapshot,
            mode: &config.mode,
            bundle,
            locale: &config.language,
            clock,
        },
        runtime::schedule_owned(&config.mode, config.schedule_enabled),
    ))
}

#[cfg(test)]
mod startup_presentation_tests {
    use super::*;
    use crate::test_support::SetupClock;

    fn scheduled(mode: AppMode, enabled: bool, start_hour: u8, end_hour: u8) -> AppConfig {
        AppConfig {
            mode,
            schedule_enabled: enabled,
            schedule_start_hour: start_hour,
            schedule_end_hour: end_hour,
            schedule_days: vec!["mon".to_owned()],
            ..AppConfig::default()
        }
    }

    #[test]
    fn an_unscheduled_startup_offers_to_activate() {
        let config = scheduled(AppMode::Manual, false, 7, 9);
        let frame = startup_presentation(&config, &i18n::create_bundle("en"), &SetupClock)
            .expect("startup presentation builds");
        assert_eq!(frame.menu_text, "⚪ Inactive");
        assert_eq!(frame.hint_text, "→ Active");
        assert_eq!(frame.mode_text, "Mode: Manual");
    }

    #[test]
    fn a_schedule_owned_startup_outside_its_window_offers_a_manual_override() {
        // SetupClock is Monday 08:00; the window is 10:00-12:00.
        let config = scheduled(AppMode::Manual, true, 10, 12);
        let frame = startup_presentation(&config, &i18n::create_bundle("en"), &SetupClock)
            .expect("startup presentation builds");
        assert_eq!(frame.menu_text, "📅 Waiting for schedule");
        assert_eq!(frame.hint_text, "→ Active (manual override)");
        assert_eq!(frame.mode_text, "Mode: Manual");
    }

    #[test]
    fn the_mode_line_and_language_come_from_the_loaded_configuration() {
        let config = AppConfig {
            mode: AppMode::AlwaysOn,
            language: "es".to_owned(),
            ..AppConfig::default()
        };
        let frame = startup_presentation(&config, &i18n::create_bundle("es"), &SetupClock)
            .expect("startup presentation builds");
        assert_eq!(frame.mode_text, "Modo: Siempre activo");
    }

    #[test]
    fn an_invalid_schedule_fails_the_startup_presentation() {
        let config = scheduled(AppMode::Manual, true, 25, 9);
        assert!(startup_presentation(&config, &i18n::create_bundle("en"), &SetupClock).is_err());
    }
}

/**
 * @spec-handoff
 * @interface status_menu_lines(current: TrayStatus, after_click: TrayStatus, Bundle)
 *   -> StatusMenuLines
 * @interface tray_toggle_presentation(RuntimeSnapshot, schedule_owned: bool) -> TrayStatus
 * @interface runtime::schedule_owned(mode: &AppMode, schedule_enabled: bool) -> bool
 * @behavior
 *     - Renders the current localized state and fixed emoji in the enabled status item.
 *     - Renders the true click-result state as a disabled hint prefixed by U+2192 and one space.
 * @edge-cases
 *     - A scheduled Active click targets Paused; an unscheduled one targets Inactive.
 *     - The target is supplied by lifecycle logic rather than guessed from the current label.
 * @see ./runtime.rs
 */
#[cfg(test)]
mod tray_status_menu_contract_tests {
    use super::*;
    use crate::config;
    use jiff::civil::{date, DateTime};
    use jiff::tz::TimeZone;
    use jiff::{SignedDuration, Timestamp};

    fn as_utc(local: DateTime) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(local)
            .expect("UTC has no ambiguous local times")
    }

    fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
        as_utc(date(year, month, day).at(hour, minute, 0, 0))
    }

    fn lifecycle_result(
        schedule_owned: bool,
        inside: bool,
        active: bool,
        force_on: bool,
    ) -> runtime::TrayStatus {
        let at = utc(2026, 11, 5, 9, 30);
        let occurrence = schedule::Occurrence {
            start_day: at.to_zoned_datetime(TimeZone::UTC).date(),
            start: at - SignedDuration::from_mins(30),
            end: at + SignedDuration::from_mins(30),
        };
        let window = schedule::ScheduleEvaluation {
            at,
            current: inside.then_some(occurrence),
            next: Some(schedule::Occurrence {
                start_day: at.to_zoned_datetime(TimeZone::UTC).date(),
                start: at + SignedDuration::from_hours(1),
                end: at + SignedDuration::from_hours(2),
            }),
        };
        let override_state = if force_on {
            runtime::OverrideState::ForceOn { until: None }
        } else {
            runtime::OverrideState::None
        };
        let normalized = runtime::normalize_override(runtime::NormalizeInput {
            mode: &config::AppMode::Manual,
            schedule_enabled: schedule_owned,
            window: &window,
            override_state: &override_state,
            event: runtime::LifecycleEvent::TrayToggle,
        });
        runtime::decide_lifecycle(runtime::LifecycleInput {
            mode: &config::AppMode::Manual,
            schedule_enabled: schedule_owned,
            window: &window,
            engine_active: active,
            override_state: &normalized,
            event: runtime::LifecycleEvent::TrayToggle,
            previous_policy: None,
            wifi_active: false,
        })
        .presentation
    }

    #[test]
    fn status_menu_targets_match_the_real_tray_toggle_lifecycle_results() {
        assert_eq!(
            lifecycle_result(false, false, true, false),
            runtime::TrayStatus::Inactive
        );
        assert_eq!(
            lifecycle_result(false, false, false, false),
            runtime::TrayStatus::Active
        );
        assert_eq!(
            lifecycle_result(true, false, false, false),
            runtime::TrayStatus::ActiveOverride
        );
        assert_eq!(
            lifecycle_result(true, true, false, false),
            runtime::TrayStatus::Active
        );
        assert_eq!(
            lifecycle_result(true, false, true, true),
            runtime::TrayStatus::Waiting
        );
        assert_eq!(
            lifecycle_result(true, true, true, false),
            runtime::TrayStatus::Paused
        );
    }

    #[test]
    fn advertised_click_result_matches_lifecycle_for_every_reachable_tray_state() {
        let at = utc(2026, 11, 5, 9, 30);
        for mode in [
            config::AppMode::Manual,
            config::AppMode::AlwaysOn,
            config::AppMode::WiFi,
            config::AppMode::Scheduled,
        ] {
            for schedule_enabled in [false, true] {
                for inside in [false, true] {
                    if !schedule_enabled && inside {
                        continue;
                    }
                    let schedule_owned = runtime::schedule_owned(&mode, schedule_enabled);
                    let current = inside.then(|| schedule::Occurrence {
                        start_day: at.to_zoned_datetime(TimeZone::UTC).date(),
                        start: at - SignedDuration::from_mins(30),
                        end: at + SignedDuration::from_mins(30),
                    });
                    let next = schedule::Occurrence {
                        start_day: at.to_zoned_datetime(TimeZone::UTC).date(),
                        start: at + SignedDuration::from_hours(1),
                        end: at + SignedDuration::from_hours(2),
                    };
                    let states = if schedule_owned {
                        if inside {
                            vec![
                                (true, runtime::OverrideState::None),
                                (
                                    false,
                                    runtime::OverrideState::SkipWindow(
                                        current.clone().expect("inside has an occurrence"),
                                    ),
                                ),
                            ]
                        } else {
                            vec![
                                (false, runtime::OverrideState::None),
                                (true, runtime::OverrideState::ForceOn { until: None }),
                                (true, runtime::OverrideState::None),
                                (false, runtime::OverrideState::ForceOn { until: None }),
                            ]
                        }
                    } else {
                        vec![
                            (false, runtime::OverrideState::None),
                            (true, runtime::OverrideState::None),
                        ]
                    };
                    for (engine_active, override_state) in states {
                        let window = schedule::ScheduleEvaluation {
                            at,
                            current: current.clone(),
                            next: Some(next.clone()),
                        };
                        let normalized = runtime::normalize_override(runtime::NormalizeInput {
                            mode: &mode,
                            schedule_enabled,
                            window: &window,
                            override_state: &override_state,
                            event: runtime::LifecycleEvent::Tick,
                        });
                        let status = runtime::derive_tray_status(runtime::TrayInput {
                            mode: &mode,
                            engine_active,
                            schedule_enabled,
                            window: &window,
                            override_state: &normalized,
                        });
                        let snapshot = runtime::RuntimeSnapshot {
                            engine_active,
                            override_state: normalized.clone(),
                            window,
                            status,
                        };
                        let oracle = runtime::decide_lifecycle(runtime::LifecycleInput {
                            mode: &mode,
                            schedule_enabled,
                            window: &snapshot.window,
                            engine_active,
                            override_state: &normalized,
                            event: runtime::LifecycleEvent::TrayToggle,
                            previous_policy: None,
                            wifi_active: false,
                        });
                        let advertised = tray_toggle_presentation(&snapshot, schedule_owned);
                        assert_eq!(
                            advertised, oracle.presentation,
                            "{mode:?}, enabled={schedule_enabled}, inside={inside}, {status:?}"
                        );
                        let bundle = i18n::create_bundle("en");
                        assert_eq!(
                            status_menu_lines(status, advertised, &bundle),
                            status_menu_lines(status, oracle.presentation, &bundle)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn schedule_ownership_excludes_wifi_and_includes_legacy_scheduled() {
        for mode in [
            config::AppMode::Manual,
            config::AppMode::AlwaysOn,
            config::AppMode::WiFi,
            config::AppMode::Scheduled,
        ] {
            assert!(!runtime::schedule_owned(&mode, false), "{mode:?} off");
        }
        assert!(runtime::schedule_owned(&config::AppMode::Manual, true));
        assert!(runtime::schedule_owned(&config::AppMode::AlwaysOn, true));
        assert!(!runtime::schedule_owned(&config::AppMode::WiFi, true));
        assert!(runtime::schedule_owned(&config::AppMode::Scheduled, true));
    }

    #[test]
    fn status_menu_lines_separate_fixed_emoji_current_labels_from_click_targets_in_english() {
        let english = i18n::create_bundle("en");
        for (current, after_click, primary, hint) in [
            (
                runtime::TrayStatus::Active,
                runtime::TrayStatus::Inactive,
                "🟢 Active",
                "→ Inactive",
            ),
            (
                runtime::TrayStatus::Inactive,
                runtime::TrayStatus::Active,
                "⚪ Inactive",
                "→ Active",
            ),
            (
                runtime::TrayStatus::Waiting,
                runtime::TrayStatus::ActiveOverride,
                "📅 Waiting for schedule",
                "→ Active (manual override)",
            ),
            (
                runtime::TrayStatus::Paused,
                runtime::TrayStatus::Active,
                "⏸️ Paused for this window",
                "→ Active",
            ),
            (
                runtime::TrayStatus::ActiveOverride,
                runtime::TrayStatus::Waiting,
                "🟢 Active (manual override)",
                "→ Waiting for schedule",
            ),
            (
                runtime::TrayStatus::Active,
                runtime::TrayStatus::Paused,
                "🟢 Active",
                "→ Paused for this window",
            ),
        ] {
            assert_eq!(
                status_menu_lines(current, after_click, &english),
                StatusMenuLines {
                    primary: primary.to_owned(),
                    hint: hint.to_owned(),
                }
            );
        }
    }

    #[test]
    fn status_menu_lines_use_the_selected_locale_for_all_states() {
        let spanish = i18n::create_bundle("es");
        for (current, after_click, primary, hint) in [
            (
                runtime::TrayStatus::Active,
                runtime::TrayStatus::Inactive,
                "🟢 Activo",
                "→ Inactivo",
            ),
            (
                runtime::TrayStatus::Inactive,
                runtime::TrayStatus::Active,
                "⚪ Inactivo",
                "→ Activo",
            ),
            (
                runtime::TrayStatus::Waiting,
                runtime::TrayStatus::ActiveOverride,
                "📅 En espera del horario",
                "→ Activo (activación manual)",
            ),
            (
                runtime::TrayStatus::Paused,
                runtime::TrayStatus::Active,
                "⏸️ En pausa durante este periodo",
                "→ Activo",
            ),
            (
                runtime::TrayStatus::ActiveOverride,
                runtime::TrayStatus::Waiting,
                "🟢 Activo (activación manual)",
                "→ En espera del horario",
            ),
        ] {
            assert_eq!(
                status_menu_lines(current, after_click, &spanish),
                StatusMenuLines {
                    primary: primary.to_owned(),
                    hint: hint.to_owned(),
                }
            );
        }
    }
}

const TRAY_ACTIVE_EMOJI: &str = "🟢";
const TRAY_INACTIVE_EMOJI: &str = "⚪";
const TRAY_WAITING_EMOJI: &str = "📅";
const TRAY_PAUSED_EMOJI: &str = "⏸️";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StatusMenuLines {
    pub(crate) primary: String,
    pub(crate) hint: String,
}

pub(crate) fn status_menu_lines(
    current: runtime::TrayStatus,
    after_click: runtime::TrayStatus,
    bundle: &i18n::Bundle,
) -> StatusMenuLines {
    let emoji = match current {
        runtime::TrayStatus::Active | runtime::TrayStatus::ActiveOverride => TRAY_ACTIVE_EMOJI,
        runtime::TrayStatus::Inactive => TRAY_INACTIVE_EMOJI,
        runtime::TrayStatus::Waiting => TRAY_WAITING_EMOJI,
        runtime::TrayStatus::Paused => TRAY_PAUSED_EMOJI,
    };
    let key = |status| match status {
        runtime::TrayStatus::Inactive => "tray-inactive",
        _ => status.menu_key(),
    };
    StatusMenuLines {
        primary: format!("{emoji} {}", i18n::t(bundle, key(current))),
        hint: format!("→ {}", i18n::t(bundle, key(after_click))),
    }
}

pub(crate) fn tray_toggle_presentation(
    snapshot: &runtime::RuntimeSnapshot,
    schedule_owned: bool,
) -> runtime::TrayStatus {
    if schedule_owned {
        match (snapshot.engine_active, snapshot.window.in_window()) {
            (true, true) => runtime::TrayStatus::Paused,
            (true, false) => runtime::TrayStatus::Waiting,
            (false, true) => runtime::TrayStatus::Active,
            (false, false) => runtime::TrayStatus::ActiveOverride,
        }
    } else if snapshot.engine_active {
        runtime::TrayStatus::Inactive
    } else {
        runtime::TrayStatus::Active
    }
}

/// Pure selection logic: which Fluent key names the tray accessibility-warning item's
/// text when the checked condition is *not* satisfied?
///
/// Linux never had a macOS-style accessibility permission to grant — the real gating
/// condition there is whether `xdotool` is present on `PATH` (see
/// `LinuxPermissionChecker::check_accessibility`). Kept as a pure `bool -> &str` function,
/// separate from any `#[cfg(target_os = ...)]` gate, so the decision is unit-testable on
/// every build target.
fn warn_key_for(is_linux: bool) -> &'static str {
    if is_linux {
        "tray-xdotool-missing"
    } else {
        "tray-grant-accessibility"
    }
}

/// Pure selection logic: which Fluent key names the tray accessibility item's text when
/// the checked condition *is* satisfied? Counterpart to `warn_key_for`.
fn ok_key_for(is_linux: bool) -> &'static str {
    if is_linux {
        "tray-xdotool-ok"
    } else {
        "tray-accessibility-ok"
    }
}

/// Fluent key for the tray accessibility-warning item on this build target.
#[cfg(target_os = "linux")]
pub(crate) fn accessibility_warn_key() -> &'static str {
    warn_key_for(true)
}

/// Fluent key for the tray accessibility-warning item on this build target.
#[cfg(not(target_os = "linux"))]
pub(crate) fn accessibility_warn_key() -> &'static str {
    warn_key_for(false)
}

/// Fluent key for the tray accessibility-OK item on this build target.
#[cfg(target_os = "linux")]
pub(crate) fn accessibility_ok_key() -> &'static str {
    ok_key_for(true)
}

/// Fluent key for the tray accessibility-OK item on this build target.
#[cfg(not(target_os = "linux"))]
pub(crate) fn accessibility_ok_key() -> &'static str {
    ok_key_for(false)
}

#[cfg(test)]
mod mode_menu_label_tests {
    use super::*;

    #[test]
    fn mode_menu_labels_render_every_locale_without_fluent_placeholders() {
        for locale in ["en", "es", "fr", "de", "pt-BR", "ja", "zh-Hans", "ko"] {
            let bundle = i18n::create_bundle(locale);
            let labels = [
                AppMode::Manual,
                AppMode::AlwaysOn,
                AppMode::WiFi,
                AppMode::Scheduled,
            ]
            .map(|mode| mode_menu_label(&mode, &bundle));
            for label in &labels {
                assert!(
                    !label.contains(['{', '}', '$']),
                    "{locale} label {label:?} keeps a Fluent placeholder or escape"
                );
            }
            assert_ne!(labels[0], labels[1], "{locale} tells Manual from Always On");
            assert_ne!(labels[0], labels[2], "{locale} tells Manual from WiFi");
            assert_eq!(labels[0], labels[3], "{locale} shows Scheduled as Manual");
        }
    }
}

// @spec-handoff
// Interface:
//   `fn warn_key_for(is_linux: bool) -> &'static str`
//   `fn ok_key_for(is_linux: bool) -> &'static str`
//   `fn accessibility_warn_key() -> &'static str` (thin `#[cfg(target_os = "linux")]` wrapper
//     over `warn_key_for`)
//   `fn accessibility_ok_key() -> &'static str` (thin `#[cfg(target_os = "linux")]` wrapper
//     over `ok_key_for`)
// Purpose: select the correct Fluent key id for the tray accessibility-warning menu item
//   depending on target OS, so macOS/Windows keep their existing "Grant Accessibility"
//   semantic copy while Linux gets copy naming the real condition (missing `xdotool`).
// Behavior:
//   - `warn_key_for(true)` (Linux) returns `"tray-xdotool-missing"`.
//   - `warn_key_for(false)` (macOS/Windows) returns `"tray-grant-accessibility"`.
//   - `ok_key_for(true)` (Linux) returns `"tray-xdotool-ok"`.
//   - `ok_key_for(false)` (macOS/Windows) returns `"tray-accessibility-ok"`.
// Edge cases:
//   - The pure `_for(bool)` functions carry the branch logic and are unit-tested
//     unconditionally (no `#[cfg(target_os = ...)]` gate on the test module itself), per the
//     step spec's instruction to keep the decision testable without a Linux-only test gate.
//   - The real `#[cfg(target_os = "linux")]`-gated `accessibility_warn_key`/
//     `accessibility_ok_key` wrappers are exercised indirectly by the tray call sites; they
//     are not unit-tested directly since their body is a one-line delegation with no branch.
#[cfg(test)]
mod accessibility_key_selection_tests {
    use super::*;

    #[test]
    fn warn_key_for_linux_is_xdotool_missing() {
        assert_eq!(warn_key_for(true), "tray-xdotool-missing");
    }

    #[test]
    fn warn_key_for_non_linux_is_grant_accessibility() {
        assert_eq!(warn_key_for(false), "tray-grant-accessibility");
    }

    #[test]
    fn ok_key_for_linux_is_xdotool_ok() {
        assert_eq!(ok_key_for(true), "tray-xdotool-ok");
    }

    #[test]
    fn ok_key_for_non_linux_is_accessibility_ok() {
        assert_eq!(ok_key_for(false), "tray-accessibility-ok");
    }
}
