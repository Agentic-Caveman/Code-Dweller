//! Application ownership of the semantic service's maintenance task.
//! Starting this task never installs components or activates a language server.
use crate::{paths::CodeDwellerPaths, project_lsp_service::ProjectLspService};
use tauri::Manager;

pub(crate) fn component_state_root(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.data_root.join("flint-symbols")
}

pub(crate) struct ProjectLspMaintenance {
    task: tauri::async_runtime::JoinHandle<()>,
}

impl Drop for ProjectLspMaintenance {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn start(app: &tauri::AppHandle, paths: &CodeDwellerPaths) {
    let service = ProjectLspService::new(component_state_root(paths));
    app.manage(service.clone());
    let paths = paths.clone();
    let task = tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(error) = service.maintenance(&paths).await {
                eprintln!("[project-lsp] maintenance failed: {}", error.message);
            }
        }
    });
    app.manage(ProjectLspMaintenance { task });
}

pub(crate) fn shutdown(app: &tauri::AppHandle) {
    if let Some(maintenance) = app.try_state::<ProjectLspMaintenance>() {
        maintenance.task.abort();
    }
    if let Some(service) = app.try_state::<ProjectLspService>() {
        // Exit callbacks are synchronous. Bound graceful cleanup rather than
        // leaving an untracked fire-and-forget task after the app exits.
        let service = service.inner().clone();
        tauri::async_runtime::block_on(async move {
            match tokio::time::timeout(std::time::Duration::from_secs(10), service.shutdown()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => eprintln!("[project-lsp] shutdown failed: {}", error.message),
                Err(_) => eprintln!("[project-lsp] shutdown deadline exceeded"),
            }
        });
    }
}
