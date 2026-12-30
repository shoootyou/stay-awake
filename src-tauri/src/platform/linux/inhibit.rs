//! Sleep inhibition through two locks taken over D-Bus.
//!
//! GNOME reads `org.freedesktop.ScreenSaver` and ignores logind's `idle` lock; KDE, swayidle and
//! hypridle read logind's. Both end with the process: the kernel closes logind's file descriptor
//! and the bus drops the ScreenSaver cookie with its connection.

use crate::platform::PowerInhibitor;
use futures_util::future::join;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::time::Duration;
use zbus::{Connection, Proxy};

/// Shorter than the owner's shutdown wait, so a stalled bus cannot keep the app from quitting.
const BUS_TIMEOUT: Duration = Duration::from_secs(2);

/// Linux power-sleep inhibitor: holds whichever of the two locks could be taken.
pub struct LinuxPowerInhibitor {
    logind: Option<OwnedFd>,
    screensaver: Option<(Connection, u32)>,
}

impl LinuxPowerInhibitor {
    pub fn new() -> Self {
        Self {
            logind: None,
            screensaver: None,
        }
    }
}

// The trait is synchronous and its caller is the owner's plain thread, where `block_on` is safe.
impl PowerInhibitor for LinuxPowerInhibitor {
    fn inhibit_sleep(&mut self, reason: &str) -> Result<(), String> {
        if self.is_active() {
            return Ok(());
        }
        let (logind, screensaver) = tauri::async_runtime::block_on(join(
            bounded(BUS_TIMEOUT, take_logind(reason)),
            bounded(BUS_TIMEOUT, take_screensaver(reason)),
        ));
        (self.logind, self.screensaver) = keep_taken(logind, screensaver)?;
        log::info!(
            "Sleep inhibition activated (logind: {}, ScreenSaver: {})",
            self.logind.is_some(),
            self.screensaver.is_some()
        );
        Ok(())
    }

    fn release(&mut self) -> Result<(), String> {
        if !self.is_active() {
            return Ok(());
        }
        // Closing the descriptor is how logind's lock is released.
        self.logind = None;
        if let Some((connection, cookie)) = self.screensaver.take() {
            tauri::async_runtime::block_on(release_screensaver(connection, cookie));
        }
        log::info!("Sleep inhibition released");
        Ok(())
    }

    fn is_active(&self) -> bool {
        any_held(&self.logind, &self.screensaver)
    }
}

impl Drop for LinuxPowerInhibitor {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn any_held<L, S>(logind: &Option<L>, screensaver: &Option<S>) -> bool {
    logind.is_some() || screensaver.is_some()
}

/// Keep what was taken: each failure is logged, and only two of them fail the start.
fn keep_taken<L, S>(
    logind: Result<L, String>,
    screensaver: Result<S, String>,
) -> Result<(Option<L>, Option<S>), String> {
    let logind = logind.inspect_err(|e| log::warn!("logind idle inhibitor not taken: {e}"));
    let screensaver =
        screensaver.inspect_err(|e| log::warn!("ScreenSaver inhibitor not taken: {e}"));
    match (logind, screensaver) {
        (Err(logind), Err(screensaver)) => Err(format!(
            "no sleep inhibitor could be taken (logind: {logind}; ScreenSaver: {screensaver})"
        )),
        (logind, screensaver) => Ok((logind.ok(), screensaver.ok())),
    }
}

/// A bus exchange that does not answer within `limit` counts as failed.
async fn bounded<T>(
    limit: Duration,
    exchange: impl Future<Output = zbus::Result<T>>,
) -> Result<T, String> {
    match tokio::time::timeout(limit, exchange).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err(format!("no answer within {limit:?}")),
    }
}

/// The lock lasts as long as the returned descriptor is open, whatever happens to the connection.
async fn take_logind(reason: &str) -> zbus::Result<OwnedFd> {
    let connection = Connection::system().await?;
    let manager = Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let lock: zbus::OwnedFd = manager
        .call("Inhibit", &("idle", "stay-awake", reason, "block"))
        .await?;
    Ok(lock.into())
}

async fn screensaver_proxy(connection: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(
        connection,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
    )
    .await
}

/// The cookie lasts as long as the returned connection, so the caller holds both.
async fn take_screensaver(reason: &str) -> zbus::Result<(Connection, u32)> {
    let connection = Connection::session().await?;
    let cookie = screensaver_proxy(&connection)
        .await?
        .call("Inhibit", &("Stay Awake", reason))
        .await?;
    Ok((connection, cookie))
}

async fn release_screensaver(connection: Connection, cookie: u32) {
    let uninhibit = async {
        screensaver_proxy(&connection)
            .await?
            .call::<_, _, ()>("UnInhibit", &cookie)
            .await
    };
    if let Err(e) = bounded(BUS_TIMEOUT, uninhibit).await {
        log::warn!("ScreenSaver UnInhibit failed: {e}");
    }
    // Closing the connection drops the cookie even when `UnInhibit` failed.
    if let Err(e) = connection.close().await {
        log::warn!("failed to close the ScreenSaver D-Bus connection: {e}");
    }
}

// The ScreenSaver handle needs a live session bus: its release, and both D-Bus calls, are proved
// only by the lock test on a real desktop.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Read};
    use std::os::unix::net::UnixStream;

    /// A descriptor to hold as logind's lock, and the end that sees it close, as logind does.
    fn lock() -> (UnixStream, OwnedFd) {
        let (watcher, lock) = UnixStream::pair().expect("socket pair");
        watcher.set_nonblocking(true).expect("nonblocking watcher");
        (watcher, lock.into())
    }

    fn is_open(mut watcher: &UnixStream) -> bool {
        match watcher.read(&mut [0]) {
            Ok(0) => false,
            Err(e) if e.kind() == ErrorKind::WouldBlock => true,
            other => panic!("unexpected read from the watcher: {other:?}"),
        }
    }

    fn holding(lock: OwnedFd) -> LinuxPowerInhibitor {
        LinuxPowerInhibitor {
            logind: Some(lock),
            screensaver: None,
        }
    }

    #[test]
    fn a_start_keeps_whatever_was_taken() {
        let failed = || Err("refused".to_owned());

        assert_eq!(keep_taken(Ok(1), Ok(2)), Ok((Some(1), Some(2))));
        assert_eq!(
            keep_taken(Ok(1), failed() as Result<u8, _>),
            Ok((Some(1), None))
        );
        assert_eq!(
            keep_taken(failed() as Result<u8, _>, Ok(2)),
            Ok((None, Some(2)))
        );
    }

    #[test]
    fn a_start_with_nothing_taken_fails_with_both_reasons() {
        let error = keep_taken::<u8, u8>(Err("no logind".into()), Err("no ScreenSaver".into()))
            .expect_err("nothing was taken");

        assert!(error.contains("no logind"), "{error}");
        assert!(error.contains("no ScreenSaver"), "{error}");
    }

    #[test]
    fn one_held_lock_is_enough_to_be_active() {
        assert!(any_held(&Some(1), &Some(2)));
        assert!(any_held(&Some(1), &None::<u8>));
        assert!(any_held(&None::<u8>, &Some(2)));
        assert!(!any_held(&None::<u8>, &None::<u8>));
    }

    #[test]
    fn release_closes_the_logind_lock() {
        let (watcher, lock) = lock();
        let mut inhibitor = holding(lock);
        assert!(inhibitor.is_active());
        assert!(is_open(&watcher));

        inhibitor.release().expect("release succeeds");

        assert!(!is_open(&watcher));
        assert!(!inhibitor.is_active());
    }

    #[test]
    fn drop_closes_the_logind_lock() {
        let (watcher, lock) = lock();

        drop(holding(lock));

        assert!(!is_open(&watcher));
    }

    #[test]
    fn a_bus_that_never_answers_counts_as_failed() {
        let stalled = std::future::pending::<zbus::Result<()>>();

        let outcome = tauri::async_runtime::block_on(bounded(Duration::from_millis(10), stalled));

        assert!(outcome.is_err());
    }
}
