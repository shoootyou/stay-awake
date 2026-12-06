use super::*;
use std::thread;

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
