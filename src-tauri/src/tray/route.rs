use super::presentation::{
    build_tray_presentation_with_schedule, PresentationInput, TrayPresentation, TrayRoute,
};
use crate::{config, i18n, runtime, schedule};

pub(crate) trait TraySink {
    fn publish(&mut self, route: TrayRoute, presentation: &TrayPresentation) -> Result<(), String>;

    /// Reports an owner operation error when no caller is waiting for a reply.
    fn report_error(&mut self, error: &str) {
        log::error!("runtime operation failed: {error}");
    }
}

pub(crate) struct InitialSnapshotInput<'a> {
    pub(crate) config: &'a config::AppConfig,
    pub(crate) clock: &'a dyn schedule::Clock,
}

pub(crate) fn initial_runtime_snapshot(
    input: InitialSnapshotInput<'_>,
) -> Result<runtime::RuntimeSnapshot, String> {
    let schedule = schedule::Schedule::from_config(input.config)?;
    let window = schedule::evaluate_schedule(schedule::ScheduleInput {
        schedule: &schedule,
        at: input.clock.now(),
        clock: input.clock,
    })?;
    let override_state = runtime::normalize_override(runtime::NormalizeInput {
        mode: &input.config.mode,
        schedule_enabled: schedule.enabled,
        window: &window,
        override_state: &runtime::OverrideState::None,
        event: runtime::LifecycleEvent::Tick,
    });
    let status = runtime::derive_tray_status(runtime::TrayInput {
        mode: &input.config.mode,
        engine_active: false,
        schedule_enabled: schedule.enabled,
        window: &window,
        override_state: &override_state,
    });
    Ok(runtime::RuntimeSnapshot {
        engine_active: false,
        override_state,
        window,
        status,
    })
}

/// The tray frame painted before the owner starts: the pre-start inactive engine under the
/// loaded configuration.
pub(crate) fn startup_presentation(
    config: &config::AppConfig,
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

pub(crate) struct TrayRefreshInput<'a> {
    pub(crate) route: TrayRoute,
    pub(crate) presentation: &'a TrayPresentation,
}

pub(crate) fn refresh_tray_status(
    input: TrayRefreshInput<'_>,
    sink: &mut dyn TraySink,
) -> Result<(), String> {
    sink.publish(input.route, input.presentation)
}

pub(crate) struct RuntimeRouteInput<'a> {
    pub(crate) route: TrayRoute,
    pub(crate) config: &'a config::AppConfig,
    pub(crate) clock: &'a dyn schedule::Clock,
    pub(crate) bundle: &'a i18n::Bundle,
}

pub(crate) fn handle_runtime_route(
    input: RuntimeRouteInput<'_>,
    supervisor: &mut runtime::Supervisor,
    backend: &mut dyn runtime::EngineBackend,
    sink: &mut dyn TraySink,
) -> Result<runtime::RuntimeSnapshot, String> {
    let lifecycle_result = match input.route.lifecycle_event() {
        Some(event) => supervisor.reconcile(
            runtime::ReconcileInput {
                config: input.config,
                clock: input.clock,
                event,
            },
            backend,
        ),
        None => supervisor
            .snapshot()
            .cloned()
            .ok_or_else(|| "tray status is not initialized".to_owned()),
    };
    let snapshot = match lifecycle_result.as_ref() {
        Ok(snapshot) => snapshot.clone(),
        Err(_) => supervisor
            .snapshot()
            .cloned()
            .ok_or_else(|| "runtime reconciliation produced no snapshot".to_owned())?,
    };
    let presentation = build_tray_presentation_with_schedule(
        PresentationInput {
            snapshot: &snapshot,
            mode: &input.config.mode,
            bundle: input.bundle,
            locale: &input.config.language,
            clock: input.clock,
        },
        runtime::schedule_owned(&input.config.mode, input.config.schedule_enabled),
    );
    let publish_result = refresh_tray_status(
        TrayRefreshInput {
            route: input.route,
            presentation: &presentation,
        },
        sink,
    );
    match (lifecycle_result, publish_result) {
        (Ok(_), Ok(())) => Ok(snapshot),
        (Err(lifecycle_error), Ok(())) => Err(lifecycle_error),
        (Ok(_), Err(publish_error)) => Err(publish_error),
        (Err(lifecycle_error), Err(publish_error)) => Err(format!(
            "{lifecycle_error}; tray status publication failed: {publish_error}"
        )),
    }
}

/**
 * @spec-handoff
 * @interface handle_runtime_route(RuntimeRouteInput, Supervisor, EngineBackend, TraySink)
 * @behavior
 *   - Startup follows the checkbox lifecycle for Manual and AlwaysOn modes.
 *   - A schedule-enabled startup starts only inside its selected window.
 *   - Legacy Scheduled uses the Manual startup behavior without changing persisted config.
 *
 * @edge-cases
 *   - Every startup publishes exactly one truthful tray status.
 */
#[cfg(test)]
mod tray_refresh_contract_tests {
    /*
     * @spec-handoff
     * @interface TrayRoute::lifecycle_event; build_tray_presentation; refresh_tray_status
     * @behavior
     *   - Every runtime route maps to its prescribed lifecycle event and publishes once.
     *   - Presentations use the current bundle for menu text, tooltip, and state icon.
     * @edge-cases
     *   - WiFi has only Active or Inactive states; failed backend work publishes actual state.
     *   - A language change redraws from the replacement bundle without a lifecycle action.
     */
    use super::*;
    use crate::config::{AppConfig, AppMode};
    use crate::tray::presentation::{status_menu_lines, tray_toggle_presentation};
    use jiff::civil::{date, DateTime};
    use jiff::tz::TimeZone;
    use jiff::{Timestamp, ZonedDateTime};
    use schedule::LocalResult;

    fn as_utc(local: DateTime) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(local)
            .expect("UTC has no ambiguous local times")
    }

    #[derive(Default)]
    struct RecordingSink {
        calls: Vec<(TrayRoute, TrayPresentation)>,
    }

    impl TraySink for RecordingSink {
        fn publish(
            &mut self,
            route: TrayRoute,
            presentation: &TrayPresentation,
        ) -> Result<(), String> {
            self.calls.push((route, presentation.clone()));
            Ok(())
        }
    }

    struct FixedClock(Timestamp);

    impl schedule::Clock for FixedClock {
        fn now(&self) -> Timestamp {
            self.0
        }

        fn to_local(&self, instant: Timestamp) -> ZonedDateTime {
            instant.to_zoned_datetime(TimeZone::UTC)
        }

        fn resolve_local(&self, local: DateTime) -> LocalResult<Timestamp> {
            LocalResult::Single(as_utc(local))
        }
    }

    #[derive(Default)]
    struct RecordingBackend {
        active: bool,
        fail_start: bool,
        start_calls: usize,
        stop_calls: usize,
    }

    impl runtime::EngineBackend for RecordingBackend {
        fn start(&mut self) -> Result<(), String> {
            self.start_calls += 1;
            if self.fail_start {
                return Err("start failed".to_owned());
            }
            self.active = true;
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            self.stop_calls += 1;
            self.active = false;
            Ok(())
        }

        fn is_active(&self) -> bool {
            self.active
        }

        fn set_jiggle_policy(&mut self, _: runtime::JigglePolicy) {}
    }

    fn at(hour: i8) -> Timestamp {
        as_utc(date(2026, 3, 2).at(hour, 0, 0, 0))
    }

    fn snapshot(status: runtime::TrayStatus) -> runtime::RuntimeSnapshot {
        let window = schedule::ScheduleEvaluation {
            at: at(10),
            current: None,
            next: None,
        };
        let override_state = runtime::normalize_override(runtime::NormalizeInput {
            mode: &AppMode::Manual,
            schedule_enabled: false,
            window: &window,
            override_state: &runtime::OverrideState::None,
            event: runtime::LifecycleEvent::Tick,
        });
        runtime::RuntimeSnapshot {
            engine_active: matches!(
                status,
                runtime::TrayStatus::Active | runtime::TrayStatus::ActiveOverride
            ),
            override_state,
            window,
            status,
        }
    }

    fn presentation_snapshot(
        status: runtime::TrayStatus,
        schedule_owned: bool,
    ) -> runtime::RuntimeSnapshot {
        let current = (status == runtime::TrayStatus::Paused).then(|| schedule::Occurrence {
            start_day: at(10).to_zoned_datetime(TimeZone::UTC).date(),
            start: at(9),
            end: at(11),
        });
        let window = schedule::ScheduleEvaluation {
            at: at(10),
            current: current.clone(),
            next: None,
        };
        let override_state = match status {
            runtime::TrayStatus::Paused => runtime::OverrideState::SkipWindow(
                current.expect("paused state has a current occurrence"),
            ),
            runtime::TrayStatus::ActiveOverride => runtime::OverrideState::ForceOn { until: None },
            _ => runtime::OverrideState::None,
        };
        let normalized = runtime::normalize_override(runtime::NormalizeInput {
            mode: &AppMode::Manual,
            schedule_enabled: schedule_owned,
            window: &window,
            override_state: &override_state,
            event: runtime::LifecycleEvent::Tick,
        });
        runtime::RuntimeSnapshot {
            engine_active: matches!(
                status,
                runtime::TrayStatus::Active | runtime::TrayStatus::ActiveOverride
            ),
            override_state: normalized,
            window,
            status,
        }
    }

    #[test]
    fn every_tray_route_maps_to_its_prescribed_lifecycle_event() {
        let cases = [
            (TrayRoute::Startup, Some(runtime::LifecycleEvent::Startup)),
            (
                TrayRoute::TrayToggle,
                Some(runtime::LifecycleEvent::TrayToggle),
            ),
            (TrayRoute::Hotkey, Some(runtime::LifecycleEvent::TrayToggle)),
            (
                TrayRoute::IpcToggle,
                Some(runtime::LifecycleEvent::TrayToggle),
            ),
            (TrayRoute::Tick, Some(runtime::LifecycleEvent::Tick)),
            (
                TrayRoute::WifiChanged { active: true },
                Some(runtime::LifecycleEvent::WifiChanged { active: true }),
            ),
            (
                TrayRoute::ConfigChanged {
                    policy_changed: true,
                },
                Some(runtime::LifecycleEvent::ConfigChanged {
                    policy_changed: true,
                }),
            ),
            (
                TrayRoute::ProfileLoaded {
                    policy_changed: false,
                },
                Some(runtime::LifecycleEvent::ConfigChanged {
                    policy_changed: false,
                }),
            ),
            (TrayRoute::LanguageChanged, None),
            (TrayRoute::Resume, Some(runtime::LifecycleEvent::Resume)),
            (TrayRoute::Quit, Some(runtime::LifecycleEvent::Quit)),
        ];
        for (route, expected) in cases {
            assert_eq!(route.lifecycle_event(), expected, "{route:?}");
        }
    }

    #[test]
    fn builds_and_publishes_the_english_presentation_for_every_status() {
        let clock = FixedClock(at(10));
        let bundle = i18n::create_bundle("en");
        let cases = [
            (
                runtime::TrayStatus::Active,
                false,
                "🟢 Active",
                "→ Inactive",
                "Stay Awake — Active",
                runtime::TrayIcon::Active,
            ),
            (
                runtime::TrayStatus::Inactive,
                false,
                "⚪ Inactive",
                "→ Active",
                "Stay Awake — Inactive",
                runtime::TrayIcon::Inactive,
            ),
            (
                runtime::TrayStatus::Waiting,
                true,
                "📅 Waiting for schedule",
                "→ Active (manual override)",
                "Stay Awake: waiting for schedule (No upcoming window)",
                runtime::TrayIcon::Waiting,
            ),
            (
                runtime::TrayStatus::Paused,
                true,
                "⏸️ Paused for this window",
                "→ Active",
                "Stay Awake: paused for this window (No upcoming window)",
                runtime::TrayIcon::Inactive,
            ),
            (
                runtime::TrayStatus::ActiveOverride,
                true,
                "🟢 Active (manual override)",
                "→ Waiting for schedule",
                "Stay Awake: active by manual override (No upcoming window)",
                runtime::TrayIcon::Active,
            ),
        ];
        let mut sink = RecordingSink::default();
        for (status, schedule_owned, menu_text, hint_text, tooltip, icon) in cases {
            let state = presentation_snapshot(status, schedule_owned);
            let presentation = build_tray_presentation_with_schedule(
                PresentationInput {
                    snapshot: &state,
                    mode: &AppMode::Manual,
                    bundle: &bundle,
                    locale: "en",
                    clock: &clock,
                },
                schedule_owned,
            );
            assert_eq!(presentation.status, status);
            assert_eq!(presentation.menu_text, menu_text);
            assert_eq!(presentation.hint_text, hint_text);
            let lines = status_menu_lines(
                status,
                tray_toggle_presentation(&state, schedule_owned),
                &bundle,
            );
            assert_eq!(presentation.menu_text, lines.primary);
            assert_eq!(presentation.hint_text, lines.hint);
            assert_eq!(presentation.tooltip, tooltip);
            assert_eq!(presentation.icon, icon);
            refresh_tray_status(
                TrayRefreshInput {
                    route: TrayRoute::Tick,
                    presentation: &presentation,
                },
                &mut sink,
            )
            .expect("recording sink accepts publication");
        }
        assert_eq!(sink.calls.len(), cases.len());
    }

    #[test]
    fn refresh_publishes_exactly_one_named_presentation_per_call() {
        let presentation = TrayPresentation {
            status: runtime::TrayStatus::Waiting,
            menu_text: "Waiting for schedule".to_owned(),
            hint_text: "→ Active (manual override)".to_owned(),
            mode_text: "Mode: Manual".to_owned(),
            tooltip: "Stay Awake: waiting for schedule (No upcoming window)".to_owned(),
            icon: runtime::TrayIcon::Waiting,
        };
        let routes = [
            TrayRoute::Startup,
            TrayRoute::Tick,
            TrayRoute::LanguageChanged,
        ];
        let mut sink = RecordingSink::default();
        for route in routes {
            refresh_tray_status(
                TrayRefreshInput {
                    route,
                    presentation: &presentation,
                },
                &mut sink,
            )
            .expect("recording sink accepts publication");
        }
        assert_eq!(sink.calls.len(), routes.len());
        assert_eq!(
            sink.calls,
            routes
                .into_iter()
                .map(|route| (route, presentation.clone()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn runtime_routes_publish_once_and_language_refreshes_an_initialized_snapshot() {
        let clock = FixedClock(at(10));
        let bundle = i18n::create_bundle("en");
        let config = AppConfig::default();
        let routes = [
            (TrayRoute::Startup, 0, 0, runtime::TrayStatus::Inactive),
            (TrayRoute::TrayToggle, 1, 0, runtime::TrayStatus::Active),
            (TrayRoute::Hotkey, 1, 0, runtime::TrayStatus::Active),
            (TrayRoute::IpcToggle, 1, 0, runtime::TrayStatus::Active),
            (TrayRoute::Tick, 0, 0, runtime::TrayStatus::Inactive),
            (
                TrayRoute::WifiChanged { active: true },
                0,
                0,
                runtime::TrayStatus::Inactive,
            ),
            (
                TrayRoute::ConfigChanged {
                    policy_changed: false,
                },
                0,
                0,
                runtime::TrayStatus::Inactive,
            ),
            (
                TrayRoute::ProfileLoaded {
                    policy_changed: true,
                },
                0,
                0,
                runtime::TrayStatus::Inactive,
            ),
            (TrayRoute::Resume, 0, 0, runtime::TrayStatus::Inactive),
            (TrayRoute::Quit, 0, 0, runtime::TrayStatus::Inactive),
        ];
        for (route, starts, stops, status) in routes {
            let mut supervisor = runtime::Supervisor::new();
            let mut backend = RecordingBackend::default();
            let mut sink = RecordingSink::default();
            let snapshot = handle_runtime_route(
                RuntimeRouteInput {
                    route,
                    config: &config,
                    clock: &clock,
                    bundle: &bundle,
                },
                &mut supervisor,
                &mut backend,
                &mut sink,
            )
            .expect("the route returns a snapshot");
            assert_eq!(sink.calls.len(), 1, "{route:?}");
            assert_eq!(backend.start_calls, starts, "{route:?}");
            assert_eq!(backend.stop_calls, stops, "{route:?}");
            assert_eq!(sink.calls[0].1.status, status, "{route:?}");
            let lines = status_menu_lines(
                status,
                tray_toggle_presentation(
                    &snapshot,
                    runtime::schedule_owned(&config.mode, config.schedule_enabled),
                ),
                &bundle,
            );
            assert_eq!(sink.calls[0].1.menu_text, lines.primary, "{route:?}");
            assert_eq!(sink.calls[0].1.hint_text, lines.hint, "{route:?}");
        }

        let mut supervisor = runtime::Supervisor::new();
        let mut backend = RecordingBackend::default();
        let mut sink = RecordingSink::default();
        let startup = handle_runtime_route(
            RuntimeRouteInput {
                route: TrayRoute::Startup,
                config: &config,
                clock: &clock,
                bundle: &bundle,
            },
            &mut supervisor,
            &mut backend,
            &mut sink,
        );
        assert!(startup.is_ok());
        let language = handle_runtime_route(
            RuntimeRouteInput {
                route: TrayRoute::LanguageChanged,
                config: &config,
                clock: &clock,
                bundle: &bundle,
            },
            &mut supervisor,
            &mut backend,
            &mut sink,
        );
        assert!(language.is_ok());
        assert_eq!(backend.start_calls, 0);
        assert_eq!(backend.stop_calls, 0);
        assert_eq!(sink.calls.len(), 2);
    }

    #[test]
    fn runtime_routes_rebuild_mode_text_from_config_and_language() {
        let clock = FixedClock(at(10));
        let config = AppConfig {
            mode: AppMode::WiFi,
            ..AppConfig::default()
        };
        for (route, locale, expected) in [
            (TrayRoute::Startup, "en", "Mode: WiFi"),
            (TrayRoute::Tick, "en", "Mode: WiFi"),
            (
                TrayRoute::ConfigChanged {
                    policy_changed: false,
                },
                "en",
                "Mode: WiFi",
            ),
            (TrayRoute::LanguageChanged, "es", "Modo: WiFi"),
        ] {
            let mut supervisor = runtime::Supervisor::new();
            let mut backend = RecordingBackend::default();
            let mut sink = RecordingSink::default();
            handle_runtime_route(
                RuntimeRouteInput {
                    route: TrayRoute::Startup,
                    config: &config,
                    clock: &clock,
                    bundle: &i18n::create_bundle("en"),
                },
                &mut supervisor,
                &mut backend,
                &mut sink,
            )
            .expect("startup publishes");
            sink.calls.clear();
            handle_runtime_route(
                RuntimeRouteInput {
                    route,
                    config: &config,
                    clock: &clock,
                    bundle: &i18n::create_bundle(locale),
                },
                &mut supervisor,
                &mut backend,
                &mut sink,
            )
            .expect("route publishes");
            assert_eq!(sink.calls[0].1.mode_text, expected, "{route:?}");
        }
    }

    #[test]
    fn language_change_without_a_snapshot_returns_an_error_without_backend_or_publication() {
        let clock = FixedClock(at(10));
        let bundle = i18n::create_bundle("en");
        let config = AppConfig::default();
        let mut supervisor = runtime::Supervisor::new();
        let mut backend = RecordingBackend::default();
        let mut sink = RecordingSink::default();
        let result = handle_runtime_route(
            RuntimeRouteInput {
                route: TrayRoute::LanguageChanged,
                config: &config,
                clock: &clock,
                bundle: &bundle,
            },
            &mut supervisor,
            &mut backend,
            &mut sink,
        );
        assert!(result.is_err());
        assert_eq!(backend.start_calls, 0);
        assert_eq!(backend.stop_calls, 0);
        assert!(sink.calls.is_empty());
    }

    #[test]
    fn wifi_routes_publish_only_active_or_inactive_states() {
        let clock = FixedClock(at(10));
        let bundle = i18n::create_bundle("en");
        let config = AppConfig {
            mode: AppMode::WiFi,
            schedule_enabled: true,
            ..AppConfig::default()
        };
        for (route, initially_active, expected, menu_text, hint_text) in [
            (
                TrayRoute::WifiChanged { active: true },
                false,
                runtime::TrayStatus::Active,
                "🟢 Active",
                "→ Inactive",
            ),
            (
                TrayRoute::WifiChanged { active: false },
                true,
                runtime::TrayStatus::Inactive,
                "⚪ Inactive",
                "→ Active",
            ),
        ] {
            let mut supervisor = runtime::Supervisor::new();
            let mut backend = RecordingBackend {
                active: initially_active,
                ..RecordingBackend::default()
            };
            let mut sink = RecordingSink::default();
            let _ = handle_runtime_route(
                RuntimeRouteInput {
                    route,
                    config: &config,
                    clock: &clock,
                    bundle: &bundle,
                },
                &mut supervisor,
                &mut backend,
                &mut sink,
            );
            assert_eq!(sink.calls.len(), 1);
            assert_eq!(sink.calls[0].1.status, expected);
            assert_eq!(sink.calls[0].1.menu_text, menu_text);
            assert_eq!(sink.calls[0].1.hint_text, hint_text);
        }
    }

    #[test]
    fn language_change_builds_a_fresh_presentation_from_the_replacement_bundle() {
        let clock = FixedClock(at(10));
        let state = snapshot(runtime::TrayStatus::Active);
        let english = build_tray_presentation_with_schedule(
            PresentationInput {
                snapshot: &state,
                mode: &AppMode::Manual,
                bundle: &i18n::create_bundle("en"),
                locale: "en",
                clock: &clock,
            },
            false,
        );
        let spanish = build_tray_presentation_with_schedule(
            PresentationInput {
                snapshot: &state,
                mode: &AppMode::Manual,
                bundle: &i18n::create_bundle("es"),
                locale: "es",
                clock: &clock,
            },
            false,
        );
        assert_eq!(english.menu_text, "🟢 Active");
        assert_eq!(english.hint_text, "→ Inactive");
        assert_eq!(spanish.menu_text, "🟢 Activo");
        assert_eq!(spanish.hint_text, "→ Inactivo");
        assert_ne!(english.menu_text, spanish.menu_text);
        assert_ne!(english.hint_text, spanish.hint_text);
        let lines = status_menu_lines(
            runtime::TrayStatus::Active,
            runtime::TrayStatus::Inactive,
            &i18n::create_bundle("es"),
        );
        assert_eq!(spanish.menu_text, lines.primary);
        assert_eq!(spanish.hint_text, lines.hint);
        let mut sink = RecordingSink::default();
        refresh_tray_status(
            TrayRefreshInput {
                route: TrayRoute::LanguageChanged,
                presentation: &spanish,
            },
            &mut sink,
        )
        .expect("recording sink accepts publication");
        assert_eq!(sink.calls, vec![(TrayRoute::LanguageChanged, spanish)]);
    }

    #[test]
    fn tray_presentations_localize_each_app_mode_without_emoji() {
        let clock = FixedClock(at(10));
        let state = snapshot(runtime::TrayStatus::Active);
        let cases = [
            ("en", AppMode::Manual, "Mode: Manual"),
            ("en", AppMode::AlwaysOn, "Mode: Always On"),
            ("en", AppMode::WiFi, "Mode: WiFi"),
            ("en", AppMode::Scheduled, "Mode: Manual"),
            ("es", AppMode::Manual, "Modo: Manual"),
            ("es", AppMode::AlwaysOn, "Modo: Siempre activo"),
            ("es", AppMode::WiFi, "Modo: WiFi"),
            ("es", AppMode::Scheduled, "Modo: Manual"),
            ("ja", AppMode::Manual, "モード: 手動"),
            ("ja", AppMode::AlwaysOn, "モード: 常時オン"),
            ("ja", AppMode::WiFi, "モード: WiFi"),
            ("ja", AppMode::Scheduled, "モード: 手動"),
        ];
        for (locale, mode, expected) in cases {
            let presentation = build_tray_presentation_with_schedule(
                PresentationInput {
                    snapshot: &state,
                    mode: &mode,
                    bundle: &i18n::create_bundle(locale),
                    locale,
                    clock: &clock,
                },
                false,
            );
            assert_eq!(presentation.mode_text, expected, "{locale} {mode:?}");
            if matches!(locale, "es" | "ja") {
                assert!(!presentation
                    .mode_text
                    .chars()
                    .any(|c| ('\u{1f300}'..='\u{1faff}').contains(&c)));
            }
        }
    }

    #[test]
    fn failed_backend_operations_publish_the_actual_inactive_state() {
        let clock = FixedClock(at(10));
        let bundle = i18n::create_bundle("en");
        let config = AppConfig {
            mode: AppMode::Manual,
            schedule_enabled: true,
            schedule_days: vec!["mon".to_owned()],
            ..AppConfig::default()
        };
        let mut supervisor = runtime::Supervisor::new();
        let mut backend = RecordingBackend {
            fail_start: true,
            ..RecordingBackend::default()
        };
        let mut sink = RecordingSink::default();
        assert!(handle_runtime_route(
            RuntimeRouteInput {
                route: TrayRoute::Startup,
                config: &config,
                clock: &clock,
                bundle: &bundle,
            },
            &mut supervisor,
            &mut backend,
            &mut sink,
        )
        .is_err());
        assert_eq!(sink.calls.len(), 1);
        assert_eq!(sink.calls[0].1.status, runtime::TrayStatus::Inactive);
        assert_eq!(sink.calls[0].1.menu_text, "⚪ Inactive");
        assert_eq!(sink.calls[0].1.hint_text, "→ Active");
    }

    #[test]
    fn checkbox_startup_matrix_uses_the_real_supervisor_and_truthful_publication() {
        let bundle = i18n::create_bundle("en");
        let cases = [
            (AppMode::Manual, false, 10, 0, runtime::TrayStatus::Inactive),
            (AppMode::Manual, false, 18, 0, runtime::TrayStatus::Inactive),
            (AppMode::Manual, true, 10, 1, runtime::TrayStatus::Active),
            (AppMode::Manual, true, 18, 0, runtime::TrayStatus::Waiting),
            (AppMode::AlwaysOn, false, 10, 1, runtime::TrayStatus::Active),
            (AppMode::AlwaysOn, false, 18, 1, runtime::TrayStatus::Active),
            (AppMode::AlwaysOn, true, 10, 1, runtime::TrayStatus::Active),
            (AppMode::AlwaysOn, true, 18, 0, runtime::TrayStatus::Waiting),
            (
                AppMode::Scheduled,
                false,
                10,
                0,
                runtime::TrayStatus::Inactive,
            ),
            (AppMode::Scheduled, true, 10, 1, runtime::TrayStatus::Active),
            (
                AppMode::Scheduled,
                true,
                18,
                0,
                runtime::TrayStatus::Waiting,
            ),
        ];

        for (mode, schedule_enabled, hour, expected_starts, expected_status) in cases {
            let config = AppConfig {
                mode,
                schedule_enabled,
                schedule_days: vec!["mon".to_owned()],
                ..AppConfig::default()
            };
            let clock = FixedClock(at(hour));
            let mut supervisor = runtime::Supervisor::new();
            let mut backend = RecordingBackend::default();
            let mut sink = RecordingSink::default();

            let snapshot = handle_runtime_route(
                RuntimeRouteInput {
                    route: TrayRoute::Startup,
                    config: &config,
                    clock: &clock,
                    bundle: &bundle,
                },
                &mut supervisor,
                &mut backend,
                &mut sink,
            )
            .expect("startup reconciliation succeeds");

            assert_eq!(
                backend.start_calls, expected_starts,
                "{config:?} at {hour}:00"
            );
            assert_eq!(backend.stop_calls, 0, "{config:?} at {hour}:00");
            assert_eq!(snapshot.status, expected_status, "{config:?} at {hour}:00");
            assert_eq!(sink.calls.len(), 1, "{config:?} at {hour}:00");
            assert_eq!(
                sink.calls[0].1.status, expected_status,
                "{config:?} at {hour}:00"
            );
        }
    }
}

#[cfg(test)]
mod initial_snapshot_tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::test_support::SetupClock;

    #[test]
    fn initial_snapshot_reports_the_inactive_pre_start_engine_in_every_mode() {
        for mode in [
            config::AppMode::Manual,
            config::AppMode::AlwaysOn,
            config::AppMode::WiFi,
            config::AppMode::Scheduled,
        ] {
            let config = AppConfig {
                mode: mode.clone(),
                ..AppConfig::default()
            };
            let snapshot = initial_runtime_snapshot(InitialSnapshotInput {
                config: &config,
                clock: &SetupClock,
            })
            .expect("a default schedule resolves");
            assert!(!snapshot.engine_active, "{mode:?} starts with no engine");
            assert_ne!(
                snapshot.status,
                runtime::TrayStatus::Active,
                "{mode:?} does not show a running engine before start"
            );
        }
    }
}

#[cfg(test)]
mod startup_presentation_tests {
    use super::*;
    use crate::config::{AppConfig, AppMode};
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
