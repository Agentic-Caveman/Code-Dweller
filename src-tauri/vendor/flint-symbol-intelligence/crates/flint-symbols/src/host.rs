//! Host capability seams owned by flint-symbols.
//!
//! Upper layers implement these traits; the symbol engine only depends on
//! the trait surfaces defined here.

use crate::error::SymbolError;
use crate::document::VersionedFile;
use crate::evidence::{SymbolOperationEvidence, SymbolRuntimeEvent};
use async_trait::async_trait;
use flint_core::WorkspaceMutationEventV2;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

/// Read-only directory access used by bounded detection. Listing returns one
/// level; byte reads are capped by the caller so no source body can flow
/// through this seam.
#[async_trait]
pub trait SymbolWorkspaceTreeReader: Send + Sync {
    /// List one directory's entries (files and directories), deterministic order.
    async fn list_dir(
        &self,
        path: &Path,
    ) -> Result<Vec<(PathBuf, bool)>, SymbolError>;
    /// Read at most `max_bytes` of a file. Reading more is unnecessary for
    /// marker verification and forbidden for source bodies here.
    async fn read_capped(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, SymbolError>;
}

#[async_trait]
pub trait SymbolCapabilityResolver: Send + Sync {
    async fn capabilities(&self, language: crate::types::LanguageKey) -> Result<Vec<String>, SymbolError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolProcessSpec {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub working_directory: PathBuf,
    pub environment: BTreeMap<String, String>,
}

#[async_trait]
pub trait SymbolProcessControl: Send + Sync {
    async fn wait(&self) -> Result<i32, SymbolError>;
    async fn terminate(&self) -> Result<(), SymbolError>;
}

pub struct SpawnedSymbolProcess {
    pub stdin: Box<dyn AsyncWrite + Unpin + Send>,
    pub stdout: Box<dyn AsyncRead + Unpin + Send>,
    pub stderr: Box<dyn AsyncRead + Unpin + Send>,
    pub control: Arc<dyn SymbolProcessControl>,
}

#[async_trait]
pub trait SymbolProcessSupervisor: Send + Sync {
    async fn spawn_language_server(
        &self,
        spec: &SymbolProcessSpec,
    ) -> Result<SpawnedSymbolProcess, SymbolError>;
}

#[async_trait]
pub trait SymbolWorkspaceReader: Send + Sync {
    async fn read_versioned(&self, path: &Path) -> Result<VersionedFile, SymbolError>;
}

#[async_trait]
pub trait SymbolWorkspaceMutator: Send + Sync {
    async fn commit(
        &self,
        transaction: crate::rename::SymbolMutationTransaction,
    ) -> Result<crate::rename::SymbolMutationCommit, SymbolError>;
}

#[async_trait]
pub trait SymbolWorkspaceMutationSource: Send + Sync {
    async fn next_event(&mut self) -> Option<WorkspaceMutationEventV2>;
}

#[async_trait]
pub trait SymbolEvidenceSink: Send + Sync {
    async fn record(&self, evidence: SymbolOperationEvidence) -> Result<(), SymbolError>;
}

#[async_trait]
pub trait SymbolEventSink: Send + Sync {
    async fn emit(&self, event: SymbolRuntimeEvent) -> Result<(), SymbolError>;
}

#[async_trait]
pub trait SymbolClock: Send + Sync {
    fn now_millis(&self) -> u64;
}

#[async_trait]
pub trait SymbolInstaller: Send + Sync {
    async fn install(&self, component: &str) -> Result<PathBuf, SymbolError>;
}

#[async_trait]
pub trait SymbolApprovalRequester: Send + Sync {
    async fn request_approval(
        &self,
        request: crate::rename::SymbolApprovalRequest,
    ) -> Result<bool, SymbolError>;
}

#[async_trait]
pub trait SymbolApprovalControl: Send + Sync {
    async fn respond(&self, approval_id: &str, approved: bool) -> Result<(), SymbolError>;
}
