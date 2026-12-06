/*
 * @spec-handoff
 * @interface publish_observation(
 *   state: &mut EventState, observed: Option<String>, emit: FnMut(Option<&str>)
 * )
 * @behavior
 *   - Initial and handler paths detect once, emit that observation, then cache it.
 *   - A periodic pass detects once and emits only when the observation differs from the cache.
 *   - After every emission, the cache equals the most recently emitted observation.
 * @edge-cases
 *   - A transient None must emit None rather than a second read's stale SSID.
 * @see try_event_driven_loop
 */
use super::*;

#[test]
fn event_initial_probe_emits_and_caches_its_single_observation() {
    let mut state = EventState {
        last: Some("stale".to_string()),
    };
    let mut observations = [None].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    let observed = {
        calls += 1;
        observations.next().flatten().map(str::to_owned)
    };
    publish_observation(&mut state, observed, |ssid| {
        emitted.push(ssid.map(str::to_owned))
    });

    assert_eq!(calls, 1, "the initial probe must detect once");
    assert_eq!(emitted, vec![None]);
    assert_eq!(state.last, None);
}

#[test]
fn event_periodic_stale_active_reproduction_repairs_every_changed_observation() {
    let mut state = EventState {
        last: Some("OfficeWiFi".to_string()),
    };
    let mut observations = [None, Some("OfficeWiFi"), None, None].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    for _ in 0..3 {
        periodic_pass(
            &mut state,
            || {
                calls += 1;
                observations.next().flatten().map(str::to_owned)
            },
            |ssid| emitted.push(ssid.map(str::to_owned)),
        );
    }

    assert_eq!(calls, 3, "each periodic pass must detect once");
    assert_eq!(emitted, vec![None, Some("OfficeWiFi".to_string()), None]);
    assert_eq!(state.last, None);
}

#[test]
fn event_periodic_pass_skips_repeated_unchanged_observations() {
    let mut state = EventState {
        last: Some("OfficeWiFi".to_string()),
    };
    let mut observations = [Some("OfficeWiFi"), Some("OfficeWiFi"), None].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    for _ in 0..3 {
        periodic_pass(
            &mut state,
            || {
                calls += 1;
                observations.next().flatten().map(str::to_owned)
            },
            |ssid| emitted.push(ssid.map(str::to_owned)),
        );
    }

    assert_eq!(calls, 3, "each periodic pass must detect once");
    assert_eq!(emitted, vec![None]);
    assert_eq!(state.last, None);
}

#[test]
fn event_publish_observation_emits_equal_initial_and_handler_observations() {
    let mut initial_state = EventState { last: None };
    let mut initial_emitted = Vec::new();
    let mut initial_calls = 0;
    let initial_observed = {
        initial_calls += 1;
        None
    };

    publish_observation(&mut initial_state, initial_observed, |ssid| {
        initial_emitted.push(ssid.map(str::to_owned))
    });

    assert_eq!(initial_calls, 1, "the initial probe must detect once");
    assert_eq!(initial_emitted, vec![None]);
    assert_eq!(initial_state.last, None);

    // A handler signal means upstream state changed, so it publishes even when cache matches.
    let mut handler_state = EventState {
        last: Some("HomeWiFi".to_string()),
    };
    let mut handler_emitted = Vec::new();
    publish_observation(&mut handler_state, Some("HomeWiFi".to_string()), |ssid| {
        handler_emitted.push(ssid.map(str::to_owned))
    });

    assert_eq!(handler_emitted, vec![Some("HomeWiFi".to_string())]);
    assert_eq!(handler_state.last.as_deref(), Some("HomeWiFi"));
}

#[test]
fn event_handler_updates_the_cache_before_periodic_reconciliation() {
    let mut state = EventState { last: None };
    let mut observations = [Some("HomeWiFi"), Some("HomeWiFi"), None].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    let observed = {
        calls += 1;
        observations.next().flatten().map(str::to_owned)
    };
    publish_observation(&mut state, observed, |ssid| {
        emitted.push(ssid.map(str::to_owned))
    });
    assert_eq!(state.last.as_deref(), Some("HomeWiFi"));
    for _ in 0..2 {
        periodic_pass(
            &mut state,
            || {
                calls += 1;
                observations.next().flatten().map(str::to_owned)
            },
            |ssid| emitted.push(ssid.map(str::to_owned)),
        );
    }

    assert_eq!(calls, 3, "handler and periodic paths must each detect once");
    assert_eq!(emitted, vec![Some("HomeWiFi".to_string()), None]);
    assert_eq!(state.last, None);
}

#[test]
fn polling_fallback_reconciles_the_first_observation_then_only_changes() {
    assert!(polling_observation_should_emit(None, None, true));
    assert!(!polling_observation_should_emit(None, None, false));
    assert!(polling_observation_should_emit(
        Some("OfficeWiFi"),
        None,
        false
    ));
    assert!(polling_observation_should_emit(
        None,
        Some("OfficeWiFi"),
        false
    ));
    assert!(polling_observation_should_emit(
        Some("OfficeWiFi"),
        Some("OfficeWiFi"),
        true,
    ));
    assert!(!polling_observation_should_emit(
        Some("OfficeWiFi"),
        Some("OfficeWiFi"),
        false,
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn polling_pass_emits_and_caches_the_same_single_observation() {
    let mut state = PollingState {
        last: None,
        reconcile_first: true,
    };
    let mut observations = [None, Some("OfficeWiFi")].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    polling_pass(
        &mut state,
        || {
            calls += 1;
            observations.next().flatten().map(str::to_owned)
        },
        |ssid| emitted.push(ssid.map(str::to_owned)),
    );

    assert_eq!(calls, 1, "one pass must detect once");
    assert_eq!(emitted, vec![None]);
    assert_eq!(emitted.last().unwrap().as_deref(), state.last.as_deref());
}

#[cfg(target_os = "linux")]
#[test]
fn polling_pass_reconciles_transient_ssid_without_stale_cached_state() {
    let mut state = PollingState {
        last: None,
        reconcile_first: true,
    };
    let mut observations = [None, Some("OfficeWiFi"), None, None].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    for _ in 0..4 {
        polling_pass(
            &mut state,
            || {
                calls += 1;
                observations.next().flatten().map(str::to_owned)
            },
            |ssid| emitted.push(ssid.map(str::to_owned)),
        );
    }

    assert_eq!(calls, 4, "every pass must use one detection");
    assert_eq!(emitted, vec![None, Some("OfficeWiFi".to_string()), None]);
    assert_eq!(state.last, None);
}

#[cfg(target_os = "linux")]
#[test]
fn polling_pass_skips_unchanged_none_on_normal_start() {
    let mut state = PollingState {
        last: None,
        reconcile_first: false,
    };
    let mut observations = [None, None, None].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    for _ in 0..3 {
        polling_pass(
            &mut state,
            || {
                calls += 1;
                observations.next().flatten().map(str::to_owned)
            },
            |ssid| emitted.push(ssid.map(str::to_owned)),
        );
    }

    assert_eq!(calls, 3);
    assert!(emitted.is_empty());
    assert_eq!(state.last, None);
}

#[cfg(target_os = "linux")]
#[test]
fn polling_pass_does_not_reemit_an_unchanged_ssid_after_reconciliation() {
    let mut state = PollingState {
        last: None,
        reconcile_first: true,
    };
    let mut observations = [Some("OfficeWiFi"), Some("OfficeWiFi"), Some("OfficeWiFi")].into_iter();
    let mut emitted = Vec::new();
    let mut calls = 0;

    for _ in 0..2 {
        polling_pass(
            &mut state,
            || {
                calls += 1;
                observations.next().flatten().map(str::to_owned)
            },
            |ssid| emitted.push(ssid.map(str::to_owned)),
        );
    }

    assert_eq!(calls, 2, "every pass must use one detection");
    assert_eq!(emitted, vec![Some("OfficeWiFi".to_string())]);
    assert_eq!(state.last.as_deref(), Some("OfficeWiFi"));
}
