use crate::owner;
use tauri::Manager;

/// What an exit request does to the process.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExitAction {
    /// The owner already finished shutting down: let the process exit.
    Allow,
    /// An exit with no code is a window close: stay in the tray.
    PreventExit,
    /// An exit with a code waits for the owner to shut down, then exits with that code.
    RequestExit(i32),
    /// An exit with a code before the owner exists cannot be coordinated: stay running.
    RuntimeMissing,
}

pub(crate) fn exit_action(code: Option<i32>, runtime: Option<&owner::RuntimeHandle>) -> ExitAction {
    match (code, runtime) {
        (None, _) => ExitAction::PreventExit,
        (Some(_), Some(runtime)) if runtime.exit_ready() => ExitAction::Allow,
        (Some(code), Some(_)) => ExitAction::RequestExit(code),
        (Some(_), None) => ExitAction::RuntimeMissing,
    }
}

/// Applies the exit policy to Tauri's exit events.
pub(crate) fn on_run_event(app: &tauri::AppHandle, event: &tauri::RunEvent) {
    match event {
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            let runtime = app.try_state::<owner::RuntimeHandle>();
            match exit_action(*code, runtime.as_ref().map(|runtime| runtime.inner())) {
                ExitAction::Allow => {}
                ExitAction::PreventExit => api.prevent_exit(),
                ExitAction::RequestExit(code) => {
                    api.prevent_exit();
                    if let Err(error) = request_app_exit(app, code) {
                        log::error!("Failed to request app exit: {error}");
                    }
                }
                ExitAction::RuntimeMissing => {
                    api.prevent_exit();
                    log::error!("Exit requested before runtime initialization");
                }
            }
        }
        tauri::RunEvent::Exit
            if app
                .try_state::<owner::RuntimeHandle>()
                .is_some_and(|runtime| !runtime.exit_ready()) =>
        {
            log::error!("Application exited before runtime shutdown completed");
        }
        _ => {}
    }
}

pub(crate) fn request_app_exit(app: &tauri::AppHandle, code: i32) -> Result<(), String> {
    use owner::SHUTDOWN_TIMEOUT;

    let runtime = app
        .try_state::<owner::RuntimeHandle>()
        .ok_or_else(|| "runtime is not initialized".to_owned())?
        .inner()
        .clone();
    if !runtime.claim_exit_coordinator() {
        return Ok(());
    }
    let app = app.clone();
    let release_claim = runtime.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("stay-awake-exit".to_owned())
        .spawn(move || {
            let result = runtime.shutdown(SHUTDOWN_TIMEOUT);
            runtime.release_exit_coordinator();
            match result {
                Ok(()) => app.exit(code),
                Err(error) => log::error!("Runtime shutdown did not complete: {error}"),
            }
        })
    {
        release_claim.release_exit_coordinator();
        return Err(format!("failed to start exit coordinator: {error}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /*
     * @spec-handoff
     * @interface exit_action(code, runtime) -> ExitAction
     * @behavior
     *   - An exit request without a code keeps the app in the tray.
     *   - An exit request with a code waits for the owner unless it already finished.
     * @edge-cases
     *   - A coded request before the owner exists is refused, not allowed.
     */
    use super::*;
    use crate::config::AppConfig;
    use crate::runtime;
    use crate::test_support::SetupClock;
    use crate::tray::presentation::{TrayPresentation, TrayRoute};
    use crate::tray::route::TraySink;
    use crate::{i18n, owner};
    use std::sync::{Arc, Mutex};

    struct IdleBackend;

    impl runtime::EngineBackend for IdleBackend {
        fn start(&mut self) -> Result<(), String> {
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            Ok(())
        }

        fn is_active(&self) -> bool {
            false
        }

        fn set_jiggle_policy(&mut self, _: runtime::JigglePolicy) {}
    }

    struct QuietSink;

    impl TraySink for QuietSink {
        fn publish(&mut self, _: TrayRoute, _: &TrayPresentation) -> Result<(), String> {
            Ok(())
        }
    }

    fn spawn_owner() -> owner::RuntimeHandle {
        owner::RuntimeHandle::spawn(owner::OwnerStart {
            config: Arc::new(Mutex::new(AppConfig::default())),
            bundle: Arc::new(Mutex::new(i18n::create_bundle("en"))),
            clock: Arc::new(SetupClock),
            backend_factory: Box::new(|_, _| Box::new(IdleBackend)),
            sink: Box::new(QuietSink),
        })
        .expect("test owner spawns")
    }

    #[test]
    fn an_exit_without_a_code_stays_in_the_tray_whatever_the_owner_state() {
        let running = spawn_owner();
        let finished = spawn_owner();
        finished
            .shutdown(owner::SHUTDOWN_TIMEOUT)
            .expect("test owner shuts down");

        assert_eq!(exit_action(None, None), ExitAction::PreventExit);
        assert_eq!(exit_action(None, Some(&running)), ExitAction::PreventExit);
        assert_eq!(exit_action(None, Some(&finished)), ExitAction::PreventExit);

        running
            .shutdown(owner::SHUTDOWN_TIMEOUT)
            .expect("test owner shuts down");
    }

    #[test]
    fn a_coded_exit_waits_for_a_running_owner_and_keeps_the_code() {
        let running = spawn_owner();

        assert_eq!(
            exit_action(Some(0), Some(&running)),
            ExitAction::RequestExit(0)
        );
        assert_eq!(
            exit_action(Some(3), Some(&running)),
            ExitAction::RequestExit(3)
        );

        running
            .shutdown(owner::SHUTDOWN_TIMEOUT)
            .expect("test owner shuts down");
    }

    #[test]
    fn a_coded_exit_is_allowed_once_the_owner_has_shut_down() {
        let finished = spawn_owner();
        finished
            .shutdown(owner::SHUTDOWN_TIMEOUT)
            .expect("test owner shuts down");

        assert_eq!(exit_action(Some(3), Some(&finished)), ExitAction::Allow);
    }

    #[test]
    fn a_coded_exit_before_the_owner_exists_is_refused() {
        assert_eq!(exit_action(Some(1), None), ExitAction::RuntimeMissing);
    }
}
