//! The runtime's symbol-component host: safe installation through the
//! existing effect choke points (fetch, archive, filesystem), native install
//! locks, immutable markers, drift verification, repair, and removal.

use flint_symbols::{
    SpawnedSymbolProcess, SymbolError, SymbolErrorCode, SymbolProcessControl,
    SymbolProcessSpec, SymbolProcessSupervisor,
};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeSymbolProcessSupervisor;

struct RuntimeSymbolProcessControl {
    process: Mutex<crate::process::OwnedProcess>,
}

#[async_trait::async_trait]
impl SymbolProcessControl for RuntimeSymbolProcessControl {
    async fn wait(&self) -> Result<i32, SymbolError> {
        self.process.lock().await.wait_mut().await.map_err(process_error)
    }

    async fn terminate(&self) -> Result<(), SymbolError> {
        self.process.lock().await.terminate().await.map_err(process_error)
    }
}

#[async_trait::async_trait]
impl SymbolProcessSupervisor for RuntimeSymbolProcessSupervisor {
    async fn spawn_language_server(
        &self,
        spec: &SymbolProcessSpec,
    ) -> Result<SpawnedSymbolProcess, SymbolError> {
        let mut process = crate::process::spawn_owned(&crate::process::ProcessSpec {
            executable: spec.executable.clone(),
            args: spec.args.iter().map(std::ffi::OsString::from).collect(),
            cwd: crate::process::host_execution_form(&spec.working_directory),
            environment: spec
                .environment
                .iter()
                .map(|(key, value)| (std::ffi::OsString::from(key), std::ffi::OsString::from(value)))
                .collect(),
            stdin: crate::process::ProcessStdin::Closed,
        })
        .map_err(process_error)?;
        let stdin = process.stdin_mut().take().ok_or_else(|| missing_pipe("stdin"))?;
        let stdout = process.stdout_mut().take().ok_or_else(|| missing_pipe("stdout"))?;
        let stderr = process.stderr_mut().take().ok_or_else(|| missing_pipe("stderr"))?;
        Ok(SpawnedSymbolProcess {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            control: Arc::new(RuntimeSymbolProcessControl {
                process: Mutex::new(process),
            }),
        })
    }
}

fn process_error(error: flint_core::FlintError) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ServerStartFailed, error.message)
}

fn missing_pipe(name: &str) -> SymbolError {
    SymbolError::new(
        SymbolErrorCode::ServerStartFailed,
        format!("owned language server omitted its {name} pipe"),
    )
}

pub use flint_supply::installer::{ComponentInstaller, component_archive_limits, component_digest, rust_payload_prefixes, unpack};
