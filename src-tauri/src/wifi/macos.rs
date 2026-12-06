//! macOS backend: CoreWLAN through an Objective-C bridge, SCDynamicStore for events.

use super::{
    emit_observation, periodic_pass, publish_observation, EventLoopResult, EventState,
    LocationStatus,
};
use crate::config::AppConfig;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

// ── CoreWLAN bridge FFI (compiled from corewlan_bridge.m) ──────────────────
extern "C" {
    fn corewlan_location_status() -> i32;
    fn corewlan_request_location();
    fn corewlan_current_ssid() -> *const std::ffi::c_char;
    fn corewlan_free_string(s: *const std::ffi::c_char);
}

/// Check the current Location Services authorization status.
pub(super) fn get_location_status() -> LocationStatus {
    let status = unsafe { corewlan_location_status() };
    LocationStatus::from(status)
}

/// Request Location Services "When In Use" authorization.
/// On macOS, this triggers the system permission dialog (only in bundled .app).
pub(super) fn request_location() {
    unsafe {
        corewlan_request_location();
    }
}

/// Parse the output of `networksetup -getairportnetwork en0`.
/// Returns the SSID if connected, or `None` if disconnected or unrecognised.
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
pub(super) fn detect_current_ssid() -> Option<String> {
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
struct WifiCallbackData {
    config: Arc<Mutex<AppConfig>>,
    app_handle: AppHandle,
    state: std::cell::RefCell<EventState>,
}

/// SAFETY: `WifiCallbackData` is only accessed on the single monitor thread
/// that owns the run loop, so no data race can occur.
unsafe impl Send for WifiCallbackData {}

/// Raw C callback invoked by SCDynamicStore when watched keys change.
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
pub(super) fn try_event_driven_loop(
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

#[cfg(test)]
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
