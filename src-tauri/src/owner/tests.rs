use super::event_loop::{
    observe_configuration_fault, owner_loop_with_time_source, owner_loop_with_time_sources,
    route_reply,
};
use super::handle::persist_config_with;
use super::time::{
    deadline_due, detect_time_change, MonotonicClock, TimeChangeInput, TimeSample, TimeSource,
};
use super::*;
use crate::config::AppMode;
use crate::i18n::create_bundle;
use crate::runtime::{Supervisor, SUPERVISOR_PERIOD};
use crate::schedule::LocalResult;
use jiff::civil::{date, DateTime};
use jiff::tz::TimeZone;
use jiff::Timestamp;
use jiff::{SignedDuration, ZonedDateTime};
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

const TEST_EVENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Configuration transaction pieces can be supplied independently for failure tests.
struct OwnerShared {
    config: Arc<Mutex<AppConfig>>,
    bundle: Arc<Mutex<Bundle>>,
    mutations: Mutex<()>,
}

impl OwnerShared {
    fn new(
        config: Arc<Mutex<AppConfig>>,
        bundle: Arc<Mutex<Bundle>>,
        mutations: Mutex<()>,
    ) -> Self {
        Self {
            config,
            bundle,
            mutations,
        }
    }
}

/// A test can drop this receiver after persistence to simulate owner disconnection.
struct ConfigTransactionReceiver(mpsc::Receiver<OwnerCommand>);

impl ConfigTransactionReceiver {
    fn disconnect(self) {
        drop(self.0);
    }
}

impl RuntimeHandle {
    /// Builds a transaction-only handle without starting an owner thread.
    fn for_config_transaction(transaction: OwnerShared) -> (Self, ConfigTransactionReceiver) {
        let (sender, receiver) = mpsc::channel();
        let shared = Shared {
            sender,
            config: transaction.config,
            bundle: transaction.bundle,
            mutations: transaction.mutations,
            owner: Mutex::new(None),
            shutdown: Mutex::new(()),
            closing: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            exit_ready: AtomicBool::new(false),
            exit_coordinator_running: AtomicBool::new(false),
        };
        (
            Self {
                shared: Arc::new(shared),
            },
            ConfigTransactionReceiver(receiver),
        )
    }
}

fn as_utc(local: DateTime) -> Timestamp {
    TimeZone::UTC
        .to_timestamp(local)
        .expect("UTC has no ambiguous local times")
}

fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
    as_utc(date(year, month, day).at(hour, minute, 0, 0))
}

#[derive(Clone)]
struct FixedClock(Timestamp);

impl Clock for FixedClock {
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

#[test]
fn detects_a_backward_wall_clock_jump_without_a_long_monotonic_wait() {
    let monotonic = Instant::now();
    let previous = TimeSample {
        wall: utc(2026, 3, 2, 8, 0),
        monotonic,
        offset_seconds: 0,
    };
    let current = TimeSample {
        wall: previous.wall - SignedDuration::from_secs(5),
        monotonic: monotonic + Duration::from_millis(250),
        offset_seconds: 0,
    };

    assert!(detect_time_change(TimeChangeInput {
        previous: &previous,
        current: &current,
    }));
}

#[test]
fn detects_forward_offset_and_long_wait_discontinuities_but_not_a_short_steady_wait() {
    let monotonic = Instant::now();
    let previous = TimeSample {
        wall: utc(2026, 3, 2, 8, 0),
        monotonic,
        offset_seconds: 0,
    };
    let sample = |wall, elapsed, offset_seconds| TimeSample {
        wall,
        monotonic: monotonic + elapsed,
        offset_seconds,
    };

    let forward = sample(
        previous.wall + SignedDuration::from_secs(5),
        Duration::from_millis(250),
        0,
    );
    assert!(detect_time_change(TimeChangeInput {
        previous: &previous,
        current: &forward,
    }));
    let offset = sample(
        previous.wall + SignedDuration::from_millis(250),
        Duration::from_millis(250),
        3600,
    );
    assert!(detect_time_change(TimeChangeInput {
        previous: &previous,
        current: &offset,
    }));
    let long_wait = sample(
        previous.wall + SignedDuration::from_secs(2),
        Duration::from_secs(2),
        0,
    );
    assert!(detect_time_change(TimeChangeInput {
        previous: &previous,
        current: &long_wait,
    }));
    let steady = sample(
        previous.wall + SignedDuration::from_millis(250),
        Duration::from_millis(250),
        0,
    );
    assert!(!detect_time_change(TimeChangeInput {
        previous: &previous,
        current: &steady,
    }));
}

#[test]
fn deadline_due_is_inclusive_and_persistence_failure_is_returned() {
    let now = Instant::now();
    assert!(!deadline_due(now, now + Duration::from_millis(1)));
    assert!(deadline_due(now, now));
    assert!(deadline_due(now + Duration::from_millis(1), now));

    assert_eq!(
        persist_config_with(&AppConfig::default(), |_| Err("save failed".to_owned())),
        Err("save failed".to_owned())
    );
}

#[derive(Default)]
struct RecordingSink {
    frames: Arc<Mutex<Vec<(TrayRoute, crate::tray::presentation::TrayPresentation)>>>,
    errors: Arc<Mutex<Vec<String>>>,
}

impl TraySink for RecordingSink {
    fn publish(
        &mut self,
        route: TrayRoute,
        presentation: &crate::tray::presentation::TrayPresentation,
    ) -> Result<(), String> {
        self.frames
            .lock()
            .expect("test sink lock")
            .push((route, presentation.clone()));
        Ok(())
    }

    fn report_error(&mut self, error: &str) {
        self.errors
            .lock()
            .expect("test sink error lock")
            .push(error.to_owned());
    }
}

struct ScriptedTimeSource {
    samples: VecDeque<TimeSample>,
}

impl TimeSource for ScriptedTimeSource {
    fn sample(&mut self, _: &dyn Clock) -> TimeSample {
        self.samples
            .pop_front()
            .expect("owner loop must not sample beyond the test script")
    }
}

struct ScriptedMonotonicClock {
    instants: VecDeque<Instant>,
}

impl MonotonicClock for ScriptedMonotonicClock {
    fn now(&mut self) -> Instant {
        self.instants
            .pop_front()
            .expect("owner loop must not read beyond the monotonic clock script")
    }
}

struct RouteSink {
    routes: mpsc::Sender<TrayRoute>,
    errors: Arc<Mutex<Vec<String>>>,
    tick_results: Arc<Mutex<VecDeque<Result<(), String>>>>,
}

impl TraySink for RouteSink {
    fn publish(
        &mut self,
        route: TrayRoute,
        _: &crate::tray::presentation::TrayPresentation,
    ) -> Result<(), String> {
        self.routes
            .send(route)
            .map_err(|_| "test route observer disconnected".to_owned())?;
        if route == TrayRoute::Tick {
            self.tick_results
                .lock()
                .expect("test tick result lock")
                .pop_front()
                .unwrap_or(Ok(()))
        } else {
            Ok(())
        }
    }

    fn report_error(&mut self, error: &str) {
        self.errors
            .lock()
            .expect("test sink error lock")
            .push(error.to_owned());
    }
}

fn steady_time_samples(count: usize) -> VecDeque<TimeSample> {
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    (0..count)
        .map(|index| TimeSample {
            wall: wall + SignedDuration::from_millis((index * 250) as i64),
            monotonic: base + Duration::from_millis((index * 250) as u64),
            offset_seconds: 0,
        })
        .collect()
}

fn scheduled_active_config() -> AppConfig {
    AppConfig {
        schedule_enabled: true,
        schedule_start_hour: 7,
        schedule_end_hour: 9,
        schedule_days: vec!["mon".to_owned()],
        ..AppConfig::default()
    }
}

fn owner_loop_shared(sender: mpsc::Sender<OwnerCommand>) -> Arc<Shared> {
    Arc::new(Shared {
        sender,
        config: Arc::new(Mutex::new(AppConfig::default())),
        bundle: Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        mutations: Mutex::new(()),
        owner: Mutex::new(None),
        shutdown: Mutex::new(()),
        closing: AtomicBool::new(false),
        alive: AtomicBool::new(true),
        exit_ready: AtomicBool::new(false),
        exit_coordinator_running: AtomicBool::new(false),
    })
}

fn stop_owner_loop(
    sender: &mpsc::Sender<OwnerCommand>,
    owner: thread::JoinHandle<Result<(), String>>,
) {
    let (reply, receiver) = mpsc::channel();
    sender
        .send(OwnerCommand::Route {
            route: TrayRoute::Quit,
            reply: Some(reply),
        })
        .expect("Quit reaches the owner loop");
    assert!(
        receiver
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("Quit reply arrives")
            .terminating,
        "Quit must terminate the direct owner loop"
    );
    owner
        .join()
        .expect("owner loop thread joins")
        .expect("owner loop exits cleanly");
}

struct FailingSink;

impl TraySink for FailingSink {
    fn publish(
        &mut self,
        _: TrayRoute,
        _: &crate::tray::presentation::TrayPresentation,
    ) -> Result<(), String> {
        Err("tray enqueue failed".to_owned())
    }
}

fn owner_start(calls: Arc<Mutex<Vec<&'static str>>>) -> OwnerStart {
    owner_start_with_config(AppConfig::default(), calls)
}

fn owner_start_with_config(
    captured_config: AppConfig,
    calls: Arc<Mutex<Vec<&'static str>>>,
) -> OwnerStart {
    let now = utc(2026, 3, 2, 8, 0);
    OwnerStart {
        config: Arc::new(Mutex::new(captured_config)),
        bundle: Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        clock: Arc::new(FixedClock(now)),
        backend_factory: Box::new(move |_, _| {
            Box::new(SharedRecordingBackend {
                calls,
                active: Arc::new(Mutex::new(false)),
            }) as Box<dyn EngineBackend>
        }),
        sink: Box::new(RecordingSink::default()),
    }
}

fn wifi_config(networks: &[&str]) -> AppConfig {
    AppConfig {
        mode: crate::config::AppMode::WiFi,
        wifi: crate::config::WifiConfig {
            enabled: true,
            networks: networks
                .iter()
                .map(|network| (*network).to_owned())
                .collect(),
        },
        ..AppConfig::default()
    }
}

fn send_owner_config(handle: &RuntimeHandle, config: AppConfig) -> OwnerReply {
    let (reply, receiver) = mpsc::channel();
    handle
        .shared
        .sender
        .send(OwnerCommand::Config {
            origin: ConfigOrigin::Settings,
            config,
            reply,
        })
        .expect("ordered config command sends");
    receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("ordered config command replies")
}

fn send_owner_route(handle: &RuntimeHandle, route: TrayRoute) -> OwnerReply {
    let (reply, receiver) = mpsc::channel();
    handle
        .shared
        .sender
        .send(OwnerCommand::Route {
            route,
            reply: Some(reply),
        })
        .expect("ordered route command sends");
    receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("ordered route command replies")
}

struct SharedRecordingBackend {
    calls: Arc<Mutex<Vec<&'static str>>>,
    active: Arc<Mutex<bool>>,
}

impl EngineBackend for SharedRecordingBackend {
    fn start(&mut self) -> Result<(), String> {
        self.calls.lock().expect("backend log lock").push("start");
        *self.active.lock().expect("backend activity lock") = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.calls.lock().expect("backend log lock").push("stop");
        *self.active.lock().expect("backend activity lock") = false;
        Ok(())
    }

    fn is_active(&self) -> bool {
        *self.active.lock().expect("backend activity lock")
    }

    fn set_jiggle_policy(&mut self, _: crate::runtime::JigglePolicy) {
        self.calls.lock().expect("backend log lock").push("policy");
    }
}

#[test]
fn configuration_fault_uses_schedule_ownership_for_wifi_and_manual_menu_targets() {
    let clock: Arc<dyn Clock> = Arc::new(FixedClock(utc(2026, 3, 2, 8, 0)));
    for (mode, expected) in [
        (
            crate::config::AppMode::WiFi,
            crate::runtime::TrayStatus::Inactive,
        ),
        (
            crate::config::AppMode::Manual,
            crate::runtime::TrayStatus::Paused,
        ),
    ] {
        let config = AppConfig {
            mode: mode.clone(),
            schedule_enabled: true,
            schedule_start_hour: 7,
            schedule_end_hour: 9,
            schedule_days: vec!["mon".to_owned()],
            ..AppConfig::default()
        };
        let mut supervisor = Supervisor::new();
        let active = Arc::new(Mutex::new(true));
        let backend = SharedRecordingBackend {
            calls: Arc::new(Mutex::new(Vec::new())),
            active,
        };
        let mut sink = RecordingSink::default();
        let reply =
            observe_configuration_fault(&config, &clock, &mut supervisor, &backend, &mut sink);
        assert!(reply.error.is_none());
        let frames = sink.frames.lock().expect("test sink lock");
        assert_eq!(frames.len(), 1);
        let lines = crate::tray::presentation::status_menu_lines(
            crate::runtime::TrayStatus::Active,
            expected,
            &create_bundle("en"),
        );
        assert_eq!(frames[0].1.menu_text, lines.primary);
        assert_eq!(frames[0].1.hint_text, lines.hint);
        let mode_text = match mode {
            AppMode::WiFi => "Mode: WiFi",
            AppMode::Manual | AppMode::Scheduled => "Mode: Manual",
            AppMode::AlwaysOn => "Mode: Always On",
        };
        assert_eq!(frames[0].1.mode_text, mode_text);
    }
}

struct FailingConfigPublicationBackend {
    active: Arc<Mutex<bool>>,
    starts: Arc<Mutex<usize>>,
    failures_remaining: usize,
    stop_failures_remaining: usize,
}

impl EngineBackend for FailingConfigPublicationBackend {
    fn start(&mut self) -> Result<(), String> {
        *self.starts.lock().expect("backend start lock") += 1;
        *self.active.lock().expect("backend activity lock") = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.stop_failures_remaining > 0 {
            self.stop_failures_remaining -= 1;
            return Err("release failed".to_owned());
        }
        *self.active.lock().expect("backend activity lock") = false;
        Ok(())
    }

    fn is_active(&self) -> bool {
        *self.active.lock().expect("backend activity lock")
    }

    fn set_jiggle_policy(&mut self, _: crate::runtime::JigglePolicy) {}

    fn update_config(&mut self, _: AppConfig) -> Result<(), String> {
        if self.failures_remaining == 0 {
            Ok(())
        } else {
            self.failures_remaining -= 1;
            Err("worker configuration rejected".to_owned())
        }
    }
}

struct FailingStopBackend {
    active: Arc<Mutex<bool>>,
}

impl EngineBackend for FailingStopBackend {
    fn start(&mut self) -> Result<(), String> {
        *self.active.lock().expect("backend activity lock") = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        Err("release failed".to_owned())
    }

    fn is_active(&self) -> bool {
        *self.active.lock().expect("backend activity lock")
    }

    fn set_jiggle_policy(&mut self, _: crate::runtime::JigglePolicy) {}
}

struct FailingStartBackend {
    active: Arc<Mutex<bool>>,
    starts: Arc<Mutex<usize>>,
    failures_remaining: usize,
}

impl EngineBackend for FailingStartBackend {
    fn start(&mut self) -> Result<(), String> {
        *self.starts.lock().expect("backend start lock") += 1;
        if self.failures_remaining == 0 {
            *self.active.lock().expect("backend activity lock") = true;
            Ok(())
        } else {
            self.failures_remaining -= 1;
            Err("backend start failed".to_owned())
        }
    }

    fn stop(&mut self) -> Result<(), String> {
        *self.active.lock().expect("backend activity lock") = false;
        Ok(())
    }

    fn is_active(&self) -> bool {
        *self.active.lock().expect("backend activity lock")
    }

    fn set_jiggle_policy(&mut self, _: crate::runtime::JigglePolicy) {}
}

struct BlockingFailingStartBackend {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    blocking_starts_remaining: usize,
}

impl EngineBackend for BlockingFailingStartBackend {
    fn start(&mut self) -> Result<(), String> {
        if self.blocking_starts_remaining > 0 {
            self.blocking_starts_remaining -= 1;
            self.entered
                .send(())
                .map_err(|_| "test start observer disconnected".to_owned())?;
            self.release
                .recv_timeout(TEST_EVENT_TIMEOUT)
                .map_err(|_| "test start release timed out".to_owned())?;
        }
        Err("backend start failed".to_owned())
    }

    fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn is_active(&self) -> bool {
        false
    }

    fn set_jiggle_policy(&mut self, _: crate::runtime::JigglePolicy) {}
}

#[test]
fn owner_processes_internal_startup_once_before_a_queued_route() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let spawned = RuntimeHandle::spawn(owner_start(calls.clone()));

    assert!(
        spawned.is_ok(),
        "owner spawn must create the transport thread"
    );
    let handle = spawned.expect("assertion above establishes owner availability");
    handle
        .post(TrayRoute::IpcToggle)
        .expect("queued toggle sends");
    let reply = handle
        .query()
        .expect("query sends")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("query reply arrives");

    assert!(
        reply.snapshot.is_some(),
        "startup initializes a queryable snapshot"
    );
    let calls = calls.lock().expect("backend log lock");
    assert_eq!(calls.first(), Some(&"policy"));
    assert_eq!(
        calls.iter().filter(|call| **call == "policy").count(),
        2,
        "one startup and one queued toggle each publish one jiggle policy"
    );
    assert_eq!(calls.iter().filter(|call| **call == "start").count(), 1);
}

#[test]
fn request_timeout_does_not_replay_work_and_dropped_reply_keeps_owner_alive() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let spawned = RuntimeHandle::spawn(owner_start(calls.clone()));

    assert!(
        spawned.is_ok(),
        "owner spawn must create the transport thread"
    );
    let handle = spawned.expect("assertion above establishes owner availability");
    let pending = handle.request(TrayRoute::IpcToggle).expect("request sends");
    assert!(
        pending.wait(Duration::ZERO).is_err(),
        "zero wait reports a bounded timeout"
    );
    let reply = handle
        .query()
        .expect("query after dropped reply sends")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("owner remains alive after reply drop");

    assert!(
        reply.snapshot.is_some(),
        "later query reads the completed operation"
    );
    assert_eq!(
        calls
            .lock()
            .expect("backend log lock")
            .iter()
            .filter(|call| **call == "start")
            .count(),
        1,
        "a timed-out toggle is applied at most once"
    );
}

#[test]
fn update_config_persists_a_candidate_before_delivering_it_to_the_owner() {
    let (handle, receiver) = RuntimeHandle::for_config_transaction(OwnerShared::new(
        Arc::new(Mutex::new(AppConfig::default())),
        Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        Mutex::new(()),
    ));
    let mut persisted = None;

    handle
        .update_config_with(
            ConfigOrigin::Language,
            |config| {
                config.language = "es".to_owned();
                Ok(())
            },
            |_, _| {},
            |candidate| {
                assert!(
                    matches!(receiver.0.try_recv(), Err(mpsc::TryRecvError::Empty)),
                    "the owner must not receive the candidate before it is persisted"
                );
                persisted = Some(candidate);
                Ok(())
            },
        )
        .expect("a persisted candidate is delivered to the owner");

    let persisted = persisted.expect("the candidate was persisted");
    match receiver.0.try_recv() {
        Ok(OwnerCommand::Config { origin, config, .. }) => {
            assert_eq!(origin, ConfigOrigin::Language);
            assert_eq!(config.language, "es");
            assert_eq!(config.language, persisted.language);
        }
        _ => panic!("the owner receives the persisted candidate as a config command"),
    }
}

#[test]
fn config_transaction_reports_saved_but_not_applied_when_owner_disconnects_after_save() {
    let initial = AppConfig::default();
    let config = Arc::new(Mutex::new(initial.clone()));
    let bundle = Arc::new(Mutex::new(crate::i18n::create_bundle("en")));
    let (handle, receiver) = RuntimeHandle::for_config_transaction(OwnerShared::new(
        config.clone(),
        bundle,
        Mutex::new(()),
    ));
    let persisted = Arc::new(AtomicBool::new(false));
    let saved = persisted.clone();

    let error = handle
        .update_config_with(
            ConfigOrigin::Settings,
            |candidate| {
                candidate.interval_secs = 60;
                Ok(())
            },
            |_, _| panic!("effects must not run when runtime delivery disconnects"),
            move |_| {
                saved.store(true, Ordering::Release);
                receiver.disconnect();
                Ok(())
            },
        )
        .err()
        .expect("a disconnected owner cannot accept a saved configuration");

    assert!(
        persisted.load(Ordering::Acquire),
        "the candidate was saved first"
    );
    assert_eq!(error, "configuration saved, runtime unavailable");
    assert_eq!(
        config
            .lock()
            .expect("mirror remains readable")
            .interval_secs,
        60,
        "the durable saved mirror is retained without inventing runtime acceptance"
    );
    assert_eq!(
        initial.interval_secs, 30,
        "the fixture starts with its prior value"
    );
}

#[test]
fn config_transaction_rejects_a_poisoned_mutation_lock_without_persisting_a_default() {
    let mutations = Mutex::new(());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = mutations.lock().expect("fresh mutation lock");
        panic!("poison mutation lock");
    }));
    let (handle, _receiver) = RuntimeHandle::for_config_transaction(OwnerShared::new(
        Arc::new(Mutex::new(AppConfig::default())),
        Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        mutations,
    ));
    let persisted = Arc::new(AtomicBool::new(false));
    let saved = persisted.clone();

    let error = handle
        .update_config_with(
            ConfigOrigin::Settings,
            |_| Ok(()),
            |_, _| {},
            move |_| {
                saved.store(true, Ordering::Release);
                Ok(())
            },
        )
        .err()
        .expect("a poisoned mutation gate is an explicit transaction failure");

    assert_eq!(error, "configuration mutation lock poisoned");
    assert!(
        !persisted.load(Ordering::Acquire),
        "a poisoned gate must not save a fabricated default configuration"
    );
}

#[test]
fn config_transaction_rejects_a_poisoned_config_mirror_without_persisting() {
    let config = Mutex::new(AppConfig::default());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = config.lock().expect("fresh config mirror");
        panic!("poison config mirror");
    }));
    let (handle, _receiver) = RuntimeHandle::for_config_transaction(OwnerShared::new(
        Arc::new(config),
        Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        Mutex::new(()),
    ));
    let persisted = Arc::new(AtomicBool::new(false));
    let saved = persisted.clone();

    let error = handle
        .update_config_with(
            ConfigOrigin::Settings,
            |_| Ok(()),
            |_, _| {},
            move |_| {
                saved.store(true, Ordering::Release);
                Ok(())
            },
        )
        .err()
        .expect("a poisoned config mirror is an explicit transaction failure");

    assert_eq!(error, "config lock poisoned");
    assert!(!persisted.load(Ordering::Acquire));
}

#[test]
fn config_transaction_reports_saved_but_not_applied_for_a_poisoned_bundle_mirror() {
    let bundle = Mutex::new(crate::i18n::create_bundle("en"));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = bundle.lock().expect("fresh bundle mirror");
        panic!("poison bundle mirror");
    }));
    let config = Arc::new(Mutex::new(AppConfig::default()));
    let (handle, _receiver) = RuntimeHandle::for_config_transaction(OwnerShared::new(
        config.clone(),
        Arc::new(bundle),
        Mutex::new(()),
    ));
    let persisted = Arc::new(AtomicBool::new(false));
    let saved = persisted.clone();

    let error = handle
        .update_config_with(
            ConfigOrigin::Language,
            |candidate| {
                candidate.language = "es".to_owned();
                Ok(())
            },
            |_, _| {},
            move |_| {
                saved.store(true, Ordering::Release);
                Ok(())
            },
        )
        .err()
        .expect("a poisoned bundle mirror cannot publish a saved language change");

    assert!(persisted.load(Ordering::Acquire));
    assert_eq!(error, "bundle lock poisoned after configuration save");
    assert_eq!(
        config
            .lock()
            .expect("config mirror remains readable")
            .language,
        "en",
        "a failed mirror publication must not claim the runtime accepted the new language"
    );
}

#[test]
fn unrelated_config_change_keeps_the_current_skip_window() {
    let config = AppConfig {
        schedule_enabled: true,
        schedule_start_hour: 7,
        schedule_end_hour: 9,
        schedule_days: vec!["mon".to_owned()],
        ..AppConfig::default()
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handle = RuntimeHandle::spawn(owner_start_with_config(config, calls.clone()))
        .expect("owner spawn succeeds");

    let paused = handle
        .request(TrayRoute::IpcToggle)
        .expect("toggle request sends")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("toggle reply arrives");
    assert_eq!(
        paused.snapshot.expect("toggle returns a snapshot").status,
        crate::runtime::TrayStatus::Paused,
        "the real owner records SkipWindow after stopping inside the current window"
    );

    let unchanged_policy = handle
        .update_config_with(
            ConfigOrigin::Other,
            |config| {
                config.interval_secs = 60;
                Ok(())
            },
            |_, _| {},
            |_| Ok(()),
        )
        .expect("interval save queues its exact config snapshot")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("unrelated config change receives a reply");
    assert_eq!(
        unchanged_policy
            .snapshot
            .expect("config reply returns a snapshot")
            .status,
        crate::runtime::TrayStatus::Paused,
        "an interval-only update must not clear SkipWindow"
    );
    assert_eq!(
        calls
            .lock()
            .expect("backend log lock")
            .iter()
            .filter(|call| **call == "start")
            .count(),
        1,
        "the unrelated update must not restart the backend"
    );
}

#[test]
fn entering_wifi_does_not_restart_from_an_activation_before_the_previous_wifi_session() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handle = RuntimeHandle::spawn(owner_start_with_config(wifi_config(&["Office"]), calls))
        .expect("owner spawn succeeds");

    handle
        .post_wifi(WifiObservation {
            ssid: Some("Office".to_owned()),
        })
        .expect("registered observation queues");
    assert!(
        handle
            .query()
            .expect("query sends")
            .wait(TEST_EVENT_TIMEOUT)
            .expect("query replies")
            .snapshot
            .expect("startup snapshot exists")
            .engine_active,
        "the first WiFi session acquires on a registered SSID"
    );

    let mut manual = wifi_config(&["Office"]);
    manual.mode = crate::config::AppMode::Manual;
    send_owner_config(&handle, manual);
    send_owner_config(&handle, wifi_config(&["Office"]));

    assert!(
        !handle
            .query()
            .expect("query sends")
            .wait(TEST_EVENT_TIMEOUT)
            .expect("query replies")
            .snapshot
            .expect("re-entry snapshot exists")
            .engine_active,
        "entering WiFi waits for a new SSID observation rather than reusing activation"
    );
}

#[test]
fn leaving_wifi_discards_the_last_ssid_before_a_later_wifi_session() {
    let handle = RuntimeHandle::spawn(owner_start_with_config(
        wifi_config(&["Office"]),
        Arc::new(Mutex::new(Vec::new())),
    ))
    .expect("owner spawn succeeds");

    handle
        .post_wifi(WifiObservation {
            ssid: Some("Office".to_owned()),
        })
        .expect("registered observation queues");
    let mut manual = wifi_config(&["Office"]);
    manual.mode = crate::config::AppMode::Manual;
    send_owner_config(&handle, manual);
    send_owner_config(&handle, wifi_config(&[]));

    assert!(
        !handle
            .query()
            .expect("query sends")
            .wait(TEST_EVENT_TIMEOUT)
            .expect("query replies")
            .snapshot
            .expect("re-entry snapshot exists")
            .engine_active,
        "a previous SSID is cleared when WiFi mode ends"
    );
}

#[test]
fn wifi_network_list_edits_recompute_membership_from_the_last_ssid_immediately() {
    let handle = RuntimeHandle::spawn(owner_start_with_config(
        wifi_config(&["Office"]),
        Arc::new(Mutex::new(Vec::new())),
    ))
    .expect("owner spawn succeeds");
    handle
        .post_wifi(WifiObservation {
            ssid: Some("Office".to_owned()),
        })
        .expect("registered observation queues");
    let active = handle
        .query()
        .expect("query sends")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("query replies")
        .snapshot
        .expect("active snapshot exists");
    assert!(
        active.engine_active,
        "registered SSID activates the backend"
    );

    let reply = send_owner_config(&handle, wifi_config(&[]));
    assert!(
        !reply
            .snapshot
            .expect("network-list reply includes a snapshot")
            .engine_active,
        "removing the current SSID stops WiFi activation without another observation"
    );
}

fn assert_unrelated_wifi_save_keeps_manual_activity(
    label: &str,
    edit: impl FnOnce(&mut AppConfig),
    expected_active: bool,
) {
    let handle = RuntimeHandle::spawn(owner_start_with_config(
        wifi_config(&["Office"]),
        Arc::new(Mutex::new(Vec::new())),
    ))
    .expect("owner spawn succeeds");
    handle
        .post_wifi(WifiObservation {
            ssid: Some("Guest".to_owned()),
        })
        .expect("unregistered observation queues");
    let initial = handle
        .query()
        .expect("query sends")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("query replies")
        .snapshot
        .expect("startup snapshot exists");
    if expected_active {
        assert!(
            !initial.engine_active,
            "an unregistered network begins inactive before a manual start"
        );
        assert!(
            send_owner_route(&handle, TrayRoute::TrayToggle)
                .snapshot
                .expect("manual start returns a snapshot")
                .engine_active,
            "manual start establishes the activity to preserve"
        );
    } else {
        handle
            .post_wifi(WifiObservation {
                ssid: Some("Office".to_owned()),
            })
            .expect("registered observation queues");
        assert!(
            handle
                .query()
                .expect("query sends")
                .wait(TEST_EVENT_TIMEOUT)
                .expect("query replies")
                .snapshot
                .expect("registered snapshot exists")
                .engine_active,
            "a registered network begins active before a manual stop"
        );
        assert!(
            !send_owner_route(&handle, TrayRoute::TrayToggle)
                .snapshot
                .expect("manual stop returns a snapshot")
                .engine_active,
            "manual stop establishes the activity to preserve"
        );
    }

    let mut candidate = wifi_config(&["Office"]);
    edit(&mut candidate);
    let reply = send_owner_config(&handle, candidate);
    assert_eq!(
        reply
            .snapshot
            .expect("unrelated-save reply includes a snapshot")
            .engine_active,
        expected_active,
        "an unrelated {label} save must preserve manual WiFi activity"
    );
    assert!(
        send_owner_route(&handle, TrayRoute::Quit).terminating,
        "Quit ends the owner after the unrelated save"
    );
}

#[test]
fn unrelated_wifi_saves_keep_a_manual_stop_on_a_registered_network() {
    assert_unrelated_wifi_save_keeps_manual_activity(
        "interval",
        |config| config.interval_secs = 60,
        false,
    );
    assert_unrelated_wifi_save_keeps_manual_activity(
        "language",
        |config| config.language = "es".to_owned(),
        false,
    );
    assert_unrelated_wifi_save_keeps_manual_activity(
        "jiggle method",
        |config| config.jiggle_mode = crate::config::JiggleMode::MouseZen,
        false,
    );
    assert_unrelated_wifi_save_keeps_manual_activity(
        "profile metadata",
        |config| config.active_profile = "Focus".to_owned(),
        false,
    );
}

#[test]
fn unrelated_wifi_saves_keep_a_manual_start_on_an_unregistered_network() {
    assert_unrelated_wifi_save_keeps_manual_activity(
        "interval",
        |config| config.interval_secs = 60,
        true,
    );
}

#[test]
fn failed_config_publication_blocks_scheduled_automatic_routes_until_recovery() {
    for mode in [
        crate::config::AppMode::Manual,
        crate::config::AppMode::AlwaysOn,
    ] {
        let active = Arc::new(Mutex::new(false));
        let starts = Arc::new(Mutex::new(0));
        let backend_active = active.clone();
        let backend_starts = starts.clone();
        let now = utc(2026, 3, 2, 8, 0);
        let initial = AppConfig {
            mode,
            ..scheduled_active_config()
        };
        let handle = RuntimeHandle::spawn(OwnerStart {
            config: Arc::new(Mutex::new(initial.clone())),
            bundle: Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
            clock: Arc::new(FixedClock(now)),
            backend_factory: Box::new(move |_, _| {
                Box::new(FailingConfigPublicationBackend {
                    active: backend_active,
                    starts: backend_starts,
                    failures_remaining: 1,
                    stop_failures_remaining: 1,
                })
            }),
            sink: Box::new(RecordingSink::default()),
        })
        .expect("owner spawn succeeds");
        let mut candidate = initial.clone();
        candidate.interval_secs = 60;

        let failed = send_owner_config(&handle, candidate.clone());
        assert!(
            failed.error.is_some(),
            "publication failure reaches the caller"
        );
        assert!(
            failed
                .snapshot
                .expect("failed publication returns an observed snapshot")
                .engine_active,
            "a failed cleanup retains the active lease for an explicit stop"
        );

        let starts_after_fault = *starts.lock().expect("backend start lock");
        for route in [TrayRoute::Tick, TrayRoute::Resume] {
            let automatic = send_owner_route(&handle, route);
            assert!(
                automatic.error.is_none(),
                "fault-guard observation succeeds"
            );
            assert_eq!(
                *starts.lock().expect("backend start lock"),
                starts_after_fault,
                "a configuration fault blocks {route:?} from restarting a scheduled policy"
            );
        }
        assert!(
            handle
                .query()
                .expect("query sends while the fault is latched")
                .wait(TEST_EVENT_TIMEOUT)
                .expect("query still replies")
                .snapshot
                .is_some(),
            "Query remains available under the fault guard"
        );

        let user_stop = send_owner_route(&handle, TrayRoute::TrayToggle);
        assert!(
            user_stop.error.is_none(),
            "an explicit toggle may release a lease retained after failed cleanup"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            starts_after_fault,
            "an explicit stop does not start another backend lease"
        );
        for route in [TrayRoute::TrayToggle, TrayRoute::IpcToggle] {
            let blocked = send_owner_route(&handle, route);
            assert!(
                blocked
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("configuration fault")),
                "{route:?} reports that the configuration fault blocks a new backend lease"
            );
            assert_eq!(
                *starts.lock().expect("backend start lock"),
                starts_after_fault,
                "{route:?} cannot start the backend while the configuration fault is latched"
            );
        }

        let recovered = send_owner_config(&handle, candidate);
        assert!(
            recovered.error.is_none(),
            "a successful publication clears the guard"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            starts_after_fault + 1,
            "the accepted scheduled policy resumes automatic activation after recovery"
        );
        assert!(
            send_owner_route(&handle, TrayRoute::Quit).terminating,
            "Quit remains available while the fault guard is latched or recovering"
        );
    }
}

#[test]
fn owner_loop_fault_guard_blocks_deadline_reconciliation_until_config_recovery() {
    for mode in [
        crate::config::AppMode::Manual,
        crate::config::AppMode::AlwaysOn,
    ] {
        let (sender, receiver) = mpsc::channel();
        let shared = owner_loop_shared(sender.clone());
        let (route_sender, routes) = mpsc::channel();
        let active = Arc::new(Mutex::new(false));
        let starts = Arc::new(Mutex::new(0));
        let backend_active = active.clone();
        let backend_starts = starts.clone();
        let base = Instant::now();
        let wall = utc(2026, 3, 2, 8, 0);
        let initial = AppConfig {
            mode: mode.clone(),
            ..scheduled_active_config()
        };
        let candidate = AppConfig {
            interval_secs: 60,
            ..initial.clone()
        };
        let mut instants = VecDeque::from(vec![base, base]);
        instants.extend(vec![base + SUPERVISOR_PERIOD; 32]);
        let owner = thread::spawn(move || {
            owner_loop_with_time_sources(
                receiver,
                Arc::downgrade(&shared),
                initial,
                Arc::new(FixedClock(wall)),
                Box::new(FailingConfigPublicationBackend {
                    active: backend_active,
                    starts: backend_starts,
                    failures_remaining: 1,
                    stop_failures_remaining: 0,
                }),
                Box::new(RouteSink {
                    routes: route_sender,
                    errors: Arc::new(Mutex::new(Vec::new())),
                    tick_results: Arc::new(Mutex::new(VecDeque::new())),
                }),
                &mut ScriptedTimeSource {
                    samples: steady_time_samples(16),
                },
                &mut ScriptedMonotonicClock { instants },
            )
        });

        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Startup)
        );
        let (failed_reply, failed_receiver) = mpsc::channel();
        sender
            .send(OwnerCommand::Config {
                origin: ConfigOrigin::Settings,
                config: candidate.clone(),
                reply: failed_reply,
            })
            .expect("failing configuration reaches the owner loop");
        assert!(
            failed_receiver
                .recv_timeout(TEST_EVENT_TIMEOUT)
                .expect("failing configuration replies")
                .error
                .is_some(),
            "a failed publication latches the configuration fault"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            1,
            "the failed publication stops the original automatic lease"
        );
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("fault observation is published");
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("deadline reconciliation is published");
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            1,
            "the deadline path must not start {mode:?} while the fault is latched"
        );

        let (recovered_reply, recovered_receiver) = mpsc::channel();
        sender
            .send(OwnerCommand::Config {
                origin: ConfigOrigin::Settings,
                config: candidate,
                reply: recovered_reply,
            })
            .expect("recovering configuration reaches the owner loop");
        assert!(
            recovered_receiver
                .recv_timeout(TEST_EVENT_TIMEOUT)
                .expect("recovering configuration replies")
                .error
                .is_none(),
            "a successful publication clears the fault"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            2,
            "recovery may start {mode:?} only after publication succeeds"
        );
        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Startup),
            "the successful recovery publishes its Startup route"
        );
        *active.lock().expect("backend activity lock") = false;
        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Tick),
            "the next deadline reconciliation is published after recovery"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            3,
            "the recovered deadline path starts inactive {mode:?} exactly once"
        );
        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Tick),
            "the following deadline reconciliation is published"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            3,
            "the following Tick does not start already active {mode:?} again"
        );
        stop_owner_loop(&sender, owner);
    }
}

#[test]
fn owner_loop_fault_guard_blocks_timeout_reconciliation_until_config_recovery() {
    for mode in [
        crate::config::AppMode::Manual,
        crate::config::AppMode::AlwaysOn,
    ] {
        let (sender, receiver) = mpsc::channel();
        let shared = owner_loop_shared(sender.clone());
        let (route_sender, routes) = mpsc::channel();
        let active = Arc::new(Mutex::new(false));
        let starts = Arc::new(Mutex::new(0));
        let backend_active = active.clone();
        let backend_starts = starts.clone();
        let wall = utc(2026, 3, 2, 8, 0);
        let initial = AppConfig {
            mode: mode.clone(),
            ..scheduled_active_config()
        };
        let candidate = AppConfig {
            interval_secs: 60,
            ..initial.clone()
        };
        let owner = thread::spawn(move || {
            owner_loop_with_time_sources(
                receiver,
                Arc::downgrade(&shared),
                initial,
                Arc::new(FixedClock(wall)),
                Box::new(FailingConfigPublicationBackend {
                    active: backend_active,
                    starts: backend_starts,
                    failures_remaining: 1,
                    stop_failures_remaining: 0,
                }),
                Box::new(RouteSink {
                    routes: route_sender,
                    errors: Arc::new(Mutex::new(Vec::new())),
                    tick_results: Arc::new(Mutex::new(VecDeque::new())),
                }),
                &mut ScriptedTimeSource {
                    samples: steady_time_samples(16),
                },
                &mut ScriptedMonotonicClock {
                    instants: VecDeque::from([Instant::now(); 8]),
                },
            )
        });

        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Startup)
        );
        let (failed_reply, failed_receiver) = mpsc::channel();
        sender
            .send(OwnerCommand::Config {
                origin: ConfigOrigin::Settings,
                config: candidate.clone(),
                reply: failed_reply,
            })
            .expect("failing configuration reaches the owner loop");
        assert!(
            failed_receiver
                .recv_timeout(TEST_EVENT_TIMEOUT)
                .expect("failing configuration replies")
                .error
                .is_some(),
            "a failed publication latches the configuration fault"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            1,
            "the failed publication stops the original automatic lease"
        );
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("fault observation is published");
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("timeout reconciliation is published");
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            1,
            "the timeout path must not start {mode:?} while the fault is latched"
        );

        let (recovered_reply, recovered_receiver) = mpsc::channel();
        sender
            .send(OwnerCommand::Config {
                origin: ConfigOrigin::Settings,
                config: candidate,
                reply: recovered_reply,
            })
            .expect("recovering configuration reaches the owner loop");
        assert!(
            recovered_receiver
                .recv_timeout(TEST_EVENT_TIMEOUT)
                .expect("recovering configuration replies")
                .error
                .is_none(),
            "a successful publication clears the fault"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            2,
            "recovery may start {mode:?} only after publication succeeds"
        );
        stop_owner_loop(&sender, owner);
    }
}

#[test]
fn quit_completes_after_backend_release_despite_a_persistent_tray_error() {
    let config = AppConfig {
        schedule_enabled: true,
        schedule_start_hour: 7,
        schedule_end_hour: 9,
        schedule_days: vec!["mon".to_owned()],
        ..AppConfig::default()
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let backend_calls = calls.clone();
    let active = Arc::new(Mutex::new(false));
    let backend_active = active.clone();
    let now = utc(2026, 3, 2, 8, 0);
    let handle = RuntimeHandle::spawn(OwnerStart {
        config: Arc::new(Mutex::new(config)),
        bundle: Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        clock: Arc::new(FixedClock(now)),
        backend_factory: Box::new(move |_, _| {
            Box::new(SharedRecordingBackend {
                calls: backend_calls,
                active: backend_active,
            })
        }),
        sink: Box::new(FailingSink),
    })
    .expect("owner spawn succeeds");

    handle
        .shutdown(SHUTDOWN_TIMEOUT)
        .expect("tray publication errors do not block a released backend from terminating");
    assert!(handle.exit_ready(), "a joined owner becomes exit-ready");
    assert!(
        !*active.lock().expect("backend activity lock"),
        "the successful release remains inactive after the owner joins"
    );
}

#[test]
fn shutdown_timeout_includes_waiting_for_another_shutdown_caller() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handle = RuntimeHandle::spawn(owner_start(calls)).expect("owner spawn succeeds");
    let shared = handle.shared.clone();
    let (acquired, acquired_receiver) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel();
    let holder = thread::spawn(move || {
        let _gate = shared.shutdown.lock().expect("shutdown gate lock");
        acquired.send(()).expect("test receives gate acquisition");
        release_receiver
            .recv()
            .expect("test releases shutdown gate");
    });
    acquired_receiver
        .recv()
        .expect("holder acquired the shutdown gate");

    let concurrent = handle.clone();
    let (result, result_receiver) = mpsc::channel();
    let (attempting, attempt_receiver) = mpsc::channel();
    let caller = thread::spawn(move || {
        attempting.send(()).expect("test receives shutdown attempt");
        let outcome = concurrent.shutdown(Duration::from_millis(10));
        result
            .send(outcome)
            .expect("test receives concurrent shutdown result");
    });
    attempt_receiver
        .recv()
        .expect("concurrent caller reached shutdown");

    let outcome = result_receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("shutdown request returns after its own deadline");
    release.send(()).expect("release shutdown gate");
    holder.join().expect("gate holder joins");
    caller.join().expect("shutdown caller joins");
    assert_eq!(
        outcome,
        Err("shutdown gate timed out".to_owned()),
        "a caller with a 10ms deadline must time out behind another shutdown gate holder"
    );
}

#[test]
fn route_reply_renders_with_the_accepted_configuration_language() {
    let clock: Arc<dyn Clock> = Arc::new(FixedClock(utc(2026, 3, 2, 8, 0)));
    let config = AppConfig {
        language: "es".to_owned(),
        mode: AppMode::AlwaysOn,
        ..AppConfig::default()
    };
    let mut supervisor = Supervisor::new();
    let mut backend = SharedRecordingBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
        active: Arc::new(Mutex::new(false)),
    };
    let mut sink = RecordingSink::default();

    route_reply(
        TrayRoute::Startup,
        &config,
        &clock,
        &mut supervisor,
        &mut backend,
        &mut sink,
    );

    let frames = sink.frames.lock().expect("test sink lock");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].1.mode_text, "Modo: Siempre activo");
}

#[test]
fn only_one_exit_coordinator_is_claimed_and_claiming_closes_the_runtime() {
    let (handle, _receiver) = RuntimeHandle::for_config_transaction(OwnerShared::new(
        Arc::new(Mutex::new(AppConfig::default())),
        Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        Mutex::new(()),
    ));

    assert!(!handle.is_closing());
    assert!(handle.claim_exit_coordinator());
    assert!(
        handle.is_closing(),
        "the claimant closes the runtime to new work"
    );
    assert!(
        !handle.claim_exit_coordinator(),
        "a second exit request does not start another coordinator"
    );
    handle.release_exit_coordinator();
    assert!(
        handle.claim_exit_coordinator(),
        "a released claim can be taken again"
    );
}

#[test]
fn shutdown_is_idempotent_and_rejects_new_routes_after_cleanup() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let spawned = RuntimeHandle::spawn(owner_start(calls.clone()));

    assert!(
        spawned.is_ok(),
        "owner spawn must create the transport thread"
    );
    let handle = spawned.expect("assertion above establishes owner availability");
    handle
        .shutdown(SHUTDOWN_TIMEOUT)
        .expect("first shutdown completes");
    handle
        .shutdown(SHUTDOWN_TIMEOUT)
        .expect("second shutdown is idempotent");

    assert!(
        handle.exit_ready(),
        "only confirmed cleanup and join set exit readiness"
    );
    assert!(
        handle.post(TrayRoute::IpcToggle).is_err(),
        "closing rejects new starts"
    );
    assert_eq!(
        calls
            .lock()
            .expect("backend log lock")
            .iter()
            .filter(|call| **call == "stop")
            .count(),
        1,
        "shutdown joins and releases once"
    );
}

#[test]
fn failed_shutdown_release_does_not_mark_exit_ready() {
    let now = utc(2026, 3, 2, 8, 0);
    let active = Arc::new(Mutex::new(false));
    let failing_active = active.clone();
    let handle = RuntimeHandle::spawn(OwnerStart {
        config: Arc::new(Mutex::new(AppConfig::default())),
        bundle: Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        clock: Arc::new(FixedClock(now)),
        backend_factory: Box::new(move |_, _| {
            Box::new(FailingStopBackend {
                active: failing_active,
            })
        }),
        sink: Box::new(RecordingSink::default()),
    })
    .expect("owner spawn succeeds");
    handle
        .request(TrayRoute::IpcToggle)
        .expect("toggle request sends")
        .wait(TEST_EVENT_TIMEOUT)
        .expect("toggle reply arrives");
    assert!(
        *active.lock().expect("backend activity lock"),
        "the test backend must acquire before exercising a retained release failure"
    );

    assert_eq!(
        handle.shutdown(SHUTDOWN_TIMEOUT),
        Err("release failed".to_owned())
    );
    assert!(
        !handle.exit_ready(),
        "failed release must keep exit blocked"
    );
    assert!(
        *active.lock().expect("backend activity lock"),
        "a failed release retains backend activity rather than deriving it from the call log"
    );
}

#[test]
fn a_second_shutdown_does_not_report_exit_ready_after_a_failed_join() {
    let (sender, _receiver) = mpsc::channel();
    let shared = Arc::new(Shared {
        sender,
        config: Arc::new(Mutex::new(AppConfig::default())),
        bundle: Arc::new(Mutex::new(crate::i18n::create_bundle("en"))),
        mutations: Mutex::new(()),
        owner: Mutex::new(Some(thread::spawn(|| Err("owner failed".to_owned())))),
        shutdown: Mutex::new(()),
        closing: AtomicBool::new(false),
        alive: AtomicBool::new(false),
        exit_ready: AtomicBool::new(false),
        exit_coordinator_running: AtomicBool::new(false),
    });
    let handle = RuntimeHandle { shared };

    assert_eq!(
        handle.shutdown(SHUTDOWN_TIMEOUT),
        Err("owner failed".to_owned()),
        "the failed join must remain visible"
    );
    assert!(
        handle.shutdown(SHUTDOWN_TIMEOUT).is_err(),
        "a consumed failed join must not become idempotent shutdown success"
    );
    assert!(
        !handle.exit_ready(),
        "only a successfully joined owner may make exit readiness true"
    );
}

fn assert_resume_retries_a_latched_start(script: VecDeque<TimeSample>) {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let starts = Arc::new(Mutex::new(0));
    let backend_starts = starts.clone();
    let backend = Box::new(FailingStartBackend {
        active: Arc::new(Mutex::new(false)),
        starts: backend_starts,
        failures_remaining: 1,
    });
    let clock: Arc<dyn Clock> = Arc::new(FixedClock(utc(2026, 3, 2, 8, 0)));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let owner = thread::spawn(move || {
        owner_loop_with_time_source(
            receiver,
            Arc::downgrade(&shared),
            scheduled_active_config(),
            clock,
            backend,
            Box::new(RouteSink {
                routes: route_sender,
                errors,
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource { samples: script },
        )
    });

    assert_eq!(
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("Startup presentation arrives"),
        TrayRoute::Startup
    );
    assert_eq!(
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("ordinary tick presentation arrives"),
        TrayRoute::Tick
    );
    assert_eq!(
        *starts.lock().expect("backend start lock"),
        1,
        "an ordinary tick must not retry the latched failed start"
    );
    assert_eq!(
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("resume presentation arrives"),
        TrayRoute::Resume
    );
    assert_eq!(
        *starts.lock().expect("backend start lock"),
        2,
        "Resume must retry the previously latched failed start"
    );
    stop_owner_loop(&sender, owner);
}

#[test]
fn owner_loop_reconciles_resume_before_commands_that_wake_a_discontinuous_wait() {
    for command in ["query", "wifi", "toggle"] {
        let (sender, receiver) = mpsc::channel();
        let shared = owner_loop_shared(sender.clone());
        let (route_sender, routes) = mpsc::channel();
        let starts = Arc::new(Mutex::new(0));
        let backend_starts = starts.clone();
        let base = Instant::now();
        let wall = utc(2026, 3, 2, 8, 0);
        let mut samples = VecDeque::from([
            TimeSample {
                wall,
                monotonic: base,
                offset_seconds: 0,
            },
            TimeSample {
                wall: wall + SignedDuration::from_secs(6),
                monotonic: base + Duration::from_millis(250),
                offset_seconds: 3600,
            },
            TimeSample {
                wall: wall + SignedDuration::from_secs(6) + SignedDuration::from_millis(250),
                monotonic: base + Duration::from_millis(500),
                offset_seconds: 3600,
            },
            TimeSample {
                wall: wall + SignedDuration::from_secs(6) + SignedDuration::from_millis(500),
                monotonic: base + Duration::from_millis(750),
                offset_seconds: 3600,
            },
            TimeSample {
                wall: wall + SignedDuration::from_secs(6) + SignedDuration::from_millis(750),
                monotonic: base + Duration::from_secs(1),
                offset_seconds: 3600,
            },
        ]);
        samples.extend(steady_time_samples(8));
        let owner = thread::spawn(move || {
            owner_loop_with_time_sources(
                receiver,
                Arc::downgrade(&shared),
                scheduled_active_config(),
                Arc::new(FixedClock(wall)),
                Box::new(FailingStartBackend {
                    active: Arc::new(Mutex::new(false)),
                    starts: backend_starts,
                    failures_remaining: 1,
                }),
                Box::new(RouteSink {
                    routes: route_sender,
                    errors: Arc::new(Mutex::new(Vec::new())),
                    tick_results: Arc::new(Mutex::new(VecDeque::new())),
                }),
                &mut ScriptedTimeSource { samples },
                &mut ScriptedMonotonicClock {
                    instants: {
                        let mut instants = VecDeque::from([base, base]);
                        instants.extend([base + SUPERVISOR_PERIOD; 32]);
                        instants
                    },
                },
            )
        });

        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Startup)
        );
        let (query_reply, command_route) = match command {
            "query" => {
                let (reply, reply_receiver) = mpsc::channel();
                sender
                    .send(OwnerCommand::Query { reply })
                    .expect("query wakes the owner wait");
                (Some(reply_receiver), None)
            }
            "wifi" => {
                sender
                    .send(OwnerCommand::Wifi {
                        observation: WifiObservation {
                            ssid: Some("Office".to_owned()),
                        },
                        reply: None,
                    })
                    .expect("WiFi observation wakes the owner wait");
                (None, Some(TrayRoute::WifiChanged { active: false }))
            }
            "toggle" => {
                sender
                    .send(OwnerCommand::Route {
                        route: TrayRoute::TrayToggle,
                        reply: None,
                    })
                    .expect("toggle wakes the owner wait");
                (None, Some(TrayRoute::TrayToggle))
            }
            _ => unreachable!("the test enumerates supported command wakes"),
        };
        if let Some(command_route) = command_route {
            assert_eq!(
                routes.recv_timeout(TEST_EVENT_TIMEOUT),
                Ok(command_route),
                "{command} is processed before the offset-triggered Resume"
            );
        }

        assert_eq!(
            routes
                .recv_timeout(TEST_EVENT_TIMEOUT)
                .expect("the discontinuity reconciliation arrives"),
            TrayRoute::Resume,
            "{command} must not discard a suspend-like discontinuity"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            2,
            "Resume retries the failed scheduled start after a {command} wake"
        );
        if let Some(reply) = query_reply {
            assert!(
                reply
                    .recv_timeout(TEST_EVENT_TIMEOUT)
                    .expect("query reply arrives after command processing")
                    .snapshot
                    .is_some(),
                "Query still returns the reconciled snapshot"
            );
        }
        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Tick),
            "a discontinuous command wake publishes exactly one Resume before the next Tick"
        );
        stop_owner_loop(&sender, owner);
    }
}

#[test]
fn owner_loop_retains_an_offset_change_observed_after_command_processing() {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let (entered, entered_receiver) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel();
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    let mut samples = VecDeque::from([
        TimeSample {
            wall,
            monotonic: base,
            offset_seconds: 0,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(250),
            monotonic: base + Duration::from_millis(250),
            offset_seconds: 3600,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(500),
            monotonic: base + Duration::from_millis(500),
            offset_seconds: 3600,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(750),
            monotonic: base + Duration::from_millis(750),
            offset_seconds: 3600,
        },
    ]);
    samples.extend((0..8).map(|index| TimeSample {
        wall: wall + SignedDuration::from_millis(1250 + (index * 250) as i64),
        monotonic: base + Duration::from_millis(1250 + (index * 250) as u64),
        offset_seconds: 3600,
    }));
    let owner = thread::spawn(move || {
        owner_loop_with_time_sources(
            receiver,
            Arc::downgrade(&shared),
            scheduled_active_config(),
            Arc::new(FixedClock(wall)),
            Box::new(BlockingFailingStartBackend {
                entered,
                release: release_receiver,
                blocking_starts_remaining: 2,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: Arc::new(Mutex::new(Vec::new())),
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource { samples },
            &mut ScriptedMonotonicClock {
                instants: {
                    let mut instants = VecDeque::from([base, base]);
                    instants.extend([base + SUPERVISOR_PERIOD; 32]);
                    instants
                },
            },
        )
    });

    entered_receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("startup enters the controlled backend call");
    release.send(()).expect("startup backend call releases");
    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    sender
        .send(OwnerCommand::Route {
            route: TrayRoute::TrayToggle,
            reply: None,
        })
        .expect("toggle reaches the owner loop");
    entered_receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("toggle enters the controlled backend call");
    release.send(()).expect("toggle backend call releases");
    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::TrayToggle)
    );
    let automatic_routes = [
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("post-processing reconciliation arrives"),
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("following automatic reconciliation arrives"),
    ];
    assert_eq!(automatic_routes, [TrayRoute::Resume, TrayRoute::Tick]);
    assert_eq!(
        automatic_routes
            .iter()
            .filter(|route| **route == TrayRoute::Resume)
            .count(),
        1,
        "an offset change during processing publishes exactly one Resume"
    );
    stop_owner_loop(&sender, owner);
}

#[test]
fn owner_loop_queues_resume_when_a_command_updates_the_offset_baseline() {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    let mut samples = VecDeque::from([
        TimeSample {
            wall,
            monotonic: base,
            offset_seconds: 0,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(250),
            monotonic: base + Duration::from_millis(250),
            offset_seconds: 0,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(500),
            monotonic: base + Duration::from_millis(500),
            offset_seconds: 3600,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(750),
            monotonic: base + Duration::from_millis(750),
            offset_seconds: 3600,
        },
        TimeSample {
            wall: wall + SignedDuration::from_secs(1),
            monotonic: base + Duration::from_secs(1),
            offset_seconds: 3600,
        },
    ]);
    samples.extend((0..8).map(|index| TimeSample {
        wall: wall + SignedDuration::from_millis(1250 + (index * 250) as i64),
        monotonic: base + Duration::from_millis(1250 + (index * 250) as u64),
        offset_seconds: 3600,
    }));
    let owner = thread::spawn(move || {
        owner_loop_with_time_sources(
            receiver,
            Arc::downgrade(&shared),
            scheduled_active_config(),
            Arc::new(FixedClock(wall)),
            Box::new(FailingStartBackend {
                active: Arc::new(Mutex::new(false)),
                starts: Arc::new(Mutex::new(0)),
                failures_remaining: 1,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: Arc::new(Mutex::new(Vec::new())),
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource { samples },
            &mut ScriptedMonotonicClock {
                instants: {
                    let mut instants = VecDeque::from([base, base]);
                    instants.extend([base + SUPERVISOR_PERIOD; 32]);
                    instants
                },
            },
        )
    });

    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    let (reply, reply_receiver) = mpsc::channel();
    sender
        .send(OwnerCommand::Query { reply })
        .expect("query reaches the owner loop");
    reply_receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("query reply arrives");
    let automatic_routes = [
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("queued Resume arrives"),
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("following automatic reconciliation arrives"),
    ];
    assert_eq!(automatic_routes, [TrayRoute::Resume, TrayRoute::Tick]);
    assert_eq!(
        automatic_routes
            .iter()
            .filter(|route| **route == TrayRoute::Resume)
            .count(),
        1,
        "an offset baseline change after a command queues one Resume"
    );
    stop_owner_loop(&sender, owner);
}

#[test]
fn owner_loop_clears_pending_resume_after_an_offset_triggered_resume() {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    let mut samples = VecDeque::from([
        TimeSample {
            wall,
            monotonic: base,
            offset_seconds: 0,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(250),
            monotonic: base + Duration::from_millis(250),
            offset_seconds: 0,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(500),
            monotonic: base + Duration::from_millis(500),
            offset_seconds: 3600,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(750),
            monotonic: base + Duration::from_millis(750),
            offset_seconds: 7200,
        },
        TimeSample {
            wall: wall + SignedDuration::from_secs(1),
            monotonic: base + Duration::from_secs(1),
            offset_seconds: 7200,
        },
        TimeSample {
            wall: wall + SignedDuration::from_millis(1250),
            monotonic: base + Duration::from_millis(1250),
            offset_seconds: 7200,
        },
    ]);
    samples.extend((0..8).map(|index| TimeSample {
        wall: wall + SignedDuration::from_millis(1500 + (index * 250) as i64),
        monotonic: base + Duration::from_millis(1500 + (index * 250) as u64),
        offset_seconds: 7200,
    }));
    let owner = thread::spawn(move || {
        owner_loop_with_time_sources(
            receiver,
            Arc::downgrade(&shared),
            scheduled_active_config(),
            Arc::new(FixedClock(wall)),
            Box::new(FailingStartBackend {
                active: Arc::new(Mutex::new(false)),
                starts: Arc::new(Mutex::new(0)),
                failures_remaining: 1,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: Arc::new(Mutex::new(Vec::new())),
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource { samples },
            &mut ScriptedMonotonicClock {
                instants: VecDeque::from([
                    base,
                    base + SUPERVISOR_PERIOD,
                    base + SUPERVISOR_PERIOD,
                    base + SUPERVISOR_PERIOD,
                    base + (SUPERVISOR_PERIOD * 2),
                    base + (SUPERVISOR_PERIOD * 2),
                    base + (SUPERVISOR_PERIOD * 2),
                ]),
            },
        )
    });

    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    assert_eq!(routes.recv_timeout(TEST_EVENT_TIMEOUT), Ok(TrayRoute::Tick));
    let (reply, reply_receiver) = mpsc::channel();
    sender
        .send(OwnerCommand::Query { reply })
        .expect("query reaches the owner loop");
    reply_receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("query reply arrives");
    let following_routes = [
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("offset-triggered Resume arrives"),
        routes
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("following automatic reconciliation arrives"),
    ];
    assert_eq!(following_routes, [TrayRoute::Resume, TrayRoute::Tick]);
    assert_eq!(
        following_routes
            .iter()
            .filter(|route| **route == TrayRoute::Resume)
            .count(),
        1,
        "the command wake publishes exactly one Resume"
    );
    stop_owner_loop(&sender, owner);
}

#[test]
fn owner_loop_retries_a_latched_start_after_a_forward_wall_clock_jump() {
    let mut samples = steady_time_samples(2);
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_millis(500),
        monotonic: base + Duration::from_millis(500),
        offset_seconds: 0,
    });
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_secs(6),
        monotonic: base + Duration::from_millis(750),
        offset_seconds: 0,
    });
    samples.extend(steady_time_samples(8));
    assert_resume_retries_a_latched_start(samples);
}

#[test]
fn owner_loop_retries_a_latched_start_after_a_backward_wall_clock_jump() {
    let mut samples = steady_time_samples(2);
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_secs(5),
        monotonic: base + Duration::from_millis(500),
        offset_seconds: 0,
    });
    samples.push_back(TimeSample {
        wall,
        monotonic: base + Duration::from_millis(750),
        offset_seconds: 0,
    });
    samples.extend(steady_time_samples(8));
    assert_resume_retries_a_latched_start(samples);
}

#[test]
fn owner_loop_retries_a_latched_start_after_a_timezone_offset_change() {
    let mut samples = steady_time_samples(2);
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_millis(500),
        monotonic: base + Duration::from_millis(500),
        offset_seconds: 0,
    });
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_millis(750),
        monotonic: base + Duration::from_millis(750),
        offset_seconds: 3600,
    });
    samples.extend(steady_time_samples(8));
    assert_resume_retries_a_latched_start(samples);
}

#[test]
fn deadline_due_retries_a_latched_start_only_for_time_discontinuities() {
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);

    for (label, current, expected_route, expected_starts) in [
        (
            "forward wall jump",
            TimeSample {
                wall: wall + SignedDuration::from_secs(3),
                monotonic: base + SUPERVISOR_PERIOD,
                offset_seconds: 0,
            },
            TrayRoute::Resume,
            2,
        ),
        (
            "backward wall jump",
            TimeSample {
                wall: wall - SignedDuration::from_secs(3),
                monotonic: base + SUPERVISOR_PERIOD,
                offset_seconds: 0,
            },
            TrayRoute::Resume,
            2,
        ),
        (
            "offset change",
            TimeSample {
                wall: wall + SignedDuration::from_millis(250),
                monotonic: base + SUPERVISOR_PERIOD,
                offset_seconds: 3600,
            },
            TrayRoute::Resume,
            2,
        ),
        (
            "steady deadline",
            TimeSample {
                wall: wall + SignedDuration::from_millis(250),
                monotonic: base + SUPERVISOR_PERIOD,
                offset_seconds: 0,
            },
            TrayRoute::Tick,
            1,
        ),
    ] {
        let (sender, receiver) = mpsc::channel();
        let shared = owner_loop_shared(sender.clone());
        let (route_sender, routes) = mpsc::channel();
        let starts = Arc::new(Mutex::new(0));
        let backend_starts = starts.clone();
        let before_wait = TimeSample {
            wall,
            monotonic: base,
            offset_seconds: 0,
        };
        let mut time_source = ScriptedTimeSource {
            samples: VecDeque::from([
                before_wait,
                current.clone(),
                current.clone(),
                current.clone(),
                current,
            ]),
        };
        let mut monotonic_clock = ScriptedMonotonicClock {
            instants: VecDeque::from([
                base,
                base + SUPERVISOR_PERIOD,
                base + SUPERVISOR_PERIOD,
                base + SUPERVISOR_PERIOD,
            ]),
        };
        let owner = thread::spawn(move || {
            owner_loop_with_time_sources(
                receiver,
                Arc::downgrade(&shared),
                scheduled_active_config(),
                Arc::new(FixedClock(wall)),
                Box::new(FailingStartBackend {
                    active: Arc::new(Mutex::new(false)),
                    starts: backend_starts,
                    failures_remaining: 1,
                }),
                Box::new(RouteSink {
                    routes: route_sender,
                    errors: Arc::new(Mutex::new(Vec::new())),
                    tick_results: Arc::new(Mutex::new(VecDeque::new())),
                }),
                &mut time_source,
                &mut monotonic_clock,
            )
        });

        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(TrayRoute::Startup),
            "{label} begins with one startup"
        );
        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(expected_route),
            "{label} selects the deadline route"
        );
        assert_eq!(
            *starts.lock().expect("backend start lock"),
            expected_starts,
            "{label} has the expected failed-start retry count"
        );
        stop_owner_loop(&sender, owner);
    }
}

#[test]
fn owner_loop_keeps_a_sub_threshold_clock_gap_as_an_ordinary_tick() {
    let mut samples = steady_time_samples(2);
    let base = Instant::now();
    let wall = utc(2026, 3, 2, 8, 0);
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_millis(500),
        monotonic: base + Duration::from_millis(500),
        offset_seconds: 0,
    });
    samples.push_back(TimeSample {
        wall: wall + SignedDuration::from_millis(1500),
        monotonic: base + Duration::from_millis(750),
        offset_seconds: 0,
    });
    samples.extend(steady_time_samples(8));

    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let starts = Arc::new(Mutex::new(0));
    let backend_starts = starts.clone();
    let owner = thread::spawn(move || {
        owner_loop_with_time_source(
            receiver,
            Arc::downgrade(&shared),
            scheduled_active_config(),
            Arc::new(FixedClock(wall)),
            Box::new(FailingStartBackend {
                active: Arc::new(Mutex::new(false)),
                starts: backend_starts,
                failures_remaining: 1,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: Arc::new(Mutex::new(Vec::new())),
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource { samples },
        )
    });

    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    assert_eq!(routes.recv_timeout(TEST_EVENT_TIMEOUT), Ok(TrayRoute::Tick));
    assert_eq!(
        *starts.lock().expect("backend start lock"),
        1,
        "a gap below the resume threshold must not retry the failed start"
    );
    stop_owner_loop(&sender, owner);
}

#[test]
fn owner_loop_does_not_classify_slow_backend_processing_as_resume() {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let (entered, entered_receiver) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel();
    let samples = steady_time_samples(10);
    let wall = utc(2026, 3, 2, 8, 0);
    let owner = thread::spawn(move || {
        owner_loop_with_time_source(
            receiver,
            Arc::downgrade(&shared),
            scheduled_active_config(),
            Arc::new(FixedClock(wall)),
            Box::new(BlockingFailingStartBackend {
                entered,
                release: release_receiver,
                blocking_starts_remaining: 1,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: Arc::new(Mutex::new(Vec::new())),
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource { samples },
        )
    });

    entered_receiver
        .recv_timeout(TEST_EVENT_TIMEOUT)
        .expect("startup enters the controlled backend call");
    release.send(()).expect("startup backend call releases");
    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    assert_eq!(routes.recv_timeout(TEST_EVENT_TIMEOUT), Ok(TrayRoute::Tick));
    stop_owner_loop(&sender, owner);
}

fn run_unreplied_error_case(route: Option<TrayRoute>) -> Vec<String> {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink_errors = errors.clone();
    let mode = if route.is_some() {
        crate::config::AppMode::Manual
    } else {
        crate::config::AppMode::AlwaysOn
    };
    let owner = thread::spawn(move || {
        owner_loop_with_time_source(
            receiver,
            Arc::downgrade(&shared),
            AppConfig {
                mode,
                ..AppConfig::default()
            },
            Arc::new(FixedClock(utc(2026, 3, 2, 8, 0))),
            Box::new(FailingStartBackend {
                active: Arc::new(Mutex::new(false)),
                starts: Arc::new(Mutex::new(0)),
                failures_remaining: 1,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: sink_errors,
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource {
                samples: steady_time_samples(12),
            },
        )
    });

    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    if let Some(route) = route {
        sender
            .send(OwnerCommand::Route { route, reply: None })
            .expect("unreplied route reaches the owner loop");
        assert_eq!(
            routes.recv_timeout(TEST_EVENT_TIMEOUT),
            Ok(route),
            "the requested no-reply route is processed"
        );
    }
    stop_owner_loop(&sender, owner);
    let captured = errors.lock().expect("test sink error lock").clone();
    captured
}

#[test]
fn owner_reports_startup_and_no_reply_tray_hotkey_errors_once() {
    let startup_errors = run_unreplied_error_case(None);
    let tray_errors = run_unreplied_error_case(Some(TrayRoute::TrayToggle));
    let hotkey_errors = run_unreplied_error_case(Some(TrayRoute::Hotkey));

    assert_eq!(startup_errors, vec!["backend start failed"]);
    assert_eq!(tray_errors, vec!["backend start failed"]);
    assert_eq!(hotkey_errors, vec!["backend start failed"]);
}

#[test]
fn owner_coalesces_identical_tick_errors_until_a_success_clears_them() {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink_errors = errors.clone();
    let owner = thread::spawn(move || {
        owner_loop_with_time_source(
            receiver,
            Arc::downgrade(&shared),
            AppConfig::default(),
            Arc::new(FixedClock(utc(2026, 3, 2, 8, 0))),
            Box::new(SharedRecordingBackend {
                calls: Arc::new(Mutex::new(Vec::new())),
                active: Arc::new(Mutex::new(false)),
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: sink_errors,
                tick_results: Arc::new(Mutex::new(VecDeque::from([
                    Err("tray enqueue failed".to_owned()),
                    Err("tray enqueue failed".to_owned()),
                    Ok(()),
                    Err("tray enqueue failed".to_owned()),
                ]))),
            }),
            &mut ScriptedTimeSource {
                samples: steady_time_samples(16),
            },
        )
    });

    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    for _ in 0..4 {
        assert_eq!(routes.recv_timeout(TEST_EVENT_TIMEOUT), Ok(TrayRoute::Tick));
    }
    stop_owner_loop(&sender, owner);
    assert_eq!(
        *errors.lock().expect("test sink error lock"),
        vec![
            "tray enqueue failed".to_owned(),
            "tray enqueue failed".to_owned(),
        ],
        "the first and post-success automatic failures report, but the duplicate does not"
    );
}

#[test]
fn owner_returns_explicit_request_errors_without_reporting_them_to_the_sink() {
    let (sender, receiver) = mpsc::channel();
    let shared = owner_loop_shared(sender.clone());
    let (route_sender, routes) = mpsc::channel();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink_errors = errors.clone();
    let owner = thread::spawn(move || {
        owner_loop_with_time_source(
            receiver,
            Arc::downgrade(&shared),
            AppConfig::default(),
            Arc::new(FixedClock(utc(2026, 3, 2, 8, 0))),
            Box::new(FailingStartBackend {
                active: Arc::new(Mutex::new(false)),
                starts: Arc::new(Mutex::new(0)),
                failures_remaining: 1,
            }),
            Box::new(RouteSink {
                routes: route_sender,
                errors: sink_errors,
                tick_results: Arc::new(Mutex::new(VecDeque::new())),
            }),
            &mut ScriptedTimeSource {
                samples: steady_time_samples(12),
            },
        )
    });

    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::Startup)
    );
    let (reply, reply_receiver) = mpsc::channel();
    sender
        .send(OwnerCommand::Route {
            route: TrayRoute::TrayToggle,
            reply: Some(reply),
        })
        .expect("explicit request reaches the owner loop");
    assert_eq!(
        routes.recv_timeout(TEST_EVENT_TIMEOUT),
        Ok(TrayRoute::TrayToggle)
    );
    assert_eq!(
        reply_receiver
            .recv_timeout(TEST_EVENT_TIMEOUT)
            .expect("explicit request reply arrives")
            .error,
        Some("backend start failed".to_owned()),
        "the waiting caller receives its operation error"
    );
    stop_owner_loop(&sender, owner);
    assert!(
        errors.lock().expect("test sink error lock").is_empty(),
        "an explicit request error must not be duplicated into unattended diagnostics"
    );
}
