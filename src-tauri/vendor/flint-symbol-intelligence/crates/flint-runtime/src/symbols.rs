//! Feature-gated project-owned Symbol Intelligence runtime plane.

use crate::host::{EvidenceSink, EventSink, RuntimeEvent};
use crate::project::ProjectLease;
use crate::symbol_host::RuntimeSymbolProcessSupervisor;
use crate::symbol_transaction::{RuntimeSymbolWorkspaceReader, SymbolTransactionMutator};
use async_trait::async_trait;
use flint_core::{CanonicalProjectIdentity, WorkspaceMutationEventV2};
use flint_symbols::{
    BatchResult, ComponentArtifactProvider, DetectionResult, FindReferencesRequest,
    FindSymbolRequest, LanguageKey, LanguageSessionConfig,
    OverviewRequest, ReferenceLocation, RenameSymbolRequest, SessionServices,
    SymbolApprovalControl, SymbolApprovalRequest, SymbolApprovalRequester, SymbolCancellation,
    SymbolError, SymbolErrorCode, SymbolEventSink, SymbolEvidenceSink, SymbolMutationCommit,
    SymbolOperationEvidence, SymbolRuntimeEvent, SymbolWorkspaceMutator,
    SymbolWorkspaceReader, SymbolWorkspaceTreeReader, WorkspaceEditPlan,
};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot, Mutex};

#[async_trait]
pub trait SymbolSessionProvider: Send + Sync {
    /// Embedding hosts supply their controlled process lane here. The default
    /// retains standalone behavior; a harness must override this rather than
    /// launching its servers through standalone OS authority.
    fn process_supervisor(&self) -> Arc<dyn flint_symbols::SymbolProcessSupervisor> {
        Arc::new(RuntimeSymbolProcessSupervisor)
    }

    /// Optional host workspace reader for one project.
    ///
    /// When a host returns a reader, every `LanguageSession` source read for
    /// that project goes through it, so a host that wraps its own freshness or
    /// guard checks re-evaluates them on each read. The default (`None`) keeps
    /// the standalone runtime reader, so an embedding host that supplies
    /// nothing observes exactly the previous behavior.
    ///
    /// Detection is deliberately not routed through this hook: `detect()` uses
    /// the separate `SymbolWorkspaceTreeReader` seam, which only lists
    /// directories and reads capped marker bytes.
    fn workspace_reader(
        &self,
        _project: &CanonicalProjectIdentity,
    ) -> Option<Arc<dyn flint_symbols::SymbolWorkspaceReader>> {
        None
    }

    /// Host-controlled bounded tree and marker reads for language detection.
    /// Embedding hosts supply this alongside their source reader; standalone
    /// may decline and use the runtime filesystem.
    fn workspace_tree_reader(
        &self,
        _project: &CanonicalProjectIdentity,
    ) -> Option<Arc<dyn SymbolWorkspaceTreeReader>> {
        None
    }

    /// Optional host workspace mutator for one project.
    ///
    /// When a host returns a mutator, the runtime never constructs its own
    /// durable `SymbolTransactionMutator` for that project, so the standalone
    /// writer — including its recovery pass over the runtime state root — never
    /// executes and the host owns the write path. The default (`None`) keeps
    /// the standalone durable mutator.
    fn workspace_mutator(
        &self,
        _project: &CanonicalProjectIdentity,
    ) -> Option<Arc<dyn flint_symbols::SymbolWorkspaceMutator>> {
        None
    }

    async fn session_config(
        &self,
        project: &CanonicalProjectIdentity,
        language: LanguageKey,
    ) -> Result<LanguageSessionConfig, SymbolError>;
}

#[async_trait]
pub trait SymbolTrustProvider: Send + Sync {
    async fn is_trusted(&self, project: &CanonicalProjectIdentity) -> bool;
}

struct PendingApproval {
    request: SymbolApprovalRequest,
    response: oneshot::Sender<bool>,
}

pub struct SymbolApprovalBroker {
    pending: Mutex<BTreeMap<String, PendingApproval>>,
    timeout: Duration,
}

impl Default for SymbolApprovalBroker {
    fn default() -> Self {
        Self::new(Duration::from_secs(5 * 60))
    }
}

impl SymbolApprovalBroker {
    pub fn new(timeout: Duration) -> Self {
        Self {
            pending: Mutex::new(BTreeMap::new()),
            timeout,
        }
    }

    pub async fn pending(&self) -> Vec<SymbolApprovalRequest> {
        self.pending.lock().await.values().map(|pending| pending.request.clone()).collect()
    }
}

#[async_trait]
impl SymbolApprovalRequester for SymbolApprovalBroker {
    async fn request_approval(&self, request: SymbolApprovalRequest) -> Result<bool, SymbolError> {
        let (response, receiver) = oneshot::channel();
        let mut pending = self.pending.lock().await;
        if pending.len() >= 16 {
            return Err(SymbolError::new(SymbolErrorCode::ServerBusy, "too many pending symbol approvals"));
        }
        if pending.contains_key(&request.approval_id) {
            return Err(SymbolError::new(SymbolErrorCode::RenameConflict, "approval id is already pending"));
        }
        let approval_id = request.approval_id.clone();
        pending.insert(approval_id.clone(), PendingApproval { request, response });
        drop(pending);
        let decision = tokio::time::timeout(self.timeout, receiver).await;
        self.pending.lock().await.remove(&approval_id);
        match decision {
            Ok(Ok(approved)) => Ok(approved),
            _ => Err(SymbolError::new(SymbolErrorCode::RenameDenied, "rename approval expired")),
        }
    }
}

#[async_trait]
impl SymbolApprovalControl for SymbolApprovalBroker {
    async fn respond(&self, approval_id: &str, approved: bool) -> Result<(), SymbolError> {
        let pending = self
            .pending
            .lock()
            .await
            .remove(approval_id)
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::AddressStale, "approval is not pending"))?;
        pending
            .response
            .send(approved)
            .map_err(|_| SymbolError::new(SymbolErrorCode::AddressStale, "approval requester is gone"))
    }
}

pub use flint_symbols::project::{LanguageRuntimeStatus, SymbolsDescription, SymbolsStatus};

pub(crate) struct SymbolRuntimeManager {
    session_provider: Arc<dyn SymbolSessionProvider>,
    trust: Arc<dyn SymbolTrustProvider>,
    approval: Arc<SymbolApprovalBroker>,
    _artifact_provider: Arc<dyn ComponentArtifactProvider>,
    state_root: PathBuf,
    evidence: Arc<dyn EvidenceSink>,
    events: Arc<dyn EventSink>,
    projects: StdMutex<HashMap<String, Weak<ProjectSymbolState>>>,
}

impl SymbolRuntimeManager {
    pub(crate) fn new(
        session_provider: Arc<dyn SymbolSessionProvider>,
        trust: Arc<dyn SymbolTrustProvider>,
        approval: Arc<SymbolApprovalBroker>,
        artifact_provider: Arc<dyn ComponentArtifactProvider>,
        state_root: PathBuf,
        evidence: Arc<dyn EvidenceSink>,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            session_provider, trust, approval, _artifact_provider: artifact_provider,
            state_root, evidence, events, projects: StdMutex::new(HashMap::new()),
        }
    }

    pub(crate) fn approval(&self) -> Arc<SymbolApprovalBroker> {
        Arc::clone(&self.approval)
    }

    pub(crate) fn project(&self, lease: &ProjectLease) -> Result<Arc<ProjectSymbolState>, SymbolError> {
        let project_id = lease.identity().project_id.clone();
        if let Some(state) = self.projects.lock().unwrap().get(&project_id).and_then(Weak::upgrade) {
            return Ok(state);
        }
        let project_state_root = self.state_root.join("symbols").join("projects").join(&project_id);
        let supplied_reader = self.session_provider.workspace_reader(lease.identity());
        let workspace: Arc<dyn SymbolWorkspaceReader> = match supplied_reader {
            Some(reader) => reader,
            None => Arc::new(RuntimeSymbolWorkspaceReader::new(lease.canonical_root())?),
        };
        let tree_reader: Arc<dyn SymbolWorkspaceTreeReader> =
            match self.session_provider.workspace_tree_reader(lease.identity()) {
                Some(reader) => reader,
                None if self.session_provider.workspace_reader(lease.identity()).is_some() =>
                    Arc::new(UnavailableTreeReader),
                None => Arc::new(RuntimeWorkspaceTreeReader::new(lease.canonical_root())?),
            };
        let mutator: Arc<dyn SymbolWorkspaceMutator> =
            match self.session_provider.workspace_mutator(lease.identity()) {
                Some(mutator) => mutator,
                None => Arc::new(SymbolTransactionMutator::open(
                    lease.canonical_root(), &project_state_root, lease.broker_arc(),
                )?),
            };
        let host = Arc::new(RuntimeSemanticHost {
            project: lease.identity().clone(),
            broker: lease.broker_arc(),
            session_provider: Arc::clone(&self.session_provider),
            trust: Arc::clone(&self.trust),
            approval: Arc::clone(&self.approval),
            evidence: Arc::new(RuntimeSymbolEvidenceSink {
                sink: Arc::clone(&self.evidence),
                sequence: AtomicU64::new(0),
            }),
            events: Arc::new(RuntimeSymbolEventSink { sink: Arc::clone(&self.events) }),
            workspace: Arc::clone(&workspace),
            tree_reader,
            mutator: Arc::clone(&mutator),
            activation_path: project_state_root.join("activation-v1.json"),
        });
        let engine = flint_symbols::project::ProjectSymbols::new(lease.identity().clone(), host.clone());
        let state = Arc::new(ProjectSymbolState {
            engine,
            #[cfg(test)]
            host,
            #[cfg(test)]
            workspace,
            #[cfg(test)]
            mutator,
        });
        self.projects.lock().unwrap().insert(project_id, Arc::downgrade(&state));
        Ok(state)
    }
}

/// Standalone explicitly injects its own adapters into the same semantic
/// engine used by Code Dweller. Its OS defaults do not exist in that engine.
struct RuntimeSemanticHost {
    project: CanonicalProjectIdentity,
    broker: Arc<crate::mutation::MutationBroker>,
    session_provider: Arc<dyn SymbolSessionProvider>,
    trust: Arc<dyn SymbolTrustProvider>,
    approval: Arc<SymbolApprovalBroker>,
    evidence: Arc<RuntimeSymbolEvidenceSink>,
    events: Arc<RuntimeSymbolEventSink>,
    workspace: Arc<dyn SymbolWorkspaceReader>,
    tree_reader: Arc<dyn SymbolWorkspaceTreeReader>,
    mutator: Arc<dyn SymbolWorkspaceMutator>,
    activation_path: PathBuf,
}

#[async_trait]
impl flint_symbols::project::SemanticProjectHost for RuntimeSemanticHost {
    fn session_services(&self) -> SessionServices {
        SessionServices {
            process: self.session_provider.process_supervisor(),
            workspace: Arc::clone(&self.workspace),
            evidence: self.evidence.clone(),
            events: self.events.clone(),
        }
    }

    fn tree_reader(&self) -> Arc<dyn SymbolWorkspaceTreeReader> {
        Arc::clone(&self.tree_reader)
    }

    fn mutator(&self) -> Arc<dyn SymbolWorkspaceMutator> {
        Arc::clone(&self.mutator)
    }

    fn approvals(&self) -> Arc<dyn SymbolApprovalRequester> {
        self.approval.clone()
    }

    fn mutation_epoch(&self) -> u64 { self.broker.epoch() }

    fn subscribe_mutations(&self) -> broadcast::Receiver<Arc<WorkspaceMutationEventV2>> {
        self.broker.subscribe()
    }

    async fn session_config(&self, project: &CanonicalProjectIdentity, language: LanguageKey)
        -> Result<LanguageSessionConfig, SymbolError> {
        self.session_provider.session_config(project, language).await
    }

    async fn is_trusted(&self, project: &CanonicalProjectIdentity) -> bool {
        self.trust.is_trusted(project).await
    }

    async fn read_activation(&self) -> Result<Option<flint_symbols::project::ActivationRecord>, SymbolError> {
        let Some(bytes) = crate::filesystem::read_host_bytes(&self.activation_path)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?
        else { return Ok(None); };
        serde_json::from_slice(&bytes).map(Some)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError,
                format!("invalid activation record: {error}")))
    }

    async fn write_activation(&self, record: flint_symbols::project::ActivationRecord)
        -> Result<(), SymbolError> {
        let bytes = serde_json::to_vec(&record)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        crate::filesystem::write_host_atomic(&self.activation_path, &bytes)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))
    }

    fn start_watcher(&self) -> Result<Option<tokio::task::JoinHandle<()>>, SymbolError> {
        let mut watcher = crate::symbol_watcher::RuntimeSymbolWatcher::start_parts(
            &self.project, &self.project.canonical_root, Arc::clone(&self.broker),
        ).map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        Ok(Some(tokio::spawn(async move {
            while watcher.next_event().await.is_some() {}
        })))
    }
}

struct UnavailableTreeReader;

#[async_trait]
impl SymbolWorkspaceTreeReader for UnavailableTreeReader {
    async fn list_dir(&self, _path: &Path) -> Result<Vec<(PathBuf, bool)>, SymbolError> {
        Err(SymbolError::new(SymbolErrorCode::SourceUnreadable,
            "embedding host supplied source reads without tree/marker read authority"))
    }
    async fn read_capped(&self, _path: &Path, _limit: usize) -> Result<Vec<u8>, SymbolError> {
        Err(SymbolError::new(SymbolErrorCode::SourceUnreadable,
            "embedding host supplied source reads without tree/marker read authority"))
    }
}

pub(crate) struct ProjectSymbolState {
    engine: flint_symbols::project::ProjectSymbols,
    #[cfg(test)]
    host: Arc<RuntimeSemanticHost>,
    #[cfg(test)]
    workspace: Arc<dyn SymbolWorkspaceReader>,
    #[cfg(test)]
    mutator: Arc<dyn SymbolWorkspaceMutator>,
}

#[cfg(test)]
impl ProjectSymbolState {
    fn session_services(&self) -> SessionServices {
        flint_symbols::project::SemanticProjectHost::session_services(self.host.as_ref())
    }
}

#[derive(Clone)]
pub struct ProjectSymbols {
    state: Option<Arc<ProjectSymbolState>>,
}

impl ProjectSymbols {
    pub(crate) fn new(state: Option<Arc<ProjectSymbolState>>, _project: CanonicalProjectIdentity) -> Self {
        Self { state }
    }

    pub fn describe(&self) -> SymbolsDescription {
        if let Some(state) = &self.state { return state.engine.describe(); }
        SymbolsDescription {
            available: false, symbol_schema_version: 1,
            settings_schema_version: flint_symbols::SETTINGS_SCHEMA_VERSION,
            catalog_schema_version: flint_symbols::CATALOG_SCHEMA_VERSION,
            supported_languages: vec![LanguageKey::TypeScript, LanguageKey::Python, LanguageKey::Rust, LanguageKey::Go],
            max_read_batch: flint_symbols::limits::MAX_QUERIES_READ,
            max_reference_batch: flint_symbols::limits::MAX_QUERIES_REFERENCES,
            output_limit_bytes: flint_symbols::limits::RESULT_LIMIT_BYTES,
            rename_resource_operations: vec!["create".into()],
        }
    }

    pub async fn detect(&self) -> Result<DetectionResult, SymbolError> {
        self.state()?.detect().await
    }

    pub async fn activate(&self, languages: Vec<LanguageKey>) -> Result<SymbolsStatus, SymbolError> {
        self.state()?.activate(languages).await
    }

    pub async fn status(&self) -> Result<SymbolsStatus, SymbolError> {
        self.state()?.status().await
    }

    pub async fn overview(&self, request: OverviewRequest, cancellation: SymbolCancellation)
        -> Result<BatchResult<flint_symbols::NormalizedSymbol>, SymbolError> {
        self.state()?.overview(request, cancellation).await
    }

    pub async fn find(&self, request: FindSymbolRequest, cancellation: SymbolCancellation)
        -> Result<BatchResult<flint_symbols::NormalizedSymbol>, SymbolError> {
        self.state()?.find(request, cancellation).await
    }

    pub async fn find_in_language(&self, language: LanguageKey, request: FindSymbolRequest,
        cancellation: SymbolCancellation) -> Result<BatchResult<flint_symbols::NormalizedSymbol>, SymbolError> {
        self.state()?.find_in_language(language, request, cancellation).await
    }

    pub async fn references(&self, request: FindReferencesRequest, cancellation: SymbolCancellation)
        -> Result<BatchResult<ReferenceLocation>, SymbolError> {
        self.state()?.references(request, cancellation).await
    }

    pub async fn prepare_rename(&self, request: RenameSymbolRequest, cancellation: SymbolCancellation)
        -> Result<WorkspaceEditPlan, SymbolError> {
        self.state()?.prepare_rename(request, cancellation).await
    }

    pub async fn export_prepared_rename(&self, plan_id: &str, plan_hash: &str)
        -> Result<flint_symbols::rename::PreparedRenameExport, SymbolError> {
        self.state()?.export_prepared_rename(plan_id, plan_hash).await
    }

    pub async fn apply_rename(&self, plan_id: &str) -> Result<SymbolMutationCommit, SymbolError> {
        self.state()?.apply_rename(plan_id).await
    }

    pub async fn deactivate(&self) -> Result<SymbolsStatus, SymbolError> {
        self.state()?.deactivate().await
    }

    fn state(&self) -> Result<&flint_symbols::project::ProjectSymbols, SymbolError> {
        self.state.as_ref().map(|state| &state.engine).ok_or_else(||
            SymbolError::new(SymbolErrorCode::ComponentMissing,
                "symbol runtime host services are unavailable"))
    }
}
struct RuntimeSymbolEvidenceSink {
    sink: Arc<dyn EvidenceSink>,
    sequence: AtomicU64,
}

#[async_trait]
impl SymbolEvidenceSink for RuntimeSymbolEvidenceSink {
    async fn record(&self, evidence: SymbolOperationEvidence) -> Result<(), SymbolError> {
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let fields = serde_json::to_value(&evidence)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default()
            .into_iter()
            .collect();
        self.sink
            .append(crate::evidence::EvidenceEvent {
                execution_id: evidence.operation_id,
                sequence,
                kind: "symbol_operation".into(),
                fields,
            })
            .await
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.message))
    }
}

struct RuntimeSymbolEventSink {
    sink: Arc<dyn EventSink>,
}

#[async_trait]
impl SymbolEventSink for RuntimeSymbolEventSink {
    async fn emit(&self, event: SymbolRuntimeEvent) -> Result<(), SymbolError> {
        self.sink
            .emit(RuntimeEvent::Symbol(event))
            .await
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.message))
    }
}

struct RuntimeWorkspaceTreeReader {
    filesystem: crate::filesystem::FileSystem,
}

impl RuntimeWorkspaceTreeReader {
    fn new(root: &Path) -> Result<Self, SymbolError> {
        Ok(Self {
            filesystem: crate::filesystem::FileSystem::new(root)
                .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?,
        })
    }
}

#[async_trait]
impl SymbolWorkspaceTreeReader for RuntimeWorkspaceTreeReader {
    async fn list_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, SymbolError> {
        let mut entries = Vec::new();
        for entry in self
            .filesystem
            .read_dir(self.filesystem.root(), path)
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?
        {
            let is_dir = self
                .filesystem
                .entry_metadata(self.filesystem.root(), &entry)
                .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?
                .is_dir();
            entries.push((entry, is_dir));
        }
        Ok(entries)
    }

    async fn read_capped(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, SymbolError> {
        let mut bytes = self
            .filesystem
            .read(self.filesystem.root(), path)
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?;
        bytes.truncate(max_bytes);
        Ok(bytes)
    }
}

#[cfg(test)]
fn validate_find_language(language: LanguageKey, request: &FindSymbolRequest) -> Result<(), SymbolError> {
    if request.queries.iter().filter_map(|query| query.path.as_deref().and_then(language_for_path))
        .any(|inferred| inferred != language)
    {
        return Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected, "query path conflicts with selected language"));
    }
    Ok(())
}

#[cfg(test)]
mod mixed_language_routing_tests {
    use super::*;

    fn request(path: Option<&str>) -> FindSymbolRequest {
        serde_json::from_value(serde_json::json!({
            "queries": [{"namePath": "greeting", "path": path,
                "matchMode": "exact", "depth": 1, "includeBody": false,
                "limit": 20, "cursor": null}]
        })).unwrap()
    }

    #[test]
    fn explicit_workspace_language_accepts_pathless_search() {
        for language in [LanguageKey::Rust, LanguageKey::TypeScript] {
            assert!(validate_find_language(language, &request(None)).is_ok());
        }
    }

    #[test]
    fn explicit_workspace_language_rejects_cross_language_file() {
        for (language, own, other) in [
            (LanguageKey::Rust, "src-tauri/src/lib.rs", "src/main.ts"),
            (LanguageKey::TypeScript, "src/main.ts", "src-tauri/src/lib.rs"),
        ] {
            assert!(validate_find_language(language, &request(Some(own))).is_ok());
            assert_eq!(validate_find_language(language, &request(Some(other))).unwrap_err().code,
                SymbolErrorCode::LanguageNotSelected);
        }
    }
}

#[cfg(test)]
mod host_injection_tests {
    use super::*;
    use flint_symbols::{
        AtomicFileMutation, SymbolMutationCommit, SymbolMutationTransaction, VersionedFile,
    };
    use std::sync::atomic::AtomicUsize;

    struct StubEvidence;

    #[async_trait]
    impl EvidenceSink for StubEvidence {
        async fn append(&self, _event: crate::evidence::EvidenceEvent) -> Result<(), crate::host::HostError> {
            Ok(())
        }
    }

    struct StubEvents;

    #[async_trait]
    impl EventSink for StubEvents {
        async fn emit(&self, _event: RuntimeEvent) -> Result<(), crate::host::HostError> {
            Ok(())
        }
    }

    struct StubArtifacts;

    #[async_trait]
    impl flint_symbols::ComponentArtifactProvider for StubArtifacts {
        async fn fetch_manifest(
            &self,
            _record: &flint_symbols::CatalogRecord,
        ) -> Result<Vec<u8>, SymbolError> {
            Err(SymbolError::new(SymbolErrorCode::ComponentMissing, "no artifacts in this test"))
        }

        async fn fetch_artifact(
            &self,
            _record: &flint_symbols::CatalogRecord,
        ) -> Result<Vec<u8>, SymbolError> {
            Err(SymbolError::new(SymbolErrorCode::ComponentMissing, "no artifacts in this test"))
        }
    }

    struct StubTrust;

    #[async_trait]
    impl SymbolTrustProvider for StubTrust {
        async fn is_trusted(&self, _project: &CanonicalProjectIdentity) -> bool {
            true
        }
    }

    struct RecordingReader {
        reads: AtomicUsize,
    }

    #[async_trait]
    impl SymbolWorkspaceReader for RecordingReader {
        async fn read_versioned(&self, path: &Path) -> Result<VersionedFile, SymbolError> {
            self.reads.fetch_add(1, Ordering::AcqRel);
            Ok(VersionedFile::from_bytes(
                format!("// host bytes for {}", path.display()).into_bytes(),
                Some("host".into()),
            ))
        }
    }

    struct RecordingMutator {
        commits: AtomicUsize,
    }

    #[async_trait]
    impl SymbolWorkspaceMutator for RecordingMutator {
        async fn commit(
            &self,
            transaction: SymbolMutationTransaction,
        ) -> Result<SymbolMutationCommit, SymbolError> {
            self.commits.fetch_add(1, Ordering::AcqRel);
            Ok(SymbolMutationCommit {
                transaction_id: transaction.transaction_id,
                mutation_epoch: transaction.expected_epoch,
                files: Vec::new(),
            })
        }
    }

    struct Provider {
        reader: Option<Arc<dyn SymbolWorkspaceReader>>,
        tree_reader: Option<Arc<dyn SymbolWorkspaceTreeReader>>,
        mutator: Option<Arc<dyn SymbolWorkspaceMutator>>,
    }

    #[async_trait]
    impl SymbolSessionProvider for Provider {
        async fn session_config(
            &self,
            _project: &CanonicalProjectIdentity,
            _language: LanguageKey,
        ) -> Result<LanguageSessionConfig, SymbolError> {
            Err(SymbolError::new(SymbolErrorCode::ComponentMissing, "no session in this test"))
        }

        fn workspace_reader(
            &self,
            _project: &CanonicalProjectIdentity,
        ) -> Option<Arc<dyn SymbolWorkspaceReader>> {
            self.reader.clone()
        }

        fn workspace_tree_reader(
            &self,
            _project: &CanonicalProjectIdentity,
        ) -> Option<Arc<dyn SymbolWorkspaceTreeReader>> {
            self.tree_reader.clone()
        }

        fn workspace_mutator(
            &self,
            _project: &CanonicalProjectIdentity,
        ) -> Option<Arc<dyn SymbolWorkspaceMutator>> {
            self.mutator.clone()
        }
    }

    fn build_manager(provider: Provider, state_root: &Path) -> SymbolRuntimeManager {
        SymbolRuntimeManager::new(
            Arc::new(provider),
            Arc::new(StubTrust),
            Arc::new(SymbolApprovalBroker::default()),
            Arc::new(StubArtifacts),
            state_root.to_path_buf(),
            Arc::new(StubEvidence),
            Arc::new(StubEvents),
        )
    }

    fn workspace() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/a.rs"), b"fn a() {}\n").unwrap();
        root
    }

    fn transaction(
        lease: &ProjectLease,
        expected_identity: Option<flint_core::FileIdentity>,
    ) -> SymbolMutationTransaction {
        SymbolMutationTransaction {
            transaction_id: "rename_tx_host".into(),
            plan_id: "rename_plan_host".into(),
            plan_hash: "a".repeat(64),
            project: lease.identity().clone(),
            expected_epoch: lease.broker().epoch(),
            files: vec![AtomicFileMutation {
                path: PathBuf::from("src/a.rs"),
                expected_identity,
                output: b"fn renamed() {}\n".to_vec(),
                created: false,
            }],
        }
    }

    #[tokio::test]
    async fn host_reader_serves_session_source_reads_and_default_stays_standalone() {
        let registry = crate::project::ProjectRegistry::new();
        let root = workspace();
        let state_root = tempfile::tempdir().unwrap();
        let lease = registry.lease(root.path()).unwrap();
        let reader = Arc::new(RecordingReader { reads: AtomicUsize::new(0) });
        let manager = build_manager(
            Provider { reader: Some(reader.clone()), tree_reader: None, mutator: None },
            state_root.path(),
        );
        let state = manager.project(&lease).unwrap();
        let file = state
            .session_services()
            .workspace
            .read_versioned(Path::new("src/a.rs"))
            .await
            .unwrap();
        assert_eq!(file.bytes, b"// host bytes for src/a.rs");
        assert_eq!(reader.reads.load(Ordering::Acquire), 1);

        // A provider that declines the hook keeps the standalone reader.
        let default_root = workspace();
        let default_state_root = tempfile::tempdir().unwrap();
        let default_lease = registry.lease(default_root.path()).unwrap();
        let default_manager = build_manager(
            Provider { reader: None, tree_reader: None, mutator: None },
            default_state_root.path(),
        );
        let default_state = default_manager.project(&default_lease).unwrap();
        let default_file = default_state
            .session_services()
            .workspace
            .read_versioned(Path::new("src/a.rs"))
            .await
            .unwrap();
        assert_eq!(default_file.bytes, b"fn a() {}\n");
    }

    #[tokio::test]
    async fn host_mutator_suppresses_the_default_durable_mutator() {
        let registry = crate::project::ProjectRegistry::new();
        let root = workspace();
        let state_root = tempfile::tempdir().unwrap();
        let lease = registry.lease(root.path()).unwrap();
        let mutator = Arc::new(RecordingMutator { commits: AtomicUsize::new(0) });
        let manager = build_manager(
            Provider { reader: None, tree_reader: None, mutator: Some(mutator.clone()) },
            state_root.path(),
        );
        let state = manager.project(&lease).unwrap();
        state.mutator.commit(transaction(&lease, None)).await.unwrap();
        assert_eq!(mutator.commits.load(Ordering::Acquire), 1);
        // The runtime never opened its durable writer for this project, so it
        // never ran a recovery pass and never wrote.
        assert!(!state_root
            .path()
            .join("symbols")
            .join("projects")
            .join(&lease.identity().project_id)
            .exists());
        assert_eq!(std::fs::read(root.path().join("src/a.rs")).unwrap(), b"fn a() {}\n");
        assert_eq!(lease.broker().epoch(), 0);
    }

    #[tokio::test]
    async fn default_mutator_still_commits_when_the_host_declines() {
        let registry = crate::project::ProjectRegistry::new();
        let root = workspace();
        let state_root = tempfile::tempdir().unwrap();
        let lease = registry.lease(root.path()).unwrap();
        let manager = build_manager(Provider { reader: None, tree_reader: None, mutator: None }, state_root.path());
        let state = manager.project(&lease).unwrap();
        let identity = state
            .workspace
            .read_versioned(Path::new("src/a.rs"))
            .await
            .unwrap()
            .identity;
        let commit = state
            .mutator
            .commit(transaction(&lease, Some(identity)))
            .await
            .unwrap();
        assert_eq!(commit.mutation_epoch, 1);
        assert_eq!(std::fs::read(root.path().join("src/a.rs")).unwrap(), b"fn renamed() {}\n");
    }

    /// Records how often a session was configured, so a test can prove an
    /// export never starts a language server.
    struct CountingProvider {
        configs: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl SymbolSessionProvider for CountingProvider {
        async fn session_config(
            &self,
            _project: &CanonicalProjectIdentity,
            _language: LanguageKey,
        ) -> Result<LanguageSessionConfig, SymbolError> {
            self.configs.fetch_add(1, Ordering::AcqRel);
            tokio::task::yield_now().await;
            Err(SymbolError::new(SymbolErrorCode::ComponentMissing, "no session in this test"))
        }
    }

    #[tokio::test]
    async fn export_never_restores_disk_activation_or_starts_a_session() {
        let registry = crate::project::ProjectRegistry::new();
        let root = workspace();
        let state_root = tempfile::tempdir().unwrap();
        let lease = registry.lease(root.path()).unwrap();
        // A prior run left an enabled activation record on disk. Replaying it
        // would start a session and rewrite state; an export must not.
        let activation = state_root
            .path()
            .join("symbols")
            .join("projects")
            .join(&lease.identity().project_id)
            .join("activation-v1.json");
        std::fs::create_dir_all(activation.parent().unwrap()).unwrap();
        let record = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "projectId": lease.identity().project_id.clone(),
            "enabled": true,
            "languages": ["rust"],
        }))
        .unwrap();
        std::fs::write(&activation, &record).unwrap();

        let configs = Arc::new(AtomicUsize::new(0));
        let manager = SymbolRuntimeManager::new(
            Arc::new(CountingProvider { configs: Arc::clone(&configs) }),
            Arc::new(StubTrust),
            Arc::new(SymbolApprovalBroker::default()),
            Arc::new(StubArtifacts),
            state_root.path().to_path_buf(),
            Arc::new(StubEvidence),
            Arc::new(StubEvents),
        );
        let state = manager.project(&lease).unwrap();
        let symbols = ProjectSymbols::new(Some(state), lease.identity().clone());
        let error = symbols
            .export_prepared_rename("rename_plan_v1_unknown", &"a".repeat(64))
            .await
            .unwrap_err();
        // No restore: the enabled record is not replayed, so the export reports
        // disabled instead of starting a server or rewriting activation state.
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert_eq!(configs.load(Ordering::Acquire), 0);
        assert_eq!(std::fs::read(&activation).unwrap(), record);
    }

    #[tokio::test]
    async fn concurrent_status_calls_share_the_completed_restoration_result() {
        let registry = crate::project::ProjectRegistry::new();
        let root = workspace();
        let state_root = tempfile::tempdir().unwrap();
        let lease = registry.lease(root.path()).unwrap();
        let activation = state_root.path().join("symbols").join("projects")
            .join(&lease.identity().project_id).join("activation-v1.json");
        std::fs::create_dir_all(activation.parent().unwrap()).unwrap();
        std::fs::write(&activation, serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1, "projectId": lease.identity().project_id.clone(),
            "enabled": true, "languages": ["rust"],
        })).unwrap()).unwrap();
        let configs = Arc::new(AtomicUsize::new(0));
        let manager = SymbolRuntimeManager::new(
            Arc::new(CountingProvider { configs: Arc::clone(&configs) }),
            Arc::new(StubTrust),
            Arc::new(SymbolApprovalBroker::default()),
            Arc::new(StubArtifacts),
            state_root.path().to_path_buf(),
            Arc::new(StubEvidence),
            Arc::new(StubEvents),
        );
        let symbols = ProjectSymbols::new(Some(manager.project(&lease).unwrap()), lease.identity().clone());
        let (first, second) = tokio::join!(symbols.status(), symbols.status());
        let first = first.unwrap_err();
        let second = second.unwrap_err();
        assert_eq!(first.code, SymbolErrorCode::ComponentMissing);
        assert_eq!(second.code, first.code);
        assert_eq!(second.message, first.message);
        assert_eq!(configs.load(Ordering::Acquire), 1);
    }
}

#[cfg(test)]
fn language_for_path(path: &Path) -> Option<LanguageKey> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs" => Some(LanguageKey::TypeScript),
        "py" | "pyi" => Some(LanguageKey::Python),
        "rs" => Some(LanguageKey::Rust),
        "go" => Some(LanguageKey::Go),
        _ => None,
    }
}
