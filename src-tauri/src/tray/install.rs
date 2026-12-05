#[cfg(target_os = "linux")]
use super::native::is_appindicator_panic_message;

/// Under `panic = "abort"` (release profile), a missing
/// libayatana-appindicator3 causes an unavoidable abort inside
/// TrayIconBuilder::build(). This does NOT prevent the abort — it only
/// makes the failure actionable by naming the missing package on stderr
/// before the process goes down.
#[cfg(target_os = "linux")]
pub(crate) fn install_panic_hook() {
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous_hook(info);
        let message = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied());
        if let Some(message) = message {
            if is_appindicator_panic_message(message) {
                eprintln!(
                    "the system tray library is missing — install libayatana-appindicator3-1"
                );
            }
        }
    }));
}
