//! Linux backend: NetworkManager over the D-Bus system bus, with async `zbus`.

// ─────────────── Event-driven path (Linux NetworkManager D-Bus) ─────────────
//
// Uses async `zbus` on Tauri's Tokio runtime against NetworkManager's system-bus D-Bus surface.
// NM is present on effectively every Ubuntu/Fedora desktop; on systems without it,
// `try_event_driven_loop` returns `Poll` (bus name absent) and the caller falls back to polling,
// which also returns `None` from `detect_current_ssid()` since it shares the same NM-absence
// check. See RFC 048 D1 for the accepted-risk rationale (NetworkManager-only
// reactive WiFi).

use super::{
    emit_observation, periodic_pass, publish_observation, EventLoopResult, EventState,
    NetworkManagerStatus,
};
use crate::config::AppConfig;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::AppHandle;

const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
const NM_DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NM_PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
/// `DeviceType` enum value for WiFi devices, per the NetworkManager D-Bus API spec.
const NM_DEVICE_TYPE_WIFI: u32 = 2;

/// The D-Bus object path NetworkManager uses to represent "no active access point" — the root
/// path is never a real `AccessPoint` object, so it serves as the disconnected sentinel.
/// Extracted as a pure predicate (mirroring the macOS `parse_ssid_output` precedent) so it's
/// unit-testable without a live D-Bus connection.
fn is_disconnected_ap_path(path: &str) -> bool {
    path == "/"
}

/// Decide whether a periodic re-check (`Option<String>` freshly read vs. the last-known value)
/// represents an SSID change that should be emitted. Pure comparison extracted from the
/// periodic pass of `run_signal_loop` so the "did it change" decision is unit-testable without a
/// live D-Bus connection — mirrors the macOS `try_event_driven_loop`'s inline
/// `current != last_ssid` check, just named and seamed for Linux's periodic safety-net re-check.
#[cfg(test)]
fn ssid_changed(current: &Option<String>, last: &Option<String>) -> bool {
    current != last
}

pub(super) fn get_networkmanager_status() -> NetworkManagerStatus {
    // Sync adapter over zbus 6's async API. The async event loop calls `*_async` directly: a
    // nested `block_on` panics inside a runtime.
    tauri::async_runtime::block_on(get_networkmanager_status_async())
}

async fn get_networkmanager_status_async() -> NetworkManagerStatus {
    networkmanager_status_within(BUS_TIMEOUT).await
}

/// An unresponsive bus counts as no bus: `Unavailable` after `limit`.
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
const BUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Await `fut` for at most `limit`; on timeout log it and return `on_timeout`.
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

pub(super) fn detect_current_ssid() -> Option<String> {
    // Sync adapter, see `get_networkmanager_status`.
    tauri::async_runtime::block_on(detect_current_ssid_async())
}

async fn detect_current_ssid_async() -> Option<String> {
    detect_ssid_within(BUS_TIMEOUT).await
}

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
async fn ssid_from(conn: &zbus::Connection) -> Option<String> {
    let wifi_path = find_wifi_device_path(conn).await?;
    ssid_of_device(conn, &wifi_path).await
}

/// Read the SSID of `wifi_path`'s active access point. `None` when disconnected, or when the
/// SSID is empty (a hidden network).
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

/// Pure decision function over whether NetworkManager's well-known bus name is currently owned
/// on the system bus. Mirrors the `xdotool_present_from` seam pattern (`platform/linux.rs`,
/// D3a): the caller performs the real D-Bus `NameHasOwner` check and passes in the resulting
/// `bool`, keeping the decision itself unit-testable without a real system bus connection.
fn nm_available_from(has_bus_name: bool) -> bool {
    has_bus_name
}

#[derive(Debug, PartialEq)]
enum MonitorExit {
    Stopped,
    PathStale,
    Disconnected,
}

fn monitor_exit_uses_polling_fallback(reason: MonitorExit) -> bool {
    matches!(reason, MonitorExit::PathStale | MonitorExit::Disconnected)
}

/// Check whether NetworkManager's well-known bus name is currently owned on the system bus.
/// Returns `false` if the system bus itself is unreachable (treated the same as NM being
/// absent — either way, the WiFi feature is unavailable).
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
pub(super) fn try_event_driven_loop(
    config: &Arc<Mutex<AppConfig>>,
    running: &Arc<AtomicBool>,
    app_handle: &AppHandle,
) -> EventLoopResult {
    tauri::async_runtime::block_on(event_loop(config, running, app_handle))
}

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
                    "WifiMonitor: WiFi device path changed, disappeared or the bus did not \
                     answer (NetworkManager restart, device removal or an unresponsive bus) — \
                     falling back to polling"
                );
                return MonitorExit::PathStale;
            }
        }
        next_periodic = Instant::now() + period;
    }
    MonitorExit::Stopped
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
/// Pure comparison extracted from the periodic safety-net re-check of `run_signal_loop`
/// (HIGH #1 remediation), mirroring the macOS branch's inline `current != last_ssid` check.
/// Kept as a named seam so the "did the SSID change" decision is unit-testable without a live
/// D-Bus connection or a real WiFi adapter.
///
/// Behavior:
/// - Both `None` (disconnected, still disconnected) → `false` (no change).
/// - `None` → `Some(ssid)` (connected after being disconnected) → `true`.
/// - `Some(ssid)` → `None` (disconnected after being connected) → `true`.
/// - `Some(a)` → `Some(a)` (same SSID) → `false`.
/// - `Some(a)` → `Some(b)` where `a != b` (roamed to a different network) → `true`.
#[cfg(test)]
mod tests;
