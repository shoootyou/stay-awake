/*
 * @spec-handoff
 * @interface RuntimeHandle::spawn(OwnerStart) -> Result<RuntimeHandle, String>
 * @interface RuntimeHandle::{post, request, query, update_config, shutdown}
 * @behavior
 *   - The owner serializes Startup, routes, snapshots, and config revisions on one thread.
 *   - Replies report actual backend state and retain queued work after a caller timeout.
 *   - Shutdown rejects new work and becomes exit-ready only after confirmed cleanup and one join.
 * @edge-cases
 *   - Disconnected replies, poisoned mirrors, and failed cleanup return errors without defaults.
 */

mod event_loop;
mod handle;
#[cfg(test)]
mod tests;
mod time;

pub(crate) use handle::{commit_config, RuntimeHandle};

use crate::config::AppConfig;
use crate::i18n::Bundle;
use crate::runtime::{EngineBackend, RuntimeSnapshot};
use crate::schedule::Clock;
use crate::tray::presentation::TrayRoute;
use crate::tray::route::TraySink;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
pub(crate) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) type BackendFactory =
    Box<dyn FnOnce(AppConfig, Arc<dyn Clock>) -> Box<dyn EngineBackend> + Send + 'static>;

pub(crate) struct OwnerStart {
    pub(crate) config: Arc<Mutex<AppConfig>>,
    pub(crate) bundle: Arc<Mutex<Bundle>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) backend_factory: BackendFactory,
    /// Injected presentation and diagnostics sink; its default diagnostic path logs errors.
    pub(crate) sink: Box<dyn TraySink + Send>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigOrigin {
    Settings,
    Profile,
    Language,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WifiObservation {
    pub(crate) ssid: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct OwnerReply {
    pub(crate) snapshot: Option<RuntimeSnapshot>,
    pub(crate) error: Option<String>,
    pub(crate) terminating: bool,
}

pub(crate) struct PendingReply {
    receiver: mpsc::Receiver<OwnerReply>,
}

impl PendingReply {
    /// A timeout leaves the queued command alone; callers must query rather than replay it.
    pub(crate) fn wait(self, timeout: Duration) -> Result<OwnerReply, String> {
        self.receiver
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => {
                    "owner reply timed out; operation outcome is unknown".to_owned()
                }
                mpsc::RecvTimeoutError::Disconnected => {
                    "owner reply channel disconnected".to_owned()
                }
            })
    }
}

pub(crate) enum OwnerCommand {
    Route {
        route: TrayRoute,
        reply: Option<mpsc::Sender<OwnerReply>>,
    },
    Config {
        origin: ConfigOrigin,
        config: AppConfig,
        reply: mpsc::Sender<OwnerReply>,
    },
    Wifi {
        observation: WifiObservation,
        reply: Option<mpsc::Sender<OwnerReply>>,
    },
    Query {
        reply: mpsc::Sender<OwnerReply>,
    },
}

struct OwnerAlive(std::sync::Weak<Shared>);

impl Drop for OwnerAlive {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.alive.store(false, Ordering::Release);
        }
    }
}

pub(crate) struct Shared {
    sender: mpsc::Sender<OwnerCommand>,
    config: Arc<Mutex<AppConfig>>,
    bundle: Arc<Mutex<Bundle>>,
    mutations: Mutex<()>,
    owner: Mutex<Option<JoinHandle<Result<(), String>>>>,
    shutdown: Mutex<()>,
    closing: AtomicBool,
    alive: AtomicBool,
    exit_ready: AtomicBool,
    exit_coordinator_running: AtomicBool,
}
