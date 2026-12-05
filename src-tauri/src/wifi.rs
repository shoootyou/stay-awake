//! WiFi SSID detection and monitoring for auto-activation.
//!
//! On macOS 26+, uses CoreWLAN via raw Objective-C FFI (corewlan_bridge.m)
//! with Location Services authorization. Falls back to `networksetup` CLI
//! for older macOS versions.
//!
//! The [`WifiMonitor`] uses SCDynamicStore (event-driven) on macOS, falling
//! back to a polling loop on failure or on non-macOS platforms.

use crate::config::{AppConfig, AppMode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tauri::AppHandle;
use tauri::Emitter;

// ── CoreWLAN bridge FFI (compiled from corewlan_bridge.m) ──────────────────
#[cfg(target_os = "macos")]
extern "C" {
    fn corewlan_location_status() -> i32;
    fn corewlan_request_location();
    fn corewlan_current_ssid() -> *const std::ffi::c_char;
    fn corewlan_free_string(s: *const std::ffi::c_char);
}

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
        let status = unsafe { corewlan_location_status() };
        LocationStatus::from(status)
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
    unsafe {
        corewlan_request_location();
    }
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
    // Sync adapter over zbus 6's async API. The async event loop calls `*_async` directly: a
    // nested `block_on` panics inside a runtime.
    #[cfg(target_os = "linux")]
    {
        tauri::async_runtime::block_on(get_networkmanager_status_async())
    }
    #[cfg(not(target_os = "linux"))]
    {
        NetworkManagerStatus::NotApplicable
    }
}

#[cfg(target_os = "linux")]
async fn get_networkmanager_status_async() -> NetworkManagerStatus {
    networkmanager_status_within(BUS_TIMEOUT).await
}

/// An unresponsive bus counts as no bus: `Unavailable` after `limit`.
#[cfg(target_os = "linux")]
async fn networkmanager_status_within(limit: Duration) -> NetworkManagerStatus {
    bounded(
        limit,
        "NetworkManager status check",
        async {
            let Ok(conn) = zbus::Connection::system().await else {
                return NetworkManagerStatus::Unavailable;
            };
            if nm_available_from(nm_bus_name_present(&conn).await) {
                NetworkManagerStatus::Available
            } else {
                NetworkManagerStatus::Unavailable
            }
        },
        NetworkManagerStatus::Unavailable,
    )
    .await
}

/// How long one D-Bus exchange (connect, authenticate and its method calls) may take before it
/// counts as failed, so an unresponsive bus cannot block a command or `stop()` forever.
#[cfg(target_os = "linux")]
const BUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Await `fut` for at most `limit`; on timeout log it and return `on_timeout`.
#[cfg(target_os = "linux")]
async fn bounded<T>(
    limit: Duration,
    what: &str,
    fut: impl std::future::Future<Output = T>,
    on_timeout: T,
) -> T {
    tokio::time::timeout(limit, fut).await.unwrap_or_else(|_| {
        log::warn!(
            "WifiMonitor: {what} timed out after {limit:?}; treating the bus as unavailable"
        );
        on_timeout
    })
}

/// Parse the output of `networksetup -getairportnetwork en0`.
/// Returns the SSID if connected, or `None` if disconnected or unrecognised.
#[cfg(target_os = "macos")]
fn parse_ssid_output(output: &str) -> Option<String> {
    // Expected: "Current Wi-Fi Network: MySSID\n"
    // Disconnected: "You are not associated with an AirPort network.\n"
    output
        .strip_prefix("Current Wi-Fi Network: ")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Detect the current WiFi SSID.
/// On macOS 26+, uses CoreWLAN (requires Location Services authorization).
/// Falls back to networksetup CLI if CoreWLAN returns nil.
pub fn detect_current_ssid() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        // Only attempt CoreWLAN when Location Services is authorized.
        // If not authorized, fall through directly to the networksetup fallback
        // to avoid a potential hang or silent failure in the FFI call.
        if get_location_status() == LocationStatus::Authorized {
            let ssid_ptr = unsafe { corewlan_current_ssid() };
            if !ssid_ptr.is_null() {
                let ssid = unsafe { std::ffi::CStr::from_ptr(ssid_ptr) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { corewlan_free_string(ssid_ptr) };
                if !ssid.is_empty() {
                    return Some(ssid);
                }
            }
        } else {
            log::debug!(
                "detect_current_ssid: Location Services not authorized ({:?}) \
                 — skipping CoreWLAN, using networksetup fallback",
                get_location_status()
            );
        }

        // Fallback to networksetup (works on macOS 12–25 without Location Services)
        let output = std::process::Command::new("networksetup")
            .args(["-getairportnetwork", "en0"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_ssid_output(&stdout)
    }

    // Sync adapter, see `get_networkmanager_status`.
    #[cfg(target_os = "linux")]
    {
        tauri::async_runtime::block_on(detect_current_ssid_async())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
async fn detect_current_ssid_async() -> Option<String> {
    detect_ssid_within(BUS_TIMEOUT).await
}

#[cfg(target_os = "linux")]
async fn detect_ssid_within(limit: Duration) -> Option<String> {
    bounded(
        limit,
        "SSID detection",
        async {
            let conn = zbus::Connection::system().await.ok()?;
            ssid_from(&conn).await
        },
        None,
    )
    .await
}

/// Read the SSID of the first WiFi device's active access point over `conn`.
#[cfg(target_os = "linux")]
async fn ssid_from(conn: &zbus::Connection) -> Option<String> {
    let wifi_path = find_wifi_device_path(conn).await?;
    ssid_of_device(conn, &wifi_path).await
}

/// Read the SSID of `wifi_path`'s active access point. `None` when disconnected, or when the
/// SSID is empty (a hidden network).
#[cfg(target_os = "linux")]
async fn ssid_of_device(
    conn: &zbus::Connection,
    wifi_path: &zbus::OwnedObjectPath,
) -> Option<String> {
    use zbus::{OwnedObjectPath, Proxy};

    let wireless_proxy = Proxy::new(conn, NM_SERVICE, wifi_path.as_str(), NM_WIRELESS_IFACE)
        .await
        .ok()?;
    let active_ap: OwnedObjectPath = wireless_proxy
        .get_property("ActiveAccessPoint")
        .await
        .ok()?;
    if is_disconnected_ap_path(active_ap.as_str()) {
        return None;
    }
    let ap_proxy = Proxy::new(conn, NM_SERVICE, active_ap.as_str(), NM_AP_IFACE)
        .await
        .ok()?;
    let ssid_bytes: Vec<u8> = ap_proxy.get_property("Ssid").await.ok()?;
    Some(String::from_utf8_lossy(&ssid_bytes).into_owned()).filter(|ssid| !ssid.is_empty())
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

// ─────────────── Event-driven path (Linux NetworkManager D-Bus) ─────────────
//
// Uses async `zbus` on Tauri's Tokio runtime against NetworkManager's system-bus D-Bus surface.
// NM is present on effectively every Ubuntu/Fedora desktop; on systems without it,
// `try_event_driven_loop` returns `Poll` (bus name absent) and the caller falls back to polling,
// which also returns `None` from `detect_current_ssid()` since the Linux block above shares the
// same NM-absence check. See RFC 048 D1 for the accepted-risk rationale (NetworkManager-only
// reactive WiFi).

#[cfg(target_os = "linux")]
const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
#[cfg(target_os = "linux")]
const NM_DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
#[cfg(target_os = "linux")]
const NM_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
#[cfg(target_os = "linux")]
const NM_AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
#[cfg(target_os = "linux")]
const NM_PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
/// `DeviceType` enum value for WiFi devices, per the NetworkManager D-Bus API spec.
#[cfg(target_os = "linux")]
const NM_DEVICE_TYPE_WIFI: u32 = 2;

/// The D-Bus object path NetworkManager uses to represent "no active access point" — the root
/// path is never a real `AccessPoint` object, so it serves as the disconnected sentinel.
/// Extracted as a pure predicate (mirroring the macOS `parse_ssid_output` precedent) so it's
/// unit-testable without a live D-Bus connection.
#[cfg(target_os = "linux")]
fn is_disconnected_ap_path(path: &str) -> bool {
    path == "/"
}

/// Decide whether a periodic re-check (`Option<String>` freshly read vs. the last-known value)
/// represents an SSID change that should be emitted. Pure comparison extracted from the
/// periodic pass of `run_signal_loop` so the "did it change" decision is unit-testable without a
/// live D-Bus connection — mirrors the macOS `try_event_driven_loop`'s inline
/// `current != last_ssid` check, just named and seamed for Linux's periodic safety-net re-check.
#[cfg(all(test, target_os = "linux"))]
fn ssid_changed(current: &Option<String>, last: &Option<String>) -> bool {
    current != last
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

/// Pure decision function over whether NetworkManager's well-known bus name is currently owned
/// on the system bus. Mirrors the `xdotool_present_from` seam pattern (`platform/linux.rs`,
/// D3a): the caller performs the real D-Bus `NameHasOwner` check and passes in the resulting
/// `bool`, keeping the decision itself unit-testable without a real system bus connection.
#[cfg(target_os = "linux")]
fn nm_available_from(has_bus_name: bool) -> bool {
    has_bus_name
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq)]
enum MonitorExit {
    Stopped,
    PathStale,
    Disconnected,
}

#[cfg(target_os = "linux")]
fn monitor_exit_uses_polling_fallback(reason: MonitorExit) -> bool {
    matches!(reason, MonitorExit::PathStale | MonitorExit::Disconnected)
}

/// Check whether NetworkManager's well-known bus name is currently owned on the system bus.
/// Returns `false` if the system bus itself is unreachable (treated the same as NM being
/// absent — either way, the WiFi feature is unavailable).
#[cfg(target_os = "linux")]
async fn nm_bus_name_present(conn: &zbus::Connection) -> bool {
    use zbus::fdo::DBusProxy;
    use zbus::names::BusName;

    let Ok(dbus_proxy) = DBusProxy::new(conn).await else {
        return false;
    };
    let Ok(name) = BusName::try_from(NM_SERVICE) else {
        return false;
    };
    dbus_proxy.name_has_owner(name).await.unwrap_or(false)
}

/// Find the object path of the first NetworkManager device with `DeviceType == 2` (WiFi).
/// Returns `None` if NetworkManager is unavailable or no WiFi device is present.
#[cfg(target_os = "linux")]
async fn find_wifi_device_path(conn: &zbus::Connection) -> Option<zbus::OwnedObjectPath> {
    use zbus::{OwnedObjectPath, Proxy};

    let nm_proxy = Proxy::new(
        conn,
        NM_SERVICE,
        "/org/freedesktop/NetworkManager",
        NM_SERVICE,
    )
    .await
    .ok()?;
    let devices: Vec<OwnedObjectPath> = nm_proxy.get_property("AllDevices").await.ok()?;

    for device_path in devices {
        // A single un-constructible device proxy must not abort discovery of a WiFi device
        // later in the list — `continue` here mirrors the `DeviceType` read failure handling
        // directly below, rather than propagating `None` out of the whole function via `?`.
        let Ok(device_proxy) =
            Proxy::new(conn, NM_SERVICE, device_path.as_str(), NM_DEVICE_IFACE).await
        else {
            continue;
        };
        let Ok(device_type) = device_proxy.get_property::<u32>("DeviceType").await else {
            continue;
        };
        if device_type == NM_DEVICE_TYPE_WIFI {
            return Some(device_path);
        }
    }
    None
}

/// Run the `zbus`+NetworkManager event-driven loop on the current thread, on Tauri's Tokio
/// runtime. Returns [`EventLoopResult::Stopped`] if the loop ran until `running` went false, or
/// [`EventLoopResult::Poll`] if setup failed (system bus unreachable, NM bus name absent, no WiFi
/// device found) or the loop lost its signals or its device path (caller falls back to polling).
#[cfg(target_os = "linux")]
fn try_event_driven_loop(
    config: &Arc<Mutex<AppConfig>>,
    running: &Arc<AtomicBool>,
    app_handle: &AppHandle,
) -> EventLoopResult {
    tauri::async_runtime::block_on(event_loop(config, running, app_handle))
}

#[cfg(target_os = "linux")]
async fn event_loop(
    config: &Arc<Mutex<AppConfig>>,
    running: &Arc<AtomicBool>,
    app_handle: &AppHandle,
) -> EventLoopResult {
    use futures_util::stream;
    use zbus::{Connection, Proxy};

    let poll = || EventLoopResult::Poll {
        reconcile_first: false,
    };

    let conn = match Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            log::warn!("WifiMonitor: failed to connect to the D-Bus system bus: {e}");
            return poll();
        }
    };

    if !nm_available_from(nm_bus_name_present(&conn).await) {
        log::warn!(
            "WifiMonitor: NetworkManager is not available on the D-Bus system bus \
             (org.freedesktop.NetworkManager has no owner) — WiFi mode requires \
             NetworkManager on Linux; falling back to polling (which will also report no SSID)"
        );
        return poll();
    }

    let Some(wifi_path) = find_wifi_device_path(&conn).await else {
        log::warn!(
            "WifiMonitor: no WiFi device found via NetworkManager — falling back to polling"
        );
        return poll();
    };

    let device_proxy =
        match Proxy::new(&conn, NM_SERVICE, wifi_path.as_str(), NM_DEVICE_IFACE).await {
            Ok(p) => p,
            Err(e) => {
                log::warn!("WifiMonitor: failed to create Device proxy: {e}");
                return poll();
            }
        };
    let state_signals = match device_proxy.receive_signal("StateChanged").await {
        Ok(s) => s,
        Err(e) => {
            log::warn!("WifiMonitor: failed to subscribe to Device.StateChanged: {e}");
            return poll();
        }
    };

    let props_proxy =
        match Proxy::new(&conn, NM_SERVICE, wifi_path.as_str(), NM_PROPERTIES_IFACE).await {
            Ok(p) => p,
            Err(e) => {
                log::warn!("WifiMonitor: failed to create Properties proxy: {e}");
                return poll();
            }
        };
    let props_signals = match props_proxy
        .receive_signal_with_args("PropertiesChanged", &[(0, NM_WIRELESS_IFACE)])
        .await
    {
        Ok(s) => s,
        Err(e) => {
            log::warn!("WifiMonitor: failed to subscribe to Wireless PropertiesChanged: {e}");
            return poll();
        }
    };

    log::info!("WifiMonitor: zbus/NetworkManager event loop active");

    let exit_reason = run_signal_loop(
        stream::select(state_signals, props_signals),
        &wifi_path,
        running,
        Duration::from_secs(1),
        detect_current_ssid_async,
        // One fresh connection for the path and the SSID: a method call on `conn` would wait
        // on a signal stream that is not being polled while the loop awaits it.
        || {
            bounded(
                BUS_TIMEOUT,
                "periodic device check",
                async {
                    let fresh = Connection::system().await.ok()?;
                    let path = find_wifi_device_path(&fresh).await?;
                    let ssid = ssid_of_device(&fresh, &path).await;
                    Some((path, ssid))
                },
                None,
            )
        },
        |ssid| emit_observation(config, app_handle, ssid),
    )
    .await;

    // The signal streams were moved into the loop and dropped with it, which deregisters their
    // match rules; closing the connection ends the socket reader task.
    drop((device_proxy, props_proxy));
    if let Err(e) = conn.close().await {
        log::debug!("WifiMonitor: error closing D-Bus connection during shutdown: {e}");
    }

    if monitor_exit_uses_polling_fallback(exit_reason) {
        EventLoopResult::Poll {
            reconcile_first: true,
        }
    } else {
        EventLoopResult::Stopped
    }
}

/// The monitor loop over a merged signal stream: an initial probe, one probe per signal, and
/// every `PERIODIC_TICKS` ticks of elapsed time (signals or not) a safety net. `periodic`
/// re-resolves the device path and reads the SSID in one go; the match rules are path-scoped,
/// so a path that changed or vanished ends the loop with [`MonitorExit::PathStale`], and an
/// SSID that differs from the last one is emitted in case a signal was missed.
/// `signals` must be polled continuously, so `detect` and `periodic` must not make method calls
/// on the connection it belongs to.
#[cfg(target_os = "linux")]
async fn run_signal_loop<S, D, DF, P, PF, E>(
    mut signals: S,
    wifi_path: &zbus::OwnedObjectPath,
    running: &AtomicBool,
    tick: Duration,
    mut detect: D,
    mut periodic: P,
    mut emit: E,
) -> MonitorExit
where
    S: futures_util::Stream + Unpin,
    D: FnMut() -> DF,
    DF: std::future::Future<Output = Option<String>>,
    P: FnMut() -> PF,
    PF: std::future::Future<Output = Option<(zbus::OwnedObjectPath, Option<String>)>>,
    E: FnMut(Option<&str>),
{
    use futures_util::StreamExt;
    use tokio::time::Instant;

    const PERIODIC_TICKS: u32 = 5;
    let period = tick * PERIODIC_TICKS;

    let mut state = EventState { last: None };
    publish_observation(&mut state, detect().await, &mut emit);

    let mut next_periodic = Instant::now() + period;
    while running.load(Ordering::Relaxed) {
        match tokio::time::timeout(tick, signals.next()).await {
            Ok(Some(_)) => publish_observation(&mut state, detect().await, &mut emit),
            Err(_elapsed) => {}
            Ok(None) => {
                // Every signal source ended (e.g. the connection dropped): nothing to wait on.
                return if running.load(Ordering::Relaxed) {
                    MonitorExit::Disconnected
                } else {
                    MonitorExit::Stopped
                };
            }
        }

        if Instant::now() < next_periodic {
            continue;
        }
        match periodic().await {
            Some((current_path, current)) if current_path == *wifi_path => {
                let previous = state.last.clone();
                periodic_pass(
                    &mut state,
                    || current.clone(),
                    |ssid| {
                        log::debug!(
                            "WiFi periodic check: SSID changed {:?} → {:?}",
                            previous,
                            ssid
                        );
                        emit(ssid);
                    },
                );
            }
            _ => {
                log::warn!(
                    "WifiMonitor: WiFi device path changed or disappeared \
                     (NetworkManager restart or device removal) — falling back to polling"
                );
                return MonitorExit::PathStale;
            }
        }
        next_periodic = Instant::now() + period;
    }
    MonitorExit::Stopped
}

// ─────────────── Event-driven path (macOS SCDynamicStore) ───────────────────
//
// We use raw FFI against the SystemConfiguration and CoreFoundation frameworks
// directly, rather than the `system-configuration` crate.  The reason: that
// crate pins `core-foundation ^0.9`, but our project already depends on
// `core-foundation 0.10` (pulled in by `core-graphics 0.24`).  The two
// versions have incompatible wrapper types (`CFRunLoopSource`, `CFArray`, …),
// so using the high-level crate would produce type errors that cannot be
// resolved without changing unrelated platform code.  Raw FFI is the correct
// pragmatic fix — the ABI never changes.

#[cfg(target_os = "macos")]
mod sc_sys {
    use std::ffi::c_void;

    // ── Basic CF scalar types ──────────────────────────────────────────────
    pub type CFIndex = isize;
    pub type CFTimeInterval = f64;
    pub type Boolean = u8;
    pub type CFStringEncoding = u32;

    /// UTF-8 encoding constant for `CFStringCreateWithCString`.
    pub const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

    // ── Opaque CF / SC object types ────────────────────────────────────────
    #[repr(C)]
    pub struct __CFRunLoop(c_void);
    pub type CFRunLoopRef = *mut __CFRunLoop;

    #[repr(C)]
    pub struct __CFRunLoopSource(c_void);
    pub type CFRunLoopSourceRef = *mut __CFRunLoopSource;

    #[repr(C)]
    pub struct __CFString(c_void);
    pub type CFStringRef = *const __CFString;

    #[repr(C)]
    pub struct __CFArray(c_void);
    pub type CFArrayRef = *const __CFArray;

    #[repr(C)]
    pub struct __SCDynamicStore(c_void);
    pub type SCDynamicStoreRef = *mut __SCDynamicStore;

    // ── SCDynamicStore callback ────────────────────────────────────────────

    /// Nullable C function pointer for the SCDynamicStore change callback.
    pub type SCDynamicStoreCallBack =
        Option<unsafe extern "C" fn(SCDynamicStoreRef, CFArrayRef, *mut c_void)>;

    /// Context passed to `SCDynamicStoreCreate`.
    #[repr(C)]
    pub struct SCDynamicStoreContext {
        pub version: CFIndex,
        pub info: *mut c_void,
        pub retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        pub release: Option<unsafe extern "C" fn(*const c_void)>,
        pub copy_description: Option<unsafe extern "C" fn(*const c_void) -> CFStringRef>,
    }

    // ── CoreFoundation framework bindings ─────────────────────────────────

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        /// Pass this to CF allocation functions to use the default allocator
        /// (equivalent to passing `NULL`; in practice `NULL` also works fine).
        #[allow(dead_code)]
        pub static kCFAllocatorDefault: *const c_void;

        /// The run-loop mode constant for the default mode.
        pub static kCFRunLoopDefaultMode: CFStringRef;

        /// Standard CF retain/release callbacks for arrays of CF objects.
        /// Declared as `u8` so we can take its address without caring about
        /// the internal struct layout.
        pub static kCFTypeArrayCallBacks: u8;

        pub fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const u8,
            encoding: CFStringEncoding,
        ) -> CFStringRef;

        pub fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            num_values: CFIndex,
            call_backs: *const u8,
        ) -> CFArrayRef;

        pub fn CFRunLoopGetCurrent() -> CFRunLoopRef;

        pub fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);

        pub fn CFRunLoopRunInMode(
            mode: CFStringRef,
            seconds: CFTimeInterval,
            return_after_source_handled: Boolean,
        ) -> i32;

        pub fn CFRelease(cf: *const c_void);
    }

    // ── SystemConfiguration framework bindings ────────────────────────────

    #[link(name = "SystemConfiguration", kind = "framework")]
    extern "C" {
        pub fn SCDynamicStoreCreate(
            allocator: *const c_void,
            name: CFStringRef,
            callout: SCDynamicStoreCallBack,
            context: *mut SCDynamicStoreContext,
        ) -> SCDynamicStoreRef;

        pub fn SCDynamicStoreSetNotificationKeys(
            store: SCDynamicStoreRef,
            keys: CFArrayRef,
            patterns: CFArrayRef,
        ) -> Boolean;

        pub fn SCDynamicStoreCreateRunLoopSource(
            allocator: *const c_void,
            store: SCDynamicStoreRef,
            order: CFIndex,
        ) -> CFRunLoopSourceRef;
    }
}

/// Context data shared between the event-driven loop and the SC callback.
/// Heap-allocated and passed as a raw `*mut c_void` through the C boundary.
#[cfg(target_os = "macos")]
struct WifiCallbackData {
    config: Arc<Mutex<AppConfig>>,
    app_handle: AppHandle,
    state: std::cell::RefCell<EventState>,
}

/// SAFETY: `WifiCallbackData` is only accessed on the single monitor thread
/// that owns the run loop, so no data race can occur.
#[cfg(target_os = "macos")]
unsafe impl Send for WifiCallbackData {}

/// Raw C callback invoked by SCDynamicStore when watched keys change.
#[cfg(target_os = "macos")]
unsafe extern "C" fn wifi_change_callback(
    _store: sc_sys::SCDynamicStoreRef,
    _changed_keys: sc_sys::CFArrayRef,
    info: *mut std::ffi::c_void,
) {
    if info.is_null() {
        return;
    }
    // SAFETY: `info` was cast from `&WifiCallbackData` that lives for the
    // entire duration of `try_event_driven_loop` (guaranteed by the loop
    // structure — we only release the store after the run loop exits).
    let data = &*(info as *const WifiCallbackData);
    let observed = detect_current_ssid();
    let Ok(mut state) = data.state.try_borrow_mut() else {
        log::debug!("WifiMonitor: skipped reentrant SCDynamicStore callback");
        return;
    };
    publish_observation(&mut state, observed, |ssid| {
        emit_observation(&data.config, &data.app_handle, ssid);
    });
}

/// Try to run an SCDynamicStore-based event loop on the current thread.
/// Returns `true` if the loop ran to completion (i.e. `running` went false),
/// or `false` if setup failed (caller should fall back to polling).
#[cfg(target_os = "macos")]
fn try_event_driven_loop(
    config: &Arc<Mutex<AppConfig>>,
    running: &Arc<AtomicBool>,
    app_handle: &AppHandle,
) -> EventLoopResult {
    use sc_sys::*;
    use std::ffi::c_void;

    // ── Callback data (lives for the full duration of this function) ──────
    let callback_data = WifiCallbackData {
        config: Arc::clone(config),
        app_handle: app_handle.clone(),
        state: std::cell::RefCell::new(EventState { last: None }),
    };
    let mut context = SCDynamicStoreContext {
        version: 0,
        info: &callback_data as *const WifiCallbackData as *mut c_void,
        retain: None,
        release: None,
        copy_description: None,
    };

    // ── Create the SCDynamicStore ─────────────────────────────────────────
    let store_name = b"stay-awake-wifi\0";
    let name_cf = unsafe {
        CFStringCreateWithCString(
            std::ptr::null(),
            store_name.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if name_cf.is_null() {
        log::error!("CFStringCreateWithCString failed for store name");
        return EventLoopResult::Poll {
            reconcile_first: false,
        };
    }

    let store = unsafe {
        SCDynamicStoreCreate(
            std::ptr::null(),
            name_cf,
            Some(wifi_change_callback),
            &mut context,
        )
    };
    unsafe { CFRelease(name_cf as *const c_void) };

    if store.is_null() {
        log::error!("SCDynamicStoreCreate returned null");
        return EventLoopResult::Poll {
            reconcile_first: false,
        };
    }

    // ── Register notification keys ────────────────────────────────────────
    // Watch keys: empty (we don't care about exact key values, only patterns).
    let keys_array = unsafe {
        CFArrayCreate(
            std::ptr::null(),
            std::ptr::null(),
            0,
            &kCFTypeArrayCallBacks as *const u8,
        )
    };

    // Pattern matches any AirPort interface state change.
    let pattern_str = b"State:/Network/Interface/.*/AirPort\0";
    let pattern_cf = unsafe {
        CFStringCreateWithCString(
            std::ptr::null(),
            pattern_str.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    let patterns_array = if !pattern_cf.is_null() {
        let val = pattern_cf as *const c_void;
        unsafe {
            CFArrayCreate(
                std::ptr::null(),
                &val as *const *const c_void,
                1,
                &kCFTypeArrayCallBacks as *const u8,
            )
        }
    } else {
        std::ptr::null()
    };

    let registered = !keys_array.is_null()
        && !patterns_array.is_null()
        && unsafe { SCDynamicStoreSetNotificationKeys(store, keys_array, patterns_array) != 0 };

    if !keys_array.is_null() {
        unsafe { CFRelease(keys_array as *const c_void) };
    }
    if !pattern_cf.is_null() {
        unsafe { CFRelease(pattern_cf as *const c_void) };
    }
    if !patterns_array.is_null() {
        unsafe { CFRelease(patterns_array as *const c_void) };
    }

    if !registered {
        log::error!("SCDynamicStoreSetNotificationKeys failed");
        unsafe { CFRelease(store as *const c_void) };
        return EventLoopResult::Poll {
            reconcile_first: false,
        };
    }

    // ── Attach store to the current thread's run loop ─────────────────────
    let source = unsafe { SCDynamicStoreCreateRunLoopSource(std::ptr::null(), store, 0) };
    if source.is_null() {
        log::error!("SCDynamicStoreCreateRunLoopSource returned null");
        unsafe { CFRelease(store as *const c_void) };
        return EventLoopResult::Poll {
            reconcile_first: false,
        };
    }

    let run_loop = unsafe { CFRunLoopGetCurrent() };
    unsafe { CFRunLoopAddSource(run_loop, source, kCFRunLoopDefaultMode) };

    log::info!("WifiMonitor: SCDynamicStore event loop active");

    // Initial probe so the frontend gets state immediately on startup.
    let Ok(mut state) = callback_data.state.try_borrow_mut() else {
        log::error!("WifiMonitor: callback state unexpectedly unavailable during initial probe");
        unsafe {
            CFRelease(source as *const c_void);
            CFRelease(store as *const c_void);
        }
        return EventLoopResult::Poll {
            reconcile_first: false,
        };
    };
    publish_observation(&mut state, detect_current_ssid(), |ssid| {
        emit_observation(config, app_handle, ssid);
    });
    drop(state);

    // ── Run loop — 1 s slices so we can react to stop() quickly ──────────
    // Also poll every POLL_INTERVAL_SECS to catch missed SC events (macOS 26+).
    const POLL_INTERVAL_SECS: u32 = 5;
    let mut ticks: u32 = 0;

    while running.load(Ordering::Relaxed) {
        // Returns after the timeout or after processing a source (our callback).
        unsafe {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0);
        }
        ticks += 1;
        if ticks >= POLL_INTERVAL_SECS {
            ticks = 0;
            let Ok(mut state) = callback_data.state.try_borrow_mut() else {
                log::debug!("WifiMonitor: skipped periodic check while callback is active");
                continue;
            };
            let previous = state.last.clone();
            periodic_pass(&mut state, detect_current_ssid, |ssid| {
                log::debug!(
                    "WiFi periodic check: SSID changed {:?} → {:?}",
                    previous,
                    ssid
                );
                emit_observation(config, app_handle, ssid);
            });
        }
    }

    // ── Cleanup ───────────────────────────────────────────────────────────
    unsafe {
        CFRelease(source as *const c_void);
        CFRelease(store as *const c_void);
    }

    EventLoopResult::Stopped
}

// ───────────────────────────────── Tests ───────────────────────────────────

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn parse_connected_ssid() {
        assert_eq!(
            parse_ssid_output("Current Wi-Fi Network: OfficeWiFi\n"),
            Some("OfficeWiFi".to_string())
        );
    }

    #[test]
    fn parse_disconnected() {
        assert_eq!(
            parse_ssid_output("You are not associated with an AirPort network.\n"),
            None
        );
    }

    #[test]
    fn parse_empty_output() {
        assert_eq!(parse_ssid_output(""), None);
    }

    #[test]
    fn parse_ssid_with_spaces() {
        assert_eq!(
            parse_ssid_output("Current Wi-Fi Network: My Home Network\n"),
            Some("My Home Network".to_string())
        );
    }
}

/// @spec-handoff
/// @interface fn monitor_exit_uses_polling_fallback(reason: MonitorExit) -> bool
/// @behavior
/// - `Stopped` returns `false`, so `try_event_driven_loop` returns `true` without polling.
/// - `PathStale` and `Disconnected` return `true`, so it returns `false` and polls.
///
/// @see try_event_driven_loop
///
/// E16b must call `monitor_exit_uses_polling_fallback` from the Linux loop's exit path.
///
/// ## `is_disconnected_ap_path`
///
/// ```
/// fn is_disconnected_ap_path(path: &str) -> bool
/// ```
///
/// Pure predicate mirroring the macOS `parse_ssid_output` precedent: NetworkManager represents
/// "no active access point" as the D-Bus object path `"/"` (the root path is never a real
/// `AccessPoint` object). `detect_current_ssid()` calls this on the `ActiveAccessPoint` property
/// value before attempting to read `AccessPoint.Ssid`, returning `None` early when it's `true`.
///
/// Behavior:
/// - `"/"` → `true` (disconnected sentinel).
/// - Any other non-empty path (e.g. `"/org/freedesktop/NetworkManager/AccessPoint/22"`) →
///   `false`.
/// - `""` (empty string, never actually emitted by NM but defensively covered) → `false` — only
///   the exact sentinel `"/"` counts as disconnected.
///
/// ## SSID byte-array decode (inline in `detect_current_ssid`, tested here via
/// `String::from_utf8_lossy` directly — no separate helper needed since it's a single stdlib
/// call)
///
/// NetworkManager's `AccessPoint.Ssid` property is D-Bus type `ay` (raw byte array), not `s`
/// (string) — SSIDs are not guaranteed valid UTF-8. Decoding uses `String::from_utf8_lossy`,
/// matching the existing macOS path's `CStr::to_string_lossy` semantics: valid UTF-8 bytes
/// decode losslessly, and any invalid byte sequence is replaced with `U+FFFD` (lossy
/// replacement) rather than panicking or returning an `Err`.
///
/// ## `nm_available_from`
///
/// ```
/// fn nm_available_from(has_bus_name: bool) -> bool
/// ```
///
/// Pure decision function mirroring the `xdotool_present_from` seam pattern established in
/// `platform/linux.rs` for D3a: the caller performs the real D-Bus `NameHasOwner` check against
/// `org.freedesktop.NetworkManager` and passes in the resulting `bool`, keeping the "is NM
/// available" decision itself unit-testable without a real system bus connection. Identity
/// function today (`has_bus_name` in, same value out) — kept as a named seam rather than
/// inlined so the decision point has one place to grow additional signals later (e.g. also
/// checking `WirelessEnabled`) without every call site needing to change.
///
/// Behavior:
/// - `true` (NM bus name is owned) → `true` (NM available).
/// - `false` (bus name absent — system bus reachable but NetworkManager isn't running/installed)
///   → `false` (NM unavailable).
///
/// ## `ssid_changed`
///
/// ```
/// fn ssid_changed(current: &Option<String>, last: &Option<String>) -> bool
/// ```
///
/// Pure comparison extracted from the periodic safety-net re-check of `run_signal_loop` (HIGH #1 remediation), mirroring the macOS branch's inline
/// `current != last_ssid` check. Kept as a named seam so the "did the SSID change" decision is
/// unit-testable without a live D-Bus connection or a real WiFi adapter.
///
/// Behavior:
/// - Both `None` (disconnected, still disconnected) → `false` (no change).
/// - `None` → `Some(ssid)` (connected after being disconnected) → `true`.
/// - `Some(ssid)` → `None` (disconnected after being connected) → `true`.
/// - `Some(a)` → `Some(a)` (same SSID) → `false`.
/// - `Some(a)` → `Some(b)` where `a != b` (roamed to a different network) → `true`.
#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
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
    fn ssid_bytes_decode_valid_utf8() {
        let raw: Vec<u8> = b"OfficeWiFi".to_vec();
        assert_eq!(String::from_utf8_lossy(&raw), "OfficeWiFi");
    }

    #[test]
    fn ssid_bytes_decode_non_utf8_is_lossy_not_panic() {
        // 0xFF is not a valid UTF-8 continuation/start byte on its own.
        let raw: Vec<u8> = vec![b'A', b'B', 0xFF, b'C'];
        let decoded = String::from_utf8_lossy(&raw);
        // Lossy decode replaces the invalid byte with U+FFFD rather than panicking.
        assert!(decoded.contains('\u{FFFD}'));
        assert!(decoded.starts_with("AB"));
        assert!(decoded.ends_with('C'));
    }

    #[test]
    fn disconnected_sentinel_path_is_detected() {
        assert!(is_disconnected_ap_path("/"));
    }

    #[test]
    fn real_access_point_path_is_not_disconnected() {
        assert!(!is_disconnected_ap_path(
            "/org/freedesktop/NetworkManager/AccessPoint/22"
        ));
    }

    #[test]
    fn empty_path_is_not_the_disconnected_sentinel() {
        // Defensive: NM never actually emits "", but only the exact "/" sentinel counts.
        assert!(!is_disconnected_ap_path(""));
    }

    #[test]
    fn nm_available_from_true_when_bus_name_present() {
        assert!(nm_available_from(true));
    }

    #[test]
    fn nm_available_from_false_when_bus_name_absent() {
        assert!(!nm_available_from(false));
    }

    #[test]
    fn monitor_exit_keeps_stopped_successful_and_path_stale_on_polling() {
        assert!(!monitor_exit_uses_polling_fallback(MonitorExit::Stopped));
        assert!(monitor_exit_uses_polling_fallback(MonitorExit::PathStale));
    }

    #[test]
    fn monitor_exit_uses_polling_when_signal_forwarding_disconnects() {
        assert!(monitor_exit_uses_polling_fallback(
            MonitorExit::Disconnected
        ));
    }

    #[test]
    fn ssid_changed_false_when_both_none() {
        assert!(!ssid_changed(&None, &None));
    }

    #[test]
    fn ssid_changed_true_when_connecting_from_disconnected() {
        assert!(ssid_changed(&Some("OfficeWiFi".to_string()), &None));
    }

    #[test]
    fn ssid_changed_true_when_disconnecting_from_connected() {
        assert!(ssid_changed(&None, &Some("OfficeWiFi".to_string())));
    }

    #[test]
    fn ssid_changed_false_when_same_ssid() {
        assert!(!ssid_changed(
            &Some("OfficeWiFi".to_string()),
            &Some("OfficeWiFi".to_string())
        ));
    }

    #[test]
    fn ssid_changed_true_when_roamed_to_different_ssid() {
        assert!(ssid_changed(
            &Some("HomeWiFi".to_string()),
            &Some("OfficeWiFi".to_string())
        ));
    }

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
        let mut observations =
            [Some("OfficeWiFi"), Some("OfficeWiFi"), Some("OfficeWiFi")].into_iter();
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

    // ── Mock NetworkManager on a peer-to-peer D-Bus connection ─────────────────────────────
    //
    // A `UnixStream` pair carries a real D-Bus conversation between two in-process
    // connections, so the zbus code runs without a system bus or a NetworkManager.

    mod mock {
        use std::os::unix::net::UnixStream;
        use zbus::connection::Builder;
        use zbus::object_server::SignalEmitter;
        use zbus::{interface, Connection, Guid, OwnedObjectPath};

        pub const AP_PATH: &str = "/org/freedesktop/NetworkManager/AccessPoint/1";

        pub fn path(p: &str) -> OwnedObjectPath {
            OwnedObjectPath::try_from(p).unwrap()
        }

        pub struct Manager(pub Vec<&'static str>);

        #[interface(name = "org.freedesktop.NetworkManager")]
        impl Manager {
            #[zbus(property)]
            fn all_devices(&self) -> Vec<OwnedObjectPath> {
                self.0.iter().map(|p| path(p)).collect()
            }
        }

        pub struct Device(pub u32);

        #[interface(name = "org.freedesktop.NetworkManager.Device")]
        impl Device {
            #[zbus(property)]
            fn device_type(&self) -> u32 {
                self.0
            }

            #[zbus(signal)]
            pub async fn state_changed(
                emitter: &SignalEmitter<'_>,
                new_state: u32,
                old_state: u32,
                reason: u32,
            ) -> zbus::Result<()>;
        }

        pub struct Wireless(pub &'static str);

        #[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
        impl Wireless {
            #[zbus(property)]
            fn active_access_point(&self) -> OwnedObjectPath {
                path(self.0)
            }
        }

        pub struct AccessPoint(pub Vec<u8>);

        #[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
        impl AccessPoint {
            #[zbus(property)]
            fn ssid(&self) -> Vec<u8> {
                self.0.clone()
            }
        }

        /// Serve `devices` (path, `DeviceType`) with the first device's wireless object pointing
        /// at `active_ap`, which carries `ssid`. Returns (server, client).
        pub async fn pair(
            devices: &[(&'static str, u32)],
            active_ap: &'static str,
            ssid: &[u8],
        ) -> (Connection, Connection) {
            let (a, b) = UnixStream::pair().unwrap();
            let mut server = Builder::unix_stream(a)
                .server(Guid::generate())
                .p2p()
                .serve_at(
                    "/org/freedesktop/NetworkManager",
                    Manager(devices.iter().map(|d| d.0).collect()),
                )
                .serve_at(AP_PATH, AccessPoint(ssid.to_vec()));
            for (device_path, kind) in devices {
                server = server
                    .serve_at(*device_path, Device(*kind))
                    .serve_at(*device_path, Wireless(active_ap));
            }
            let client = Builder::unix_stream(b).p2p();
            let (server, client) = futures_util::future::try_join(server.build(), client.build())
                .await
                .unwrap();
            (server, client)
        }
    }

    use mock::path;

    const ETH: (&str, u32) = ("/org/freedesktop/NetworkManager/Devices/1", 1);
    const WIFI: (&str, u32) = ("/org/freedesktop/NetworkManager/Devices/2", 2);

    #[tokio::test(flavor = "multi_thread")]
    async fn find_wifi_device_path_picks_the_wifi_device() {
        let (_server, client) = mock::pair(&[ETH, WIFI], "/", b"").await;
        assert_eq!(find_wifi_device_path(&client).await, Some(path(WIFI.0)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn find_wifi_device_path_is_none_without_a_wifi_device() {
        let (_server, client) = mock::pair(&[ETH], "/", b"").await;
        assert_eq!(find_wifi_device_path(&client).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ssid_from_reads_the_active_access_point() {
        let (_server, client) = mock::pair(&[ETH, WIFI], mock::AP_PATH, b"OfficeWiFi").await;
        assert_eq!(ssid_from(&client).await.as_deref(), Some("OfficeWiFi"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ssid_from_is_none_when_no_access_point_is_active() {
        let (_server, client) = mock::pair(&[ETH, WIFI], "/", b"OfficeWiFi").await;
        assert_eq!(ssid_from(&client).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ssid_from_decodes_non_utf8_lossily() {
        let (_server, client) = mock::pair(&[WIFI], mock::AP_PATH, &[b'A', 0xFF, b'C']).await;
        assert_eq!(ssid_from(&client).await.as_deref(), Some("A\u{FFFD}C"));
    }

    /// Subscribe the two signals `event_loop` merges, on a mock client connection.
    async fn merged_signals(
        client: &zbus::Connection,
    ) -> impl futures_util::Stream<Item = zbus::Message> + Unpin {
        let device = zbus::Proxy::new(client, NM_SERVICE, WIFI.0, NM_DEVICE_IFACE)
            .await
            .unwrap();
        let props = zbus::Proxy::new(client, NM_SERVICE, WIFI.0, NM_PROPERTIES_IFACE)
            .await
            .unwrap();
        futures_util::stream::select(
            device.receive_signal("StateChanged").await.unwrap(),
            props
                .receive_signal_with_args("PropertiesChanged", &[(0, NM_WIRELESS_IFACE)])
                .await
                .unwrap(),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closing_the_connection_ends_the_merged_signal_stream() {
        use futures_util::StreamExt;

        let (_server, client) = mock::pair(&[WIFI], "/", b"").await;
        let mut signals = merged_signals(&client).await;

        client.close().await.unwrap();
        let next = tokio::time::timeout(Duration::from_secs(5), signals.next())
            .await
            .expect("closing the connection must end the stream");
        assert!(next.is_none());
    }

    const TICK: Duration = Duration::from_millis(10);

    /// What `periodic` reports: the device path and the SSID read over one connection.
    type Periodic = Option<(zbus::OwnedObjectPath, Option<String>)>;

    fn same_device(ssid: Option<&str>) -> Periodic {
        Some((path(WIFI.0), ssid.map(str::to_owned)))
    }

    /// Run `run_signal_loop` with synchronous `detect` and `periodic` stand-ins and a 5 s bound.
    async fn drive<S: futures_util::Stream + Unpin>(
        signals: S,
        running: &AtomicBool,
        detect: impl FnMut() -> Option<String>,
        periodic: impl FnMut() -> Periodic,
        emitted: &mut Vec<Option<String>>,
    ) -> MonitorExit {
        drive_at(TICK, signals, running, detect, periodic, emitted).await
    }

    async fn drive_at<S: futures_util::Stream + Unpin>(
        tick: Duration,
        signals: S,
        running: &AtomicBool,
        mut detect: impl FnMut() -> Option<String>,
        mut periodic: impl FnMut() -> Periodic,
        emitted: &mut Vec<Option<String>>,
    ) -> MonitorExit {
        tokio::time::timeout(
            Duration::from_secs(5),
            run_signal_loop(
                signals,
                &path(WIFI.0),
                running,
                tick,
                || std::future::ready(detect()),
                || std::future::ready(periodic()),
                |ssid| emitted.push(ssid.map(str::to_owned)),
            ),
        )
        .await
        .expect("the loop must exit on its own")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn signal_loop_detects_and_emits_on_a_real_signal() {
        let (server, client) = mock::pair(&[WIFI], "/", b"").await;
        let signals = merged_signals(&client).await;
        let iface = server
            .object_server()
            .interface::<_, mock::Device>(WIFI.0)
            .await
            .unwrap();
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();
        let detected = std::cell::Cell::new(0);

        // Only `detect` counts: a periodic pass that races the signal on a slow runner reads
        // an unchanged SSID, emits nothing and leaves the count alone.
        let loop_fut = drive(
            signals,
            &running,
            || {
                detected.set(detected.get() + 1);
                Some("net".to_string())
            },
            || same_device(Some("net")),
            &mut emitted,
        );
        let signal_fut = async {
            mock::Device::state_changed(iface.signal_emitter(), 100, 90, 0)
                .await
                .unwrap();
        };
        // The loop only exits through `running`, flipped once the signal has been probed.
        let stop_fut = async {
            while detected.get() < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            running.store(false, Ordering::SeqCst);
        };
        let (exit, _, _) = tokio::join!(loop_fut, signal_fut, stop_fut);

        assert_eq!(exit, MonitorExit::Stopped);
        assert_eq!(
            emitted,
            vec![Some("net".to_string()); 2],
            "one initial probe, one probe for the signal"
        );
    }

    #[tokio::test]
    async fn signal_loop_stops_within_a_tick_of_running_going_false() {
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();
        let started = std::time::Instant::now();

        let exit = drive(
            futures_util::stream::pending::<()>(),
            &running,
            || {
                running.store(false, Ordering::SeqCst);
                None
            },
            || same_device(None),
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::Stopped);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(emitted, vec![None], "the initial probe still publishes");
    }

    #[tokio::test]
    async fn signal_loop_reports_disconnected_when_the_signals_end_while_running() {
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();

        let exit = drive(
            futures_util::stream::empty::<()>(),
            &running,
            || Some("net".to_string()),
            || same_device(Some("net")),
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::Disconnected);
    }

    #[tokio::test]
    async fn signal_loop_reports_stopped_when_the_signals_end_after_stop() {
        let running = AtomicBool::new(false);
        let mut emitted = Vec::new();

        let exit = drive(
            futures_util::stream::empty::<()>(),
            &running,
            || Some("net".to_string()),
            || same_device(Some("net")),
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::Stopped);
    }

    #[tokio::test]
    async fn signal_loop_reports_a_changed_device_path_after_the_periodic_interval() {
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();
        let mut checked = 0;
        let started = std::time::Instant::now();

        let exit = drive(
            futures_util::stream::pending::<()>(),
            &running,
            || Some("net".to_string()),
            || {
                checked += 1;
                Some((path("/org/freedesktop/NetworkManager/Devices/9"), None))
            },
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::PathStale);
        assert_eq!(
            checked, 1,
            "the first periodic pass already finds the path stale"
        );
        assert!(
            started.elapsed() >= TICK * 5,
            "the path is only checked every fifth tick"
        );
        assert_eq!(emitted, vec![Some("net".to_string())]);
    }

    #[tokio::test]
    async fn signal_loop_reports_a_vanished_device_path() {
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();

        let exit = drive(
            futures_util::stream::pending::<()>(),
            &running,
            || None,
            || None,
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::PathStale);
    }

    #[tokio::test]
    async fn signal_loop_periodic_pass_emits_nothing_when_the_ssid_is_unchanged() {
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();
        let mut checked = 0;

        let exit = drive(
            futures_util::stream::pending::<()>(),
            &running,
            || Some("net".to_string()),
            || {
                checked += 1;
                if checked == 2 {
                    running.store(false, Ordering::SeqCst);
                }
                same_device(Some("net"))
            },
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::Stopped);
        assert_eq!(checked, 2);
        assert_eq!(
            emitted,
            vec![Some("net".to_string())],
            "only the initial probe"
        );
    }

    #[tokio::test]
    async fn signal_loop_periodic_pass_emits_a_changed_ssid() {
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();

        let exit = drive(
            futures_util::stream::pending::<()>(),
            &running,
            || Some("net1".to_string()),
            || {
                running.store(false, Ordering::SeqCst);
                same_device(Some("net2"))
            },
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::Stopped);
        assert_eq!(
            emitted,
            vec![Some("net1".to_string()), Some("net2".to_string())]
        );
    }

    #[tokio::test]
    async fn signal_loop_periodic_pass_runs_on_time_while_signals_keep_arriving() {
        // A signal every 2 ms never lets a 10 ms tick time out, so a pass counted in timeouts
        // would never run.
        let steady = Box::pin(futures_util::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(2)).await;
            Some(((), ()))
        }));
        let running = AtomicBool::new(true);
        let mut emitted = Vec::new();
        let started = std::time::Instant::now();

        let exit = drive(
            steady,
            &running,
            || Some("net".to_string()),
            || None,
            &mut emitted,
        )
        .await;

        assert_eq!(exit, MonitorExit::PathStale);
        assert!(started.elapsed() >= TICK * 5);
        assert!(
            emitted.len() > 2,
            "the signals themselves kept being published"
        );
    }

    /// Points `DBUS_SYSTEM_BUS_ADDRESS` at a test address for its lifetime, serialised across
    /// tests, and restores the variable (and removes the socket) when dropped, panic included.
    struct SystemBus {
        _serial: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
        socket: Option<(std::os::unix::net::UnixListener, std::path::PathBuf)>,
    }

    impl SystemBus {
        const VAR: &'static str = "DBUS_SYSTEM_BUS_ADDRESS";

        fn lock() -> (
            std::sync::MutexGuard<'static, ()>,
            Option<std::ffi::OsString>,
        ) {
            static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            (serial, std::env::var_os(Self::VAR))
        }

        /// No bus listens at the address.
        fn absent() -> Self {
            let (_serial, previous) = Self::lock();
            std::env::set_var(Self::VAR, "unix:path=/nonexistent/stay-awake-test");
            Self {
                _serial,
                previous,
                socket: None,
            }
        }

        /// A socket accepts connections and never answers: an unresponsive dbus-daemon.
        fn unresponsive() -> Self {
            let (_serial, previous) = Self::lock();
            let socket_path = std::env::temp_dir().join(format!(
                "stay-awake-hung-bus-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
            std::env::set_var(Self::VAR, format!("unix:path={}", socket_path.display()));
            Self {
                _serial,
                previous,
                socket: Some((listener, socket_path)),
            }
        }
    }

    impl Drop for SystemBus {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(Self::VAR, value),
                None => std::env::remove_var(Self::VAR),
            }
            if let Some((_listener, socket_path)) = self.socket.take() {
                let _ = std::fs::remove_file(socket_path);
            }
        }
    }

    #[test]
    fn system_bus_guard_restores_the_variable_when_a_test_panics() {
        let panicked = std::panic::catch_unwind(|| {
            let _bus = SystemBus::absent();
            panic!("a test body failing while the guard is alive");
        });

        assert!(panicked.is_err());
        // Taking the guard again proves the unwind released the serialising lock, and its
        // `previous` is what the failed guard left in the variable.
        let again = SystemBus::absent();
        assert_ne!(
            again.previous.as_deref(),
            std::env::var_os(SystemBus::VAR).as_deref(),
            "the failed guard must not leave its own address behind"
        );
    }

    #[test]
    fn sync_adapters_do_not_panic_off_the_runtime_workers_and_find_no_bus() {
        let _bus = SystemBus::absent();
        let adapters = || (detect_current_ssid(), get_networkmanager_status());

        let from_blocking_pool = tauri::async_runtime::block_on(async {
            tauri::async_runtime::spawn_blocking(adapters)
                .await
                .unwrap()
        });
        let from_plain_thread = thread::spawn(adapters).join().unwrap();

        let expected = (None, NetworkManagerStatus::Unavailable);
        assert_eq!(from_blocking_pool, expected);
        assert_eq!(from_plain_thread, expected);
    }

    #[test]
    fn an_unresponsive_bus_counts_as_no_bus_after_the_timeout() {
        let _bus = SystemBus::unresponsive();
        let limit = Duration::from_millis(100);
        let started = std::time::Instant::now();

        let (ssid, status) = tauri::async_runtime::block_on(async {
            (
                detect_ssid_within(limit).await,
                networkmanager_status_within(limit).await,
            )
        });

        assert_eq!(ssid, None);
        assert_eq!(status, NetworkManagerStatus::Unavailable);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ssid_from_is_none_for_an_empty_hidden_ssid() {
        let (_server, client) = mock::pair(&[WIFI], mock::AP_PATH, b"").await;
        assert_eq!(ssid_from(&client).await, None);
    }

    // ── Live-verification test against a real NetworkManager D-Bus ───────────────────────────
    //
    // It requires a running `NetworkManager` on the system D-Bus with at least one WiFi device
    // (`DeviceType == 2`). It is `#[ignore]`d so a plain `cargo test` never depends on host
    // D-Bus/NM state; run it with `cargo test -- --ignored` on a host with NetworkManager.

    /// `find_wifi_device_path` resolves to a real, currently-present WiFi device path on a live
    /// system, and calling it twice in a row is stable (same device, same path) absent an
    /// actual NM restart/device removal — i.e. the staleness branch in `run_signal_loop`'s
    /// periodic re-check is not a false positive on a healthy system.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires a live NetworkManager D-Bus + WiFi device"]
    async fn find_wifi_device_path_is_stable_on_a_healthy_live_system() {
        let conn = zbus::Connection::system()
            .await
            .expect("system bus should be reachable in this environment");
        let first = find_wifi_device_path(&conn).await;
        assert!(
            first.is_some(),
            "expected a live WiFi device on this host — verify with \
             `busctl --system get-property .../Devices/N ... DeviceType` == 2"
        );
        let second = find_wifi_device_path(&conn).await;
        assert_eq!(
            first, second,
            "device path should be stable across two immediate re-resolutions absent a real \
             NM restart or device removal"
        );
    }
}
