//! Project-scoped semantic operations. Every effect is supplied by the embedding host.

use crate::{
    detect, BatchResult, DetectionResult, FindReferencesRequest, FindSymbolRequest,
    LanguageKey, LanguageSession, LanguageSessionConfig, LanguageSessionState,
    NormalizedSymbol, OverviewRequest, ReferenceLocation, RenameSymbolRequest,
    SessionServices, SessionTimeouts, SymbolApprovalRequester, SymbolCancellation,
    SymbolError, SymbolErrorCode, SymbolMutationCommit, SymbolToolEngine,
    SymbolWorkspaceMutator, SymbolWorkspaceTreeReader, WorkspaceEditPlan,
};
use async_trait::async_trait;
use flint_core::{CanonicalProjectIdentity, MutationKind, MutationPath, MutationSourceClass, WorkspaceMutationEventV2};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolsDescription {
    pub available: bool,
    pub symbol_schema_version: u32,
    pub settings_schema_version: u32,
    pub catalog_schema_version: u32,
    pub supported_languages: Vec<LanguageKey>,
    pub max_read_batch: usize,
    pub max_reference_batch: usize,
    pub output_limit_bytes: usize,
    pub rename_resource_operations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageRuntimeStatus {
    pub language: LanguageKey,
    pub state: LanguageSessionState,
    pub error: Option<SymbolError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolsStatus {
    pub project: CanonicalProjectIdentity,
    pub enabled: bool,
    pub selected_languages: Vec<LanguageKey>,
    pub languages: Vec<LanguageRuntimeStatus>,
    pub mutation_epoch: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActivationRecord {
    pub schema_version: u32,
    pub project_id: String,
    pub enabled: bool,
    pub languages: Vec<LanguageKey>,
}

/// An embedding host must provide every source, process, mutation, approval,
/// activation, and evidence capability. No OS-default implementation exists.
#[async_trait]
pub trait SemanticProjectHost: Send + Sync {
    fn session_services(&self) -> SessionServices;
    fn tree_reader(&self) -> Arc<dyn SymbolWorkspaceTreeReader>;
    fn mutator(&self) -> Arc<dyn SymbolWorkspaceMutator>;
    fn approvals(&self) -> Arc<dyn SymbolApprovalRequester>;
    fn mutation_epoch(&self) -> u64;
    fn subscribe_mutations(&self) -> broadcast::Receiver<Arc<WorkspaceMutationEventV2>>;
    async fn session_config(&self, project: &CanonicalProjectIdentity, language: LanguageKey)
        -> Result<LanguageSessionConfig, SymbolError>;
    async fn is_trusted(&self, project: &CanonicalProjectIdentity) -> bool;
    async fn read_activation(&self) -> Result<Option<ActivationRecord>, SymbolError>;
    async fn write_activation(&self, record: ActivationRecord) -> Result<(), SymbolError>;
    fn start_watcher(&self) -> Result<Option<tokio::task::JoinHandle<()>>, SymbolError>;
}

/// Stable canonical project identity shared by Standalone and embedded hosts.
pub fn identity_for(canonical_root: &Path) -> CanonicalProjectIdentity {
    let mut hasher = Sha256::new();
    hasher.update(canonical_root.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hex = format!("{digest:x}");
    CanonicalProjectIdentity {
        schema_version: 1,
        project_id: format!("proj_{}", &hex[..16]),
        canonical_root: canonical_root.to_path_buf(),
    }
}

enum SessionEntry {
    Running(Box<LanguageSession>),
    Failed(SymbolError),
}

struct ProjectState {
    project: CanonicalProjectIdentity,
    host: Arc<dyn SemanticProjectHost>,
    enabled: AtomicBool,
    selected: Mutex<BTreeSet<LanguageKey>>,
    sessions: Mutex<BTreeMap<LanguageKey, SessionEntry>>,
    tools: Mutex<SymbolToolEngine>,
    mutations: Mutex<broadcast::Receiver<Arc<WorkspaceMutationEventV2>>>,
    watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    // Serialize lazy restoration with explicit activation/deactivation.
    // Publish the result only after restoration has finished.
    operation: Mutex<Option<Result<(), SymbolError>>>,
}

impl Drop for ProjectState {
    fn drop(&mut self) {
        if let Ok(mut watcher) = self.watcher.try_lock() {
            if let Some(task) = watcher.take() { task.abort(); }
        }
    }
}

#[derive(Clone)]
pub struct ProjectSymbols {
    state: Arc<ProjectState>,
}

impl ProjectSymbols {
    pub fn new(project: CanonicalProjectIdentity, host: Arc<dyn SemanticProjectHost>) -> Self {
        let mutations = host.subscribe_mutations();
        Self { state: Arc::new(ProjectState {
            project, host, enabled: AtomicBool::new(false),
            selected: Mutex::new(BTreeSet::new()), sessions: Mutex::new(BTreeMap::new()),
            tools: Mutex::new(SymbolToolEngine::new()), mutations: Mutex::new(mutations),
            watcher: Mutex::new(None), operation: Mutex::new(None),
        }) }
    }

    pub fn describe(&self) -> SymbolsDescription {
        SymbolsDescription {
            available: true, symbol_schema_version: 1,
            settings_schema_version: crate::SETTINGS_SCHEMA_VERSION,
            catalog_schema_version: crate::CATALOG_SCHEMA_VERSION,
            supported_languages: vec![LanguageKey::TypeScript, LanguageKey::Python, LanguageKey::Rust, LanguageKey::Go],
            max_read_batch: crate::limits::MAX_QUERIES_READ,
            max_reference_batch: crate::limits::MAX_QUERIES_REFERENCES,
            output_limit_bytes: crate::limits::RESULT_LIMIT_BYTES,
            rename_resource_operations: vec!["create".into()],
        }
    }

    pub async fn detect(&self) -> Result<DetectionResult, SymbolError> {
        let reader = self.state.host.tree_reader();
        detect(reader.as_ref(), &self.state.project).await
    }

    pub async fn activate(&self, languages: Vec<LanguageKey>) -> Result<SymbolsStatus, SymbolError> {
        self.state.activate(languages).await?;
        self.state.status().await
    }

    pub async fn status(&self) -> Result<SymbolsStatus, SymbolError> {
        self.state.restore_if_needed().await?;
        self.state.status().await
    }

    pub async fn overview(&self, request: OverviewRequest, cancellation: SymbolCancellation)
        -> Result<BatchResult<NormalizedSymbol>, SymbolError> {
        self.state.before_query().await?;
        let language = language_for_overview(&request)?;
        let mut sessions = self.state.sessions.lock().await;
        let session = running_session(&mut sessions, language)?;
        Ok(self.state.tools.lock().await.overview(session, request, cancellation).await)
    }

    pub async fn find(&self, request: FindSymbolRequest, cancellation: SymbolCancellation)
        -> Result<BatchResult<NormalizedSymbol>, SymbolError> {
        self.state.before_query().await?;
        let language = self.state.language_for_optional_paths(
            request.queries.iter().map(|query| query.path.as_deref())).await?;
        let mut sessions = self.state.sessions.lock().await;
        let session = running_session(&mut sessions, language)?;
        Ok(self.state.tools.lock().await.find(session, request, cancellation).await)
    }

    pub async fn find_in_language(&self, language: LanguageKey, request: FindSymbolRequest,
        cancellation: SymbolCancellation) -> Result<BatchResult<NormalizedSymbol>, SymbolError> {
        self.state.before_query().await?;
        validate_find_language(language, &request)?;
        let mut sessions = self.state.sessions.lock().await;
        let session = running_session(&mut sessions, language)?;
        Ok(self.state.tools.lock().await.find(session, request, cancellation).await)
    }

    pub async fn references(&self, request: FindReferencesRequest, cancellation: SymbolCancellation)
        -> Result<BatchResult<ReferenceLocation>, SymbolError> {
        self.state.before_query().await?;
        let language = self.state.language_for_optional_targets(
            request.queries.iter().map(|query| &query.target)).await?;
        let mut sessions = self.state.sessions.lock().await;
        let session = running_session(&mut sessions, language)?;
        Ok(self.state.tools.lock().await.references(session, request, cancellation).await)
    }

    pub async fn prepare_rename(&self, request: RenameSymbolRequest,
        cancellation: SymbolCancellation) -> Result<WorkspaceEditPlan, SymbolError> {
        self.state.before_query().await?;
        let language = match target_language(&request.target) {
            Some(language) => language,
            None => self.state.single_language().await?,
        };
        let mut sessions = self.state.sessions.lock().await;
        let session = running_session(&mut sessions, language)?;
        self.state.tools.lock().await.prepare_rename(session, request, cancellation).await
    }

    pub async fn export_prepared_rename(&self, plan_id: &str, plan_hash: &str)
        -> Result<crate::rename::PreparedRenameExport, SymbolError> {
        self.state.ensure_enabled()?;
        self.state.drain_mutations().await?;
        let export = self.state.tools.lock().await.export_prepared_rename(plan_id, plan_hash)?;
        if export.transaction.expected_epoch != self.state.host.mutation_epoch() {
            return Err(SymbolError::new(SymbolErrorCode::RenameConflict,
                "rename plan was prepared against a different mutation epoch"));
        }
        Ok(export)
    }

    pub async fn apply_rename(&self, plan_id: &str) -> Result<SymbolMutationCommit, SymbolError> {
        self.state.restore_if_needed().await?;
        self.state.ensure_enabled()?;
        let commit = self.state.tools.lock().await.apply_rename(plan_id,
            self.state.host.approvals().as_ref(), self.state.host.mutator().as_ref()).await?;
        self.state.drain_mutations().await?;
        Ok(commit)
    }

    pub async fn deactivate(&self) -> Result<SymbolsStatus, SymbolError> {
        self.state.deactivate().await?;
        self.state.status().await
    }
}

impl ProjectState {
    async fn restore_if_needed(&self) -> Result<(), SymbolError> {
        let mut operation = self.operation.lock().await;
        if let Some(result) = operation.as_ref() {
            return result.clone();
        }
        let result = self.restore_locked().await;
        *operation = Some(result.clone());
        result
    }

    async fn restore_locked(&self) -> Result<(), SymbolError> {
        if let Some(record) = self.host.read_activation().await? {
            if record.schema_version != 1 || record.project_id != self.project.project_id {
                return Err(SymbolError::new(SymbolErrorCode::InternalError, "activation record identity mismatch"));
            }
            if record.enabled { self.activate_locked(record.languages).await?; }
        }
        Ok(())
    }

    fn ensure_enabled(&self) -> Result<(), SymbolError> {
        if self.enabled.load(Ordering::Acquire) { Ok(()) } else {
            Err(SymbolError::new(SymbolErrorCode::ToolsDisabled, "symbol tools are disabled"))
        }
    }

    async fn before_query(&self) -> Result<(), SymbolError> {
        self.restore_if_needed().await?;
        self.ensure_enabled()?;
        self.drain_mutations().await
    }

    async fn activate(&self, languages: Vec<LanguageKey>) -> Result<(), SymbolError> {
        let mut operation = self.operation.lock().await;
        let result = self.activate_locked(languages).await;
        *operation = Some(Ok(()));
        result
    }

    async fn activate_locked(&self, languages: Vec<LanguageKey>) -> Result<(), SymbolError> {
        if !self.host.is_trusted(&self.project).await {
            return Err(SymbolError::new(SymbolErrorCode::ToolsDisabled,
                "project is not trusted for symbol activation"));
        }
        let selected = languages.into_iter().collect::<BTreeSet<_>>();
        if selected.is_empty() {
            return Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected,
                "activation requires a language"));
        }
        self.deactivate_locked().await;
        let services = self.host.session_services();
        let mut started = BTreeMap::new();
        for language in &selected {
            let config = self.host.session_config(&self.project, *language).await?;
            if config.project != self.project || config.language != *language {
                return Err(SymbolError::new(SymbolErrorCode::ComponentDrift,
                    "session provider returned the wrong project/language"));
            }
            match LanguageSession::start(config, services.clone(), SessionTimeouts::default()).await {
                Ok(mut session) => {
                    session.set_initial_epoch(self.host.mutation_epoch());
                    started.insert(*language, SessionEntry::Running(Box::new(session)));
                }
                Err(error) => { started.insert(*language, SessionEntry::Failed(error)); }
            }
        }
        if started.values().all(|entry| matches!(entry, SessionEntry::Failed(_))) {
            let failures = started.iter().filter_map(|(language, entry)| match entry {
                SessionEntry::Failed(error) => Some(format!("{language:?}: {}", error.message)),
                _ => None,
            }).collect::<Vec<_>>().join("; ");
            return Err(SymbolError::new(SymbolErrorCode::ServerInitializationFailed,
                format!("no selected language session became usable: {failures}")));
        }
        *self.sessions.lock().await = started;
        *self.selected.lock().await = selected;
        self.enabled.store(true, Ordering::Release);
        self.persist_activation(true).await?;
        *self.watcher.lock().await = self.host.start_watcher()?;
        Ok(())
    }

    async fn deactivate(&self) -> Result<(), SymbolError> {
        let mut operation = self.operation.lock().await;
        self.deactivate_locked().await;
        let result = self.persist_activation(false).await;
        *operation = Some(Ok(()));
        result
    }

    async fn deactivate_locked(&self) {
        self.enabled.store(false, Ordering::Release);
        if let Some(task) = self.watcher.lock().await.take() { task.abort(); }
        let old = std::mem::take(&mut *self.sessions.lock().await);
        for (_, entry) in old {
            if let SessionEntry::Running(mut session) = entry { let _ = session.shutdown().await; }
        }
        self.selected.lock().await.clear();
        *self.tools.lock().await = SymbolToolEngine::new();
    }

    async fn persist_activation(&self, enabled: bool) -> Result<(), SymbolError> {
        self.host.write_activation(ActivationRecord {
            schema_version: 1, project_id: self.project.project_id.clone(), enabled,
            languages: self.selected.lock().await.iter().copied().collect(),
        }).await
    }

    async fn status(&self) -> Result<SymbolsStatus, SymbolError> {
        self.drain_mutations().await?;
        let selected_languages = self.selected.lock().await.iter().copied().collect();
        let mut sessions = self.sessions.lock().await;
        for entry in sessions.values_mut() {
            if let SessionEntry::Running(session) = entry {
                session.refresh_readiness().await?;
            }
        }
        let languages = sessions.iter().map(|(language, entry)| match entry {
            SessionEntry::Running(session) => LanguageRuntimeStatus {
                language: *language, state: session.state(), error: None,
            },
            SessionEntry::Failed(error) => LanguageRuntimeStatus {
                language: *language, state: LanguageSessionState::Crashed, error: Some(error.clone()),
            },
        }).collect();
        Ok(SymbolsStatus { project: self.project.clone(),
            enabled: self.enabled.load(Ordering::Acquire), selected_languages, languages,
            mutation_epoch: self.host.mutation_epoch() })
    }

    async fn drain_mutations(&self) -> Result<(), SymbolError> {
        let mut events = Vec::new();
        let mut receiver = self.mutations.lock().await;
        loop {
            match receiver.try_recv() {
                Ok(event) => events.push((*event).clone()),
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => events.push(WorkspaceMutationEventV2 {
                    schema_version: 2, project: self.project.clone(), epoch: self.host.mutation_epoch(),
                    operation_id: "symbol-mutation-coverage-lost".into(),
                    source_class: MutationSourceClass::Watcher,
                    paths: vec![MutationPath { path: PathBuf::new(), kind: MutationKind::CoverageLost,
                        before: None, after: None, renamed_from: None }],
                    transaction_id: None, complete: false,
                }),
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
        drop(receiver);
        for event in events {
            let mut sessions = self.sessions.lock().await;
            for entry in sessions.values_mut() {
                if let SessionEntry::Running(session) = entry {
                    if event.epoch > session.mutation_epoch() { session.synchronize(&event).await?; }
                }
            }
            drop(sessions);
            self.tools.lock().await.apply_mutation(&event);
        }
        Ok(())
    }

    async fn single_language(&self) -> Result<LanguageKey, SymbolError> {
        let selected = self.selected.lock().await;
        match selected.iter().copied().collect::<Vec<_>>().as_slice() {
            [language] => Ok(*language),
            [] => Err(SymbolError::new(SymbolErrorCode::ToolsDisabled, "symbol tools are disabled")),
            _ => Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected,
                "request must identify one selected language")),
        }
    }

    async fn language_for_optional_paths<'a>(&self, paths: impl Iterator<Item = Option<&'a Path>>)
        -> Result<LanguageKey, SymbolError> {
        let inferred = paths.filter_map(|path| path.and_then(language_for_path)).collect::<BTreeSet<_>>();
        match inferred.iter().copied().collect::<Vec<_>>().as_slice() {
            [language] => Ok(*language),
            [] => self.single_language().await,
            _ => Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected,
                "batch spans multiple language sessions")),
        }
    }

    async fn language_for_optional_targets<'a>(&self,
        targets: impl Iterator<Item = &'a crate::SymbolTarget>) -> Result<LanguageKey, SymbolError> {
        let inferred = targets.filter_map(target_language).collect::<BTreeSet<_>>();
        match inferred.iter().copied().collect::<Vec<_>>().as_slice() {
            [language] => Ok(*language),
            [] => self.single_language().await,
            _ => Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected,
                "batch spans multiple language sessions")),
        }
    }
}

fn running_session(sessions: &mut BTreeMap<LanguageKey, SessionEntry>, language: LanguageKey)
    -> Result<&mut LanguageSession, SymbolError> {
    match sessions.get_mut(&language) {
        Some(SessionEntry::Running(session)) => Ok(session.as_mut()),
        Some(SessionEntry::Failed(error)) => Err(error.clone()),
        None => Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected, "language is not selected")),
    }
}

fn language_for_path(path: &Path) -> Option<LanguageKey> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs" => Some(LanguageKey::TypeScript),
        "py" | "pyi" => Some(LanguageKey::Python),
        "rs" => Some(LanguageKey::Rust),
        "go" => Some(LanguageKey::Go),
        _ => None,
    }
}

fn language_for_overview(request: &OverviewRequest) -> Result<LanguageKey, SymbolError> {
    let languages = request.queries.iter().filter_map(|query| language_for_path(&query.path))
        .collect::<BTreeSet<_>>();
    match languages.iter().copied().collect::<Vec<_>>().as_slice() {
        [language] => Ok(*language),
        _ => Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected,
            "overview batch must identify one language")),
    }
}

fn target_language(target: &crate::SymbolTarget) -> Option<LanguageKey> {
    match target {
        crate::SymbolTarget::Position { path, .. } | crate::SymbolTarget::NamePath { path, .. } => language_for_path(path),
        crate::SymbolTarget::SymbolId { .. } => None,
    }
}

fn validate_find_language(language: LanguageKey, request: &FindSymbolRequest) -> Result<(), SymbolError> {
    if request.queries.iter().filter_map(|query| query.path.as_deref().and_then(language_for_path))
        .any(|inferred| inferred != language) {
        return Err(SymbolError::new(SymbolErrorCode::LanguageNotSelected,
            "query path conflicts with selected language"));
    }
    Ok(())
}
