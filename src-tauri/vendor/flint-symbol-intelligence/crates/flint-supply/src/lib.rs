pub mod host {
    use async_trait::async_trait;
    use flint_core::{ErrorCode, Steer};
    use serde::{Deserialize, Serialize};
    use std::path::PathBuf;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "camelCase")]
    pub struct HostError {
        pub code: String,
        pub message: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "camelCase")]
    pub enum AuthorizationRequest {
        FileRead { execution_id: String, path: PathBuf },
        FileWrite { execution_id: String, path: PathBuf },
        FileDelete { execution_id: String, path: PathBuf },
        NetworkConnect { execution_id: String, url: String },
        ExternalProcess { execution_id: String, command: String, executable: PathBuf, cwd: PathBuf },
        ArchiveExpand { execution_id: String, source: PathBuf, destination: PathBuf },
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "camelCase")]
    pub enum PolicyDecision {
        Allow,
        Deny { code: ErrorCode, reason: String, steer: Option<Steer> },
    }

    #[async_trait]
    pub trait PolicyEngine: Send + Sync {
        async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError>;
        fn policy_metadata(&self) -> Option<serde_json::Value> { None }
    }
}
#[path = "../../flint-runtime/src/archive.rs"]
mod archive;
#[path = "../../flint-runtime/src/filesystem.rs"]
mod filesystem;
#[path = "../../flint-runtime/src/fetch.rs"]
mod fetch;
pub mod installer;
pub mod symbol_supply;

mod policy {
    use std::path::Path;
    pub(crate) fn identity_starts_with(path: &Path, root: &Path) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            fn fold(unit: u16) -> u16 { if (65..=90).contains(&unit) { unit + 32 } else { unit } }
            let mut parts = path.components();
            root.components().all(|expected| parts.next().map(|actual|
                actual.as_os_str().encode_wide().map(fold).eq(expected.as_os_str().encode_wide().map(fold))).unwrap_or(false))
        }
        #[cfg(not(windows))]
        { path.starts_with(root) }
    }
}

mod process {
    use std::path::{Path, PathBuf};
    #[path = "../../../flint-runtime/src/process/component_lock.rs"]
    pub mod component_lock;
    pub fn host_execution_form(path: &Path) -> PathBuf {
        if !cfg!(windows) { return path.to_path_buf(); }
        let raw = path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        match raw.strip_prefix(r"\\?\") {
            Some(rest) => PathBuf::from(rest),
            None => path.to_path_buf(),
        }
    }
}
mod symbol_host {
    pub use crate::installer::ComponentInstaller;
}
