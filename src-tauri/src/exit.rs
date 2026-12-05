use crate::owner;
use tauri::Manager;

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
