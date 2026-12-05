//! WiFi SSID detection and monitoring for auto-activation.
//!
//! On macOS 26+, uses CoreWLAN via raw Objective-C FFI (corewlan_bridge.m)
//! with Location Services authorization. Falls back to `networksetup` CLI
//! for older macOS versions.
//!
//! The [`WifiMonitor`] uses SCDynamicStore (event-driven) on macOS, falling
//! back to a polling loop on failure or on non-macOS platforms.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use crate::config::{AppConfig, AppMode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tauri::AppHandle;
use tauri::Emitter;

#[cfg(target_os = "linux")]
use linux::try_event_driven_loop;
#[cfg(target_os = "macos")]
use macos::try_event_driven_loop;

/// Location Services authorization status.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub enum LocationStatus {
    NotDetermined, // 0
    Restricted,    // 1
    Denied,        // 2
    Authorized,    // 3 or 4
}

impl From<i32> for LocationStatus {
    fn from(val: i32) -> Self {
        match val {
            0 => LocationStatus::NotDetermined,
            1 => LocationStatus::Restricted,
            2 => LocationStatus::Denied,
            3 | 4 => LocationStatus::Authorized,
            _ => LocationStatus::Denied,
        }
    }
}

/// Check the current Location Services authorization status.
pub fn get_location_status() -> LocationStatus {
    #[cfg(target_os = "macos")]
    {
        macos::get_location_status()
    }
    #[cfg(not(target_os = "macos"))]
    {
        LocationStatus::Authorized // Non-macOS doesn't need location
    }
}

/// Request Location Services "When In Use" authorization.
/// On macOS, this triggers the system permission dialog (only in bundled .app).
pub fn request_location() {
    #[cfg(target_os = "macos")]
    macos::request_location();
}

/// NetworkManager availability, as surfaced to the frontend so it can present a single
/// consistent shape across platforms without needing its own platform detection (the frontend
/// has no `tauri-plugin-os` dependency today).
///
/// The `#[allow(dead_code)]` is on the enum itself rather than a single variant: on a Linux
/// build, only `NotApplicable` goes unconstructed; on a non-Linux build, only `Available` and
/// `Unavailable` go unconstructed (`derive`d impls like `serde::Serialize` don't count as
/// construction for dead-code analysis). Which variant(s) are "dead" flips per target, so the
/// allow needs to cover the whole enum rather than pin to whichever variant is dead today.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[allow(dead_code)]
pub enum NetworkManagerStatus {
    /// Linux, and NetworkManager's D-Bus bus name is owned — WiFi mode is fully functional.
    Available,
    /// Linux, but NetworkManager's D-Bus bus name is absent — WiFi mode is unsupported (D1
    /// accepted risk: NetworkManager-only reactive WiFi, no fallback tier).
    Unavailable,
    /// Non-Linux platform — this signal doesn't apply; WiFi detection uses a different
    /// mechanism (CoreWLAN/networksetup on macOS) that isn't NetworkManager-gated.
    NotApplicable,
}

/// Check whether NetworkManager is available for reactive WiFi monitoring.
/// Linux-meaningful; returns [`NetworkManagerStatus::NotApplicable`] on other platforms so the
/// frontend has one consistent shape to branch on.
pub fn get_networkmanager_status() -> NetworkManagerStatus {
    #[cfg(target_os = "linux")]
    {
        linux::get_networkmanager_status()
    }
    #[cfg(not(target_os = "linux"))]
    {
        NetworkManagerStatus::NotApplicable
    }
}

/// Detect the current WiFi SSID.
/// On macOS 26+, uses CoreWLAN (requires Location Services authorization).
/// Falls back to networksetup CLI if CoreWLAN returns nil.
pub fn detect_current_ssid() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::detect_current_ssid()
    }

    #[cfg(target_os = "linux")]
    {
        linux::detect_current_ssid()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

// ─────────────────────────────── Payload ───────────────────────────────────

/// Payload emitted on the `wifi-state-changed` Tauri event.
#[derive(Clone, serde::Serialize)]
pub struct WifiStatePayload {
    /// Current SSID, or `None` if disconnected.
    pub ssid: Option<String>,
    /// Whether the current SSID matches a registered network.
    pub active: bool,
}

// ───────────────────────────── WifiMonitor ─────────────────────────────────

pub struct WifiMonitor {
    config: Arc<Mutex<AppConfig>>,
    app_handle: AppHandle,
    running: Arc<AtomicBool>,
    thread_handle: Option<JoinHandle<()>>,
}

impl WifiMonitor {
    pub fn new(config: Arc<Mutex<AppConfig>>, app_handle: AppHandle) -> Self {
        Self {
            config,
            app_handle,
            running: Arc::new(AtomicBool::new(false)),
            thread_handle: None,
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.running.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.running.store(true, Ordering::SeqCst);

        let config = Arc::clone(&self.config);
        let running = Arc::clone(&self.running);
        let app_handle = self.app_handle.clone();

        self.thread_handle = Some(thread::spawn(move || {
            match try_event_driven_loop(&config, &running, &app_handle) {
                EventLoopResult::Stopped => {}
                EventLoopResult::Poll { reconcile_first } => {
                    log::warn!(
                        "Event-driven WiFi monitoring unavailable on this platform \
                         (or setup failed) — falling back to polling"
                    );
                    polling_loop(&config, &running, &app_handle, reconcile_first);
                }
            }
        }));

        log::info!("WifiMonitor started");
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        if !self.running.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.running.store(false, Ordering::SeqCst);

        if let Some(handle) = self.thread_handle.take() {
            handle
                .join()
                .map_err(|_| "Failed to join WiFi monitor thread".to_string())?;
        }

        log::info!("WifiMonitor stopped");
        Ok(())
    }

    pub fn restart(&mut self) -> Result<(), String> {
        self.stop()?;
        self.start()
    }
}

impl Drop for WifiMonitor {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

// ──────────────────────────── Shared logic ─────────────────────────────────

fn emit_observation(config: &Arc<Mutex<AppConfig>>, app_handle: &AppHandle, ssid: Option<&str>) {
    let (enabled, active) = {
        let cfg = match config.lock() {
            Ok(cfg) => cfg,
            Err(_) => return,
        };
        if cfg.mode != AppMode::WiFi {
            return;
        }
        let is_registered = match ssid {
            Some(s) => cfg.wifi.networks.iter().any(|n| n == s),
            None => false,
        };
        (true, is_registered)
    };

    if enabled {
        let payload = WifiStatePayload {
            ssid: ssid.map(str::to_owned),
            active,
        };
        if let Err(e) = app_handle.emit("wifi-state-changed", payload) {
            log::error!("Failed to emit wifi-state-changed event: {}", e);
        }
        log::debug!("WiFi state: ssid={:?}, active={}", ssid, active);
    }
}

// ──────────────────────────── Polling fallback ──────────────────────────────

fn polling_loop(
    config: &Arc<Mutex<AppConfig>>,
    running: &Arc<AtomicBool>,
    app_handle: &AppHandle,
    reconcile_first: bool,
) {
    let mut state = PollingState {
        last: None,
        reconcile_first,
    };

    while running.load(Ordering::Relaxed) {
        polling_pass(&mut state, detect_current_ssid, |ssid| {
            emit_observation(config, app_handle, ssid);
        });

        // Sleep 15 seconds in 250 ms increments so we can react to stop() quickly.
        let total = Duration::from_secs(15);
        let step = Duration::from_millis(250);
        let mut elapsed = Duration::ZERO;
        while elapsed < total && running.load(Ordering::Relaxed) {
            thread::sleep(step);
            elapsed += step;
        }
    }
}

// ─────────────────── Event-driven path (non-macOS stub) ─────────────────────

enum EventLoopResult {
    // Non-Linux/macOS stubs only return Poll.
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    Stopped,
    Poll {
        reconcile_first: bool,
    },
}

fn polling_observation_should_emit(
    last: Option<&str>,
    current: Option<&str>,
    reconcile_first: bool,
) -> bool {
    reconcile_first || current != last
}

struct PollingState {
    last: Option<String>,
    reconcile_first: bool,
}

fn polling_pass<D, E>(state: &mut PollingState, mut detect: D, mut emit: E)
where
    D: FnMut() -> Option<String>,
    E: FnMut(Option<&str>),
{
    let current = detect();
    if polling_observation_should_emit(
        state.last.as_deref(),
        current.as_deref(),
        state.reconcile_first,
    ) {
        emit(current.as_deref());
    }
    state.last = current;
    state.reconcile_first = false;
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn try_event_driven_loop(
    _config: &Arc<Mutex<AppConfig>>,
    _running: &Arc<AtomicBool>,
    _app_handle: &AppHandle,
) -> EventLoopResult {
    EventLoopResult::Poll {
        reconcile_first: false,
    }
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
struct EventState {
    last: Option<String>,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn publish_observation<E: FnMut(Option<&str>)>(
    state: &mut EventState,
    observed: Option<String>,
    mut emit: E,
) {
    state.last = observed.clone();
    emit(observed.as_deref());
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn periodic_pass<D: FnMut() -> Option<String>, E: FnMut(Option<&str>)>(
    state: &mut EventState,
    mut detect: D,
    mut emit: E,
) {
    let current = detect();
    if current != state.last {
        emit(current.as_deref());
    }
    state.last = current;
}
