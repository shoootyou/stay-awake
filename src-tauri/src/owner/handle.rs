use super::event_loop::owner_loop;
use super::{ConfigOrigin, OwnerCommand, OwnerStart, PendingReply, Shared, WifiObservation};
use crate::config::AppConfig;
use crate::i18n::{create_bundle, Bundle};
use crate::tray::presentation::TrayRoute;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Configuration transaction pieces can be supplied independently for failure tests.
pub(crate) struct OwnerShared {
    pub(crate) config: Arc<Mutex<AppConfig>>,
    pub(crate) bundle: Arc<Mutex<Bundle>>,
    pub(crate) mutations: Mutex<()>,
}

impl OwnerShared {
    pub(crate) fn new(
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
#[allow(dead_code)]
pub(crate) struct ConfigTransactionReceiver(pub(super) mpsc::Receiver<OwnerCommand>);

#[allow(dead_code)]
impl ConfigTransactionReceiver {
    pub(crate) fn disconnect(self) {
        drop(self.0);
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeHandle {
    pub(super) shared: Arc<Shared>,
}

/// Test seam for persistence failures without changing the production save path.
pub(super) fn persist_config_with<F>(config: &AppConfig, persist: F) -> Result<(), String>
where
    F: FnOnce(&AppConfig) -> Result<(), String>,
{
    persist(config)
}

impl RuntimeHandle {
    pub(crate) fn spawn(input: OwnerStart) -> Result<Self, String> {
        let initial_config = input
            .config
            .lock()
            .map_err(|_| "config lock poisoned".to_owned())?
            .clone();
        let (sender, receiver) = mpsc::channel();
        let transaction = OwnerShared::new(input.config, input.bundle, Mutex::new(()));
        let shared = Arc::new(Shared {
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
        });
        let weak = Arc::downgrade(&shared);
        let clock = input.clock;
        let owner = thread::Builder::new()
            .name("stay-awake-owner".to_owned())
            .spawn(move || {
                let backend = (input.backend_factory)(initial_config.clone(), Arc::clone(&clock));
                owner_loop(receiver, weak, initial_config, clock, backend, input.sink)
            })
            .map_err(|error| format!("failed to spawn owner thread: {error}"))?;
        shared
            .owner
            .lock()
            .map_err(|_| "owner lock poisoned".to_owned())?
            .replace(owner);
        Ok(Self { shared })
    }

    /// Builds a transaction-only handle without starting an owner thread.
    #[allow(dead_code)]
    pub(crate) fn for_config_transaction(
        transaction: OwnerShared,
    ) -> (Self, ConfigTransactionReceiver) {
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

    fn send(&self, command: OwnerCommand) -> Result<(), String> {
        if self.is_closing() || !self.shared.alive.load(Ordering::Acquire) {
            return Err("runtime is shutting down".to_owned());
        }
        self.shared
            .sender
            .send(command)
            .map_err(|_| "runtime owner channel disconnected".to_owned())
    }

    pub(crate) fn post(&self, route: TrayRoute) -> Result<(), String> {
        if !matches!(
            route,
            TrayRoute::TrayToggle | TrayRoute::Hotkey | TrayRoute::IpcToggle | TrayRoute::Resume
        ) {
            return Err("route requires an internal owner command".to_owned());
        }
        self.send(OwnerCommand::Route { route, reply: None })
    }
    pub(crate) fn post_wifi(&self, observation: WifiObservation) -> Result<(), String> {
        self.send(OwnerCommand::Wifi {
            observation,
            reply: None,
        })
    }
    pub(crate) fn request(&self, route: TrayRoute) -> Result<PendingReply, String> {
        if !matches!(
            route,
            TrayRoute::TrayToggle | TrayRoute::Hotkey | TrayRoute::IpcToggle | TrayRoute::Resume
        ) {
            return Err("route requires an internal owner command".to_owned());
        }
        let (sender, receiver) = mpsc::channel();
        self.send(OwnerCommand::Route {
            route,
            reply: Some(sender),
        })?;
        Ok(PendingReply { receiver })
    }
    pub(crate) fn query(&self) -> Result<PendingReply, String> {
        let (reply, receiver) = mpsc::channel();
        self.send(OwnerCommand::Query { reply })?;
        Ok(PendingReply { receiver })
    }

    pub(crate) fn update_config<F, E>(
        &self,
        origin: ConfigOrigin,
        edit: F,
        effects: E,
    ) -> Result<PendingReply, String>
    where
        F: FnOnce(&mut AppConfig) -> Result<(), String>,
        E: FnOnce(&AppConfig, &AppConfig),
    {
        self.update_config_with(origin, edit, effects, |candidate| {
            persist_config_with(&candidate, AppConfig::save)
        })
    }

    /// Uses an injected durable write so transaction failure ordering is testable.
    pub(crate) fn update_config_with<F, E, P>(
        &self,
        origin: ConfigOrigin,
        edit: F,
        effects: E,
        persist: P,
    ) -> Result<PendingReply, String>
    where
        F: FnOnce(&mut AppConfig) -> Result<(), String>,
        E: FnOnce(&AppConfig, &AppConfig),
        P: FnOnce(AppConfig) -> Result<(), String>,
    {
        let _mutations = self
            .shared
            .mutations
            .lock()
            .map_err(|_| "configuration mutation lock poisoned".to_owned())?;
        if self.is_closing() || !self.shared.alive.load(Ordering::Acquire) {
            return Err("runtime is shutting down".to_owned());
        }
        let previous = self
            .shared
            .config
            .lock()
            .map_err(|_| "config lock poisoned".to_owned())?
            .clone();
        let mut candidate = previous.clone();
        edit(&mut candidate)?;
        if candidate.interval_secs == 0 {
            return Err("interval must be at least one second".to_owned());
        }
        crate::schedule::Schedule::from_config(&candidate)?;
        persist(candidate.clone())?;
        if candidate.language != previous.language {
            let replacement = create_bundle(&candidate.language);
            *self
                .shared
                .bundle
                .lock()
                .map_err(|_| "bundle lock poisoned after configuration save".to_owned())? =
                replacement;
        }
        *self
            .shared
            .config
            .lock()
            .map_err(|_| "config lock poisoned after configuration save".to_owned())? =
            candidate.clone();
        let (reply, receiver) = mpsc::channel();
        self.shared
            .sender
            .send(OwnerCommand::Config {
                origin,
                config: candidate.clone(),
                reply,
            })
            .map_err(|_| "configuration saved, runtime unavailable".to_owned())?;
        effects(&previous, &candidate);
        Ok(PendingReply { receiver })
    }

    pub(crate) fn shutdown(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let _shutdown = loop {
            match self.shared.shutdown.try_lock() {
                Ok(lock) => break lock,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err("shutdown lock poisoned".to_owned());
                }
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() >= deadline => {
                    return Err("shutdown gate timed out".to_owned());
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        };
        if self.exit_ready() {
            return Ok(());
        }
        self.shared.closing.store(true, Ordering::Release);
        if self.shared.alive.load(Ordering::Acquire) {
            let (reply, receiver) = mpsc::channel();
            self.shared
                .sender
                .send(OwnerCommand::Route {
                    route: TrayRoute::Quit,
                    reply: Some(reply),
                })
                .map_err(|_| "runtime owner channel disconnected".to_owned())?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            let reply = receiver
                .recv_timeout(remaining)
                .map_err(|_| "owner shutdown reply timed out".to_owned())?;
            if !reply.terminating {
                return Err(reply
                    .error
                    .unwrap_or_else(|| "owner cleanup is incomplete".to_owned()));
            }
        }
        loop {
            let finished = self
                .shared
                .owner
                .lock()
                .map_err(|_| "owner lock poisoned".to_owned())?
                .as_ref()
                .map(JoinHandle::is_finished);
            let Some(finished) = finished else {
                return Err("owner shutdown outcome was not verified".to_owned());
            };
            if finished {
                break;
            }
            if Instant::now() >= deadline {
                return Err("owner shutdown join timed out".to_owned());
            }
            thread::sleep(Duration::from_millis(10));
        }
        let handle = self
            .shared
            .owner
            .lock()
            .map_err(|_| "owner lock poisoned".to_owned())?
            .take()
            .ok_or_else(|| "owner join handle disappeared".to_owned())?;
        let joined = handle
            .join()
            .map_err(|_| "owner thread panicked during shutdown".to_owned())
            .and_then(|result| result);
        joined?;
        self.shared.exit_ready.store(true, Ordering::Release);
        Ok(())
    }
    pub(crate) fn is_closing(&self) -> bool {
        self.shared.closing.load(Ordering::Acquire)
    }
    pub(crate) fn exit_ready(&self) -> bool {
        self.shared.exit_ready.load(Ordering::Acquire)
    }
    pub(crate) fn claim_exit_coordinator(&self) -> bool {
        let claimed = self
            .shared
            .exit_coordinator_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if claimed {
            self.shared.closing.store(true, Ordering::Release);
        }
        claimed
    }
    pub(crate) fn release_exit_coordinator(&self) {
        self.shared
            .exit_coordinator_running
            .store(false, Ordering::Release);
    }
}
