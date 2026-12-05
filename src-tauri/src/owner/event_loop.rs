use super::time::{
    deadline_due, detect_time_change, MonotonicClock, SystemMonotonicClock, SystemTimeSource,
    TimeChangeInput, TimeSource,
};
use super::{ConfigOrigin, OwnerAlive, OwnerCommand, OwnerReply, Shared};
use crate::config::AppConfig;
use crate::i18n::create_bundle;
use crate::runtime::{
    effective_mode, runtime_policy, EngineBackend, Supervisor, SUPERVISOR_PERIOD,
};
use crate::schedule::Clock;
use crate::tray::presentation::{PresentationInput, TrayRoute};
use crate::tray::route::{
    handle_runtime_route, refresh_tray_status, RuntimeRouteInput, TrayRefreshInput, TraySink,
};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};

pub(super) fn owner_loop(
    receiver: mpsc::Receiver<OwnerCommand>,
    shared: std::sync::Weak<Shared>,
    config: AppConfig,
    clock: Arc<dyn Clock>,
    backend: Box<dyn EngineBackend>,
    sink: Box<dyn TraySink + Send>,
) -> Result<(), String> {
    owner_loop_with_time_source(
        receiver,
        shared,
        config,
        clock,
        backend,
        sink,
        &mut SystemTimeSource,
    )
}

pub(super) fn owner_loop_with_time_source(
    receiver: mpsc::Receiver<OwnerCommand>,
    shared: std::sync::Weak<Shared>,
    config: AppConfig,
    clock: Arc<dyn Clock>,
    backend: Box<dyn EngineBackend>,
    sink: Box<dyn TraySink + Send>,
    time_source: &mut dyn TimeSource,
) -> Result<(), String> {
    owner_loop_with_time_sources(
        receiver,
        shared,
        config,
        clock,
        backend,
        sink,
        time_source,
        &mut SystemMonotonicClock,
    )
}

/// Runs the owner loop with explicit wall and monotonic sources for deadline tests.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn owner_loop_with_time_sources(
    receiver: mpsc::Receiver<OwnerCommand>,
    shared: std::sync::Weak<Shared>,
    mut config: AppConfig,
    clock: Arc<dyn Clock>,
    mut backend: Box<dyn EngineBackend>,
    mut sink: Box<dyn TraySink + Send>,
    time_source: &mut dyn TimeSource,
    monotonic_clock: &mut dyn MonotonicClock,
) -> Result<(), String> {
    let _alive = OwnerAlive(shared.clone());
    let mut supervisor = Supervisor::new();
    let mut next_tick = monotonic_clock.now() + SUPERVISOR_PERIOD;
    let startup = route_reply(
        TrayRoute::Startup,
        &config,
        &clock,
        &mut supervisor,
        backend.as_mut(),
        sink.as_mut(),
    );
    report_unreplied_error(sink.as_mut(), &startup);
    let mut last_ssid = None;
    let mut configuration_fault = false;
    let mut last_automatic_error = None;
    let mut before_wait = time_source.sample(clock.as_ref());
    let mut last_observed_offset = before_wait.offset_seconds;
    let mut pending_resume = false;
    loop {
        let now = monotonic_clock.now();
        let closing = shared
            .upgrade()
            .is_none_or(|state| state.closing.load(Ordering::Acquire));
        if deadline_due(now, next_tick) && !closing {
            let after_wait = time_source.sample(clock.as_ref());
            last_observed_offset = after_wait.offset_seconds;
            let route = if pending_resume
                || detect_time_change(TimeChangeInput {
                    previous: &before_wait,
                    current: &after_wait,
                }) {
                TrayRoute::Resume
            } else {
                TrayRoute::Tick
            };
            let result = if configuration_fault {
                observe_configuration_fault(
                    &config,
                    &clock,
                    &mut supervisor,
                    backend.as_ref(),
                    sink.as_mut(),
                )
            } else {
                route_reply(
                    route,
                    &config,
                    &clock,
                    &mut supervisor,
                    backend.as_mut(),
                    sink.as_mut(),
                )
            };
            report_automatic_error(sink.as_mut(), &mut last_automatic_error, &result);
            pending_resume = false;
            next_tick = monotonic_clock.now() + SUPERVISOR_PERIOD;
            before_wait = time_source.sample(clock.as_ref());
            pending_resume |= last_observed_offset != before_wait.offset_seconds;
            last_observed_offset = before_wait.offset_seconds;
            continue;
        }
        let wait = next_tick.saturating_duration_since(now);
        match receiver.recv_timeout(wait) {
            Ok(command) => {
                let after_wait = time_source.sample(clock.as_ref());
                let closing = shared
                    .upgrade()
                    .is_none_or(|state| state.closing.load(Ordering::Acquire));
                let offset_changed = last_observed_offset != after_wait.offset_seconds;
                last_observed_offset = after_wait.offset_seconds;
                if !closing
                    && !offset_changed
                    && (pending_resume
                        || detect_time_change(TimeChangeInput {
                            previous: &before_wait,
                            current: &after_wait,
                        }))
                {
                    let result = if configuration_fault {
                        observe_configuration_fault(
                            &config,
                            &clock,
                            &mut supervisor,
                            backend.as_ref(),
                            sink.as_mut(),
                        )
                    } else {
                        route_reply(
                            TrayRoute::Resume,
                            &config,
                            &clock,
                            &mut supervisor,
                            backend.as_mut(),
                            sink.as_mut(),
                        )
                    };
                    report_automatic_error(sink.as_mut(), &mut last_automatic_error, &result);
                    pending_resume = false;
                }
                match command {
                    OwnerCommand::Query { reply } => {
                        let _ = reply.send(OwnerReply {
                            snapshot: supervisor.snapshot().cloned(),
                            error: None,
                            terminating: false,
                        });
                    }
                    OwnerCommand::Route { route, reply } => {
                        if closing && route != TrayRoute::Quit {
                            send_reply(
                                reply,
                                OwnerReply {
                                    snapshot: supervisor.snapshot().cloned(),
                                    error: Some("runtime is shutting down".to_owned()),
                                    terminating: false,
                                },
                            );
                            continue;
                        }
                        let fault_blocks_route = configuration_fault
                            && route != TrayRoute::Quit
                            && !(matches!(
                                route,
                                TrayRoute::TrayToggle | TrayRoute::Hotkey | TrayRoute::IpcToggle
                            ) && backend.is_active());
                        let result = if fault_blocks_route {
                            let mut observed = observe_configuration_fault(
                                &config,
                                &clock,
                                &mut supervisor,
                                backend.as_ref(),
                                sink.as_mut(),
                            );
                            if matches!(
                                route,
                                TrayRoute::TrayToggle | TrayRoute::Hotkey | TrayRoute::IpcToggle
                            ) {
                                observed.error = Some(
                                    "configuration fault blocks starting a new backend lease"
                                        .to_owned(),
                                );
                            }
                            observed
                        } else {
                            route_reply(
                                route,
                                &config,
                                &clock,
                                &mut supervisor,
                                backend.as_mut(),
                                sink.as_mut(),
                            )
                        };
                        let result = if route == TrayRoute::Quit && !backend.is_active() {
                            match backend.stop() {
                                Ok(()) => result,
                                Err(error) => OwnerReply {
                                    snapshot: result.snapshot,
                                    error: Some(error),
                                    terminating: false,
                                },
                            }
                        } else {
                            result
                        };
                        let terminating = route == TrayRoute::Quit && !backend.is_active();
                        if terminating {
                            report_unreplied_error(sink.as_mut(), &result);
                        }
                        let no_reply = reply.is_none();
                        if no_reply {
                            report_unreplied_error(sink.as_mut(), &result);
                        }
                        send_reply(
                            reply,
                            OwnerReply {
                                terminating,
                                ..result
                            },
                        );
                        if terminating {
                            return Ok(());
                        }
                    }
                    OwnerCommand::Config {
                        origin,
                        config: candidate,
                        reply,
                    } => {
                        if closing {
                            let _ = reply.send(OwnerReply {
                                snapshot: supervisor.snapshot().cloned(),
                                error: Some(
                                    "configuration saved, runtime is shutting down".to_owned(),
                                ),
                                terminating: false,
                            });
                            continue;
                        }
                        let previous_policy = runtime_policy(&config)?;
                        let candidate_policy = runtime_policy(&candidate)?;
                        let policy_changed = previous_policy != candidate_policy;
                        let networks_changed = config.wifi.networks != candidate.wifi.networks;
                        let entered_wifi = effective_mode(&config.mode)
                            != crate::config::AppMode::WiFi
                            && effective_mode(&candidate.mode) == crate::config::AppMode::WiFi;
                        let left_wifi = effective_mode(&config.mode)
                            == crate::config::AppMode::WiFi
                            && effective_mode(&candidate.mode) != crate::config::AppMode::WiFi;
                        if entered_wifi {
                            supervisor.reset_wifi_activation();
                            last_ssid = None;
                        }
                        if left_wifi {
                            last_ssid = None;
                        }
                        match backend.update_config(candidate.clone()) {
                            Ok(()) => {
                                let recovering = configuration_fault;
                                config = candidate;
                                configuration_fault = false;
                                let route = if recovering {
                                    TrayRoute::Startup
                                } else {
                                    match origin {
                                        ConfigOrigin::Profile => {
                                            TrayRoute::ProfileLoaded { policy_changed }
                                        }
                                        ConfigOrigin::Language => TrayRoute::LanguageChanged,
                                        _ => TrayRoute::ConfigChanged { policy_changed },
                                    }
                                };
                                let mut result = route_reply(
                                    route,
                                    &config,
                                    &clock,
                                    &mut supervisor,
                                    backend.as_mut(),
                                    sink.as_mut(),
                                );
                                if effective_mode(&config.mode) == crate::config::AppMode::WiFi
                                    && !entered_wifi
                                    && networks_changed
                                {
                                    let active = last_ssid.as_ref().is_some_and(|ssid| {
                                        config.wifi.networks.iter().any(|network| network == ssid)
                                    });
                                    result = route_reply(
                                        TrayRoute::WifiChanged { active },
                                        &config,
                                        &clock,
                                        &mut supervisor,
                                        backend.as_mut(),
                                        sink.as_mut(),
                                    );
                                }
                                let _ = reply.send(result);
                            }
                            Err(error) => {
                                configuration_fault = true;
                                let stop = backend.stop();
                                let message = match stop {
                                    Ok(()) => format!("configuration update failed: {error}"),
                                    Err(stop_error) => {
                                        format!("configuration update failed: {error}; cleanup failed: {stop_error}")
                                    }
                                };
                                let observed = observe_configuration_fault(
                                    &config,
                                    &clock,
                                    &mut supervisor,
                                    backend.as_ref(),
                                    sink.as_mut(),
                                );
                                let error = match observed.error {
                                    Some(observation_error) => {
                                        format!("{message}; {observation_error}")
                                    }
                                    None => message,
                                };
                                let _ = reply.send(OwnerReply {
                                    snapshot: observed.snapshot,
                                    error: Some(error),
                                    terminating: false,
                                });
                            }
                        }
                    }
                    OwnerCommand::Wifi { observation, reply } => {
                        if closing {
                            send_reply(
                                reply,
                                OwnerReply {
                                    snapshot: supervisor.snapshot().cloned(),
                                    error: Some("runtime is shutting down".to_owned()),
                                    terminating: false,
                                },
                            );
                            continue;
                        }
                        last_ssid = observation.ssid;
                        let active = last_ssid.as_ref().is_some_and(|ssid| {
                            config.wifi.networks.iter().any(|network| network == ssid)
                        });
                        let result = if configuration_fault {
                            observe_configuration_fault(
                                &config,
                                &clock,
                                &mut supervisor,
                                backend.as_ref(),
                                sink.as_mut(),
                            )
                        } else {
                            route_reply(
                                TrayRoute::WifiChanged { active },
                                &config,
                                &clock,
                                &mut supervisor,
                                backend.as_mut(),
                                sink.as_mut(),
                            )
                        };
                        let no_reply = reply.is_none();
                        if no_reply {
                            report_unreplied_error(sink.as_mut(), &result);
                        }
                        send_reply(reply, result);
                    }
                }
                if !closing && offset_changed {
                    let result = if configuration_fault {
                        observe_configuration_fault(
                            &config,
                            &clock,
                            &mut supervisor,
                            backend.as_ref(),
                            sink.as_mut(),
                        )
                    } else {
                        route_reply(
                            TrayRoute::Resume,
                            &config,
                            &clock,
                            &mut supervisor,
                            backend.as_mut(),
                            sink.as_mut(),
                        )
                    };
                    report_automatic_error(sink.as_mut(), &mut last_automatic_error, &result);
                    pending_resume = false;
                }
                before_wait = time_source.sample(clock.as_ref());
                pending_resume |= last_observed_offset != before_wait.offset_seconds;
                last_observed_offset = before_wait.offset_seconds;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let after_wait = time_source.sample(clock.as_ref());
                last_observed_offset = after_wait.offset_seconds;
                let closing = shared
                    .upgrade()
                    .is_none_or(|state| state.closing.load(Ordering::Acquire));
                if !closing {
                    let route = if pending_resume
                        || detect_time_change(TimeChangeInput {
                            previous: &before_wait,
                            current: &after_wait,
                        }) {
                        TrayRoute::Resume
                    } else {
                        TrayRoute::Tick
                    };
                    let result = if configuration_fault {
                        observe_configuration_fault(
                            &config,
                            &clock,
                            &mut supervisor,
                            backend.as_ref(),
                            sink.as_mut(),
                        )
                    } else {
                        route_reply(
                            route,
                            &config,
                            &clock,
                            &mut supervisor,
                            backend.as_mut(),
                            sink.as_mut(),
                        )
                    };
                    report_automatic_error(sink.as_mut(), &mut last_automatic_error, &result);
                    pending_resume = false;
                }
                next_tick = monotonic_clock.now() + SUPERVISOR_PERIOD;
                before_wait = time_source.sample(clock.as_ref());
                pending_resume |= last_observed_offset != before_wait.offset_seconds;
                last_observed_offset = before_wait.offset_seconds;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let reply = route_reply(
                    TrayRoute::Quit,
                    &config,
                    &clock,
                    &mut supervisor,
                    backend.as_mut(),
                    sink.as_mut(),
                );
                return reply.error.map_or(Ok(()), Err);
            }
        }
    }
}

pub(super) fn route_reply(
    route: TrayRoute,
    config: &AppConfig,
    clock: &Arc<dyn Clock>,
    supervisor: &mut Supervisor,
    backend: &mut dyn EngineBackend,
    sink: &mut dyn TraySink,
) -> OwnerReply {
    match handle_runtime_route(
        RuntimeRouteInput {
            route,
            config,
            clock: clock.as_ref(),
            bundle: &create_bundle(&config.language),
        },
        supervisor,
        backend,
        sink,
    ) {
        Ok(snapshot) => OwnerReply {
            snapshot: Some(snapshot),
            error: None,
            terminating: false,
        },
        Err(error) => OwnerReply {
            snapshot: supervisor.snapshot().cloned(),
            error: Some(error),
            terminating: false,
        },
    }
}

pub(super) fn observe_configuration_fault(
    config: &AppConfig,
    clock: &Arc<dyn Clock>,
    supervisor: &mut Supervisor,
    backend: &dyn EngineBackend,
    sink: &mut dyn TraySink,
) -> OwnerReply {
    if let Err(error) = supervisor.observe(
        crate::runtime::ReconcileInput {
            config,
            clock: clock.as_ref(),
            event: crate::runtime::LifecycleEvent::Tick,
        },
        backend,
    ) {
        return OwnerReply {
            snapshot: None,
            error: Some(format!("configuration fault observation failed: {error}")),
            terminating: false,
        };
    }
    let snapshot = supervisor.snapshot().cloned();
    let error = snapshot.as_ref().and_then(|snapshot| {
        let bundle = create_bundle(&config.language);
        let presentation = crate::tray::presentation::build_tray_presentation_with_schedule(
            PresentationInput {
                snapshot,
                mode: &config.mode,
                bundle: &bundle,
                locale: &config.language,
                clock: clock.as_ref(),
            },
            crate::runtime::schedule_owned(&config.mode, config.schedule_enabled),
        );
        refresh_tray_status(
            TrayRefreshInput {
                route: TrayRoute::LanguageChanged,
                presentation: &presentation,
            },
            sink,
        )
        .err()
    });
    OwnerReply {
        snapshot,
        error,
        terminating: false,
    }
}

fn send_reply(reply: Option<mpsc::Sender<OwnerReply>>, value: OwnerReply) {
    if let Some(reply) = reply {
        let _ = reply.send(value);
    }
}

fn report_unreplied_error(sink: &mut dyn TraySink, reply: &OwnerReply) {
    if let Some(error) = &reply.error {
        sink.report_error(error);
    }
}

fn report_automatic_error(
    sink: &mut dyn TraySink,
    last_error: &mut Option<String>,
    reply: &OwnerReply,
) {
    match &reply.error {
        Some(error) if last_error.as_deref() != Some(error) => {
            sink.report_error(error);
            *last_error = Some(error.clone());
        }
        Some(_) => {}
        None => *last_error = None,
    }
}
