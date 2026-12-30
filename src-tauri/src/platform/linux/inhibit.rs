//! Sleep inhibition through a `systemd-inhibit` child process.

use crate::platform::PowerInhibitor;
use std::process::{Child, Command};

/// Linux power-sleep inhibitor using `systemd-inhibit`.
///
/// Spawns `systemd-inhibit --what=idle ... sleep infinity` as a child process.
/// Killing the child releases the inhibition lock.
pub struct LinuxPowerInhibitor {
    child: Option<Child>,
}

impl LinuxPowerInhibitor {
    pub fn new() -> Self {
        Self { child: None }
    }
}

impl PowerInhibitor for LinuxPowerInhibitor {
    fn inhibit_sleep(&mut self, reason: &str) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }

        let child = Command::new("systemd-inhibit")
            .args([
                "--what=idle",
                "--who=stay-awake",
                &format!("--why={}", reason),
                "sleep",
                "infinity",
            ])
            .spawn()
            .map_err(|e| format!("Failed to spawn systemd-inhibit: {}", e))?;

        log::info!(
            "Sleep inhibition activated via systemd-inhibit (pid: {})",
            child.id()
        );
        self.child = Some(child);
        Ok(())
    }

    fn release(&mut self) -> Result<(), String> {
        if let Some(child) = self.child.as_mut() {
            if child
                .try_wait()
                .map_err(|e| format!("Failed to inspect systemd-inhibit process: {}", e))?
                .is_some()
            {
                self.child = None;
                return Ok(());
            }
            child
                .kill()
                .map_err(|e| format!("Failed to kill systemd-inhibit process: {}", e))?;
            child
                .wait()
                .map_err(|e| format!("Failed to wait on systemd-inhibit process: {}", e))?;
            self.child = None;
            log::info!("Sleep inhibition released");
        }
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for LinuxPowerInhibitor {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
