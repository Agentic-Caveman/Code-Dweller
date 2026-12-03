//! Language-session lifecycle primitives shared by every v1 adapter.

use crate::client::{ClientHooks, LspClient, OperationKind, SymbolCancellation};
use crate::document::{decode_document, DecodedDocument, PositionEncoding};
use crate::evidence::{SymbolOperationEvidence, SymbolRuntimeEvent};
use crate::host::{
    SymbolEvidenceSink, SymbolEventSink, SymbolProcessControl, SymbolProcessSpec,
    SymbolProcessSupervisor, SymbolWorkspaceReader,
};
use crate::limits::{
    INDEXING_WAIT_TIMEOUT, INITIALIZE_TIMEOUT, MAX_CONCURRENT_READS, MAX_QUEUED_REQUESTS, SPAWN_TIMEOUT,
    STDERR_RING_BYTES,
};
use crate::{LanguageKey, SymbolError, SymbolErrorCode, SymbolSteerKind};
use crate::tools::{SemanticContext, ServerIdentity};
use flint_core::{CanonicalProjectIdentity, MutationKind, WorkspaceMutationEventV2};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSessionState {
    Disabled,
    ComponentMissing,
    Installing,
    Starting,
    Initializing,
    Indexing,
    Ready,
    Degraded,
    Crashed,
    Stopping,
    Stopped,
}

#[derive(Debug, Clone)]
pub struct SessionStateMachine {
    state: LanguageSessionState,
}

impl Default for SessionStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStateMachine {
    pub fn new() -> Self {
        Self {
            state: LanguageSessionState::Disabled,
        }
    }

    pub fn state(&self) -> LanguageSessionState {
        self.state
    }

    pub fn transition(&mut self, next: LanguageSessionState) -> Result<(), SymbolError> {
        use LanguageSessionState as S;
        let legal = matches!(
            (self.state, next),
            (S::Disabled, S::ComponentMissing | S::Starting | S::Stopped)
                | (S::ComponentMissing, S::Installing | S::Stopping)
                | (S::Installing, S::Starting | S::ComponentMissing | S::Stopping)
                | (S::Starting, S::Initializing | S::Crashed | S::Stopping)
                | (S::Initializing, S::Indexing | S::Degraded | S::Crashed | S::Stopping)
                | (S::Indexing, S::Ready | S::Degraded | S::Crashed | S::Stopping)
                | (S::Ready, S::Indexing | S::Degraded | S::Crashed | S::Stopping)
                | (S::Degraded, S::Indexing | S::Ready | S::Crashed | S::Stopping)
                | (S::Crashed, S::Starting | S::Stopping)
                | (S::Stopping, S::Stopped)
                | (S::Stopped, S::Disabled | S::Starting)
        );
        if !legal {
            return Err(SymbolError::new(
                SymbolErrorCode::ServerUnhealthy,
                format!("illegal language-session transition: {:?} -> {next:?}", self.state),
            ));
        }
        self.state = next;
        Ok(())
    }
}

/// Two automatic restarts in a rolling minute, with one- then five-second backoff.
#[derive(Debug, Default, Clone)]
pub struct RestartBudget {
    crashes: VecDeque<u64>,
}

impl RestartBudget {
    pub fn record_crash(&mut self, now_millis: u64) -> Option<Duration> {
        while self
            .crashes
            .front()
            .is_some_and(|time| now_millis.saturating_sub(*time) >= 60_000)
        {
            self.crashes.pop_front();
        }
        let delay = match self.crashes.len() {
            0 => Duration::from_secs(1),
            1 => Duration::from_secs(5),
            _ => return None,
        };
        self.crashes.push_back(now_millis);
        Some(delay)
    }

    pub fn reset(&mut self) {
        self.crashes.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerCapability {
    DocumentSymbols,
    WorkspaceSymbols,
    References,
    Rename,
    PrepareRename,
}

#[derive(Debug, Clone)]
pub struct LanguageSessionConfig {
    pub project: CanonicalProjectIdentity,
    pub language: LanguageKey,
    pub process: SymbolProcessSpec,
    pub initialization_options: Value,
    pub server_configuration: Value,
    pub workspace_folders: Value,
    pub required_capabilities: Vec<ServerCapability>,
    pub optional_capabilities: Vec<ServerCapability>,
    pub expected_notifications: Vec<ExpectedNotification>,
    pub initial_gaps: Vec<String>,
    pub child_capabilities: Vec<String>,
    pub adapter_version: u32,
    pub server_identity: ServerIdentity,
    pub catalog_version: String,
    pub policy_fingerprint: String,
    pub settings_fingerprint: String,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedNotification {
    pub method: String,
    pub json_pointer: String,
    pub expected: Value,
    pub required: bool,
}

impl ExpectedNotification {
    pub fn matches(&self, method: &str, params: &Value) -> bool {
        method == self.method
            && params
                .pointer(&self.json_pointer)
                .is_some_and(|value| value == &self.expected)
    }
}

#[derive(Clone)]
pub struct SessionServices {
    pub process: Arc<dyn SymbolProcessSupervisor>,
    pub workspace: Arc<dyn SymbolWorkspaceReader>,
    pub events: Arc<dyn SymbolEventSink>,
    pub evidence: Arc<dyn SymbolEvidenceSink>,
}

#[derive(Debug, Clone, Copy)]
pub struct SessionTimeouts {
    pub spawn: Duration,
    pub initialize: Duration,
    pub indexing_wait: Duration,
    pub shutdown_request: Duration,
    pub exit_wait: Duration,
}

impl Default for SessionTimeouts {
    fn default() -> Self {
        Self {
            spawn: SPAWN_TIMEOUT,
            initialize: INITIALIZE_TIMEOUT,
            indexing_wait: INDEXING_WAIT_TIMEOUT,
            shutdown_request: Duration::from_secs(5),
            exit_wait: Duration::from_secs(2),
        }
    }
}

impl SessionTimeouts {
    pub fn test_defaults() -> Self {
        Self {
            spawn: Duration::from_secs(2),
            initialize: Duration::from_secs(2),
            indexing_wait: Duration::from_secs(2),
            shutdown_request: Duration::from_secs(2),
            exit_wait: Duration::from_secs(2),
        }
    }
}

type BoxRead = Box<dyn AsyncRead + Unpin + Send>;
type BoxWrite = Box<dyn AsyncWrite + Unpin + Send>;

struct OpenDocument {
    decoded: DecodedDocument,
    version: i32,
}

// Reduce readiness notifications on the reader task, before any waiter can
// miss them. Keep only adapter-owned state, not an unbounded queue of logs.
#[derive(Clone, Default)]
struct Readiness {
    workspace_ready: bool,
    rust_health_error: bool,
    typescript_loading_token: Option<Value>,
    typescript_project_loaded: bool,
    identities: Vec<Option<bool>>,
    progress_events: u64,
}

impl Readiness {
    fn observe(&mut self, language: LanguageKey, component: &str, expectations: &[ExpectedNotification], method: &str, params: &Value) -> bool {
        let mut changed = false;
        for (expectation, observed) in expectations.iter().zip(self.identities.iter_mut()) {
            if observed.is_none() && method == expectation.method {
                *observed = Some(expectation.matches(method, params));
                changed = true;
            }
        }
        if language == LanguageKey::Rust && method == "experimental/serverStatus" {
            self.rust_health_error = params.get("health").and_then(Value::as_str) == Some("error");
            self.workspace_ready = rust_analyzer_indexed(method, params) && !self.rust_health_error;
            changed = true;
        } else if component == "pyright" && pyright_workspace_loaded(method, params) {
            self.workspace_ready = true;
            changed = true;
        }
        if language == LanguageKey::TypeScript {
            let before = (self.typescript_loading_token.clone(), self.typescript_project_loaded);
            advance_typescript_loading(&mut self.typescript_loading_token, &mut self.typescript_project_loaded, method, params);
            changed |= before != (self.typescript_loading_token.clone(), self.typescript_project_loaded);
        }
        if method == "$/progress" {
            self.progress_events = self.progress_events.saturating_add(1);
            changed = true;
        }
        changed
    }
}

pub struct LanguageSession {
    config: LanguageSessionConfig,
    services: SessionServices,
    timeouts: SessionTimeouts,
    state: SessionStateMachine,
    generation: u64,
    sequence: u64,
    epoch: u64,
    position_encoding: PositionEncoding,
    client: Option<LspClient<BoxRead, BoxWrite>>,
    readiness: watch::Receiver<Readiness>,
    readiness_gaps: Vec<String>,
    control: Arc<dyn SymbolProcessControl>,
    stderr_task: tokio::task::JoinHandle<Vec<u8>>,
    documents: BTreeMap<PathBuf, OpenDocument>,
    queue: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    restart_budget: RestartBudget,
    evidence_sequence: AtomicU64,
}

impl LanguageSession {
    pub async fn start(
        config: LanguageSessionConfig,
        services: SessionServices,
        timeouts: SessionTimeouts,
    ) -> Result<Self, SymbolError> {
        Self::start_inner(
            config,
            services,
            timeouts,
            1,
            SessionStateMachine::new(),
            0,
            RestartBudget::default(),
        )
        .await
    }

    async fn start_inner(
        config: LanguageSessionConfig,
        services: SessionServices,
        timeouts: SessionTimeouts,
        generation: u64,
        mut state: SessionStateMachine,
        mut sequence: u64,
        restart_budget: RestartBudget,
    ) -> Result<Self, SymbolError> {
        transition_and_emit(
            &mut state,
            LanguageSessionState::Starting,
            &config,
            &services,
            generation,
            &mut sequence,
            "verified component selected",
        )
        .await?;

        let spawned = match tokio::time::timeout(
            timeouts.spawn,
            services.process.spawn_language_server(&config.process),
        )
        .await {
            Ok(Ok(spawned)) => spawned,
            Ok(Err(error)) => {
                let error = SymbolError::new(SymbolErrorCode::ServerStartFailed, error.message);
                record_pre_spawn_failure(&mut state, &config, &services, generation, &mut sequence, &error).await;
                return Err(error);
            }
            Err(_) => {
                let error = SymbolError::new(SymbolErrorCode::ServerStartFailed, "language server spawn timed out");
                record_pre_spawn_failure(&mut state, &config, &services, generation, &mut sequence, &error).await;
                return Err(error);
            }
        };
        let crate::host::SpawnedSymbolProcess {
            stdin,
            stdout,
            stderr,
            control,
        } = spawned;
        let stderr_task = tokio::spawn(read_stderr_ring(stderr));
        let component = config.server_identity.component_id.clone();
        let language = config.language;
        let expectations = config.expected_notifications.clone();
        let (readiness_tx, readiness_rx) = watch::channel(Readiness {
            workspace_ready: language != LanguageKey::Rust && component != "pyright",
            identities: vec![None; expectations.len()],
            ..Readiness::default()
        });
        let configuration = config.server_configuration.clone();
        let workspace_folders = config.workspace_folders.clone();
        let hooks = ClientHooks::new(
            Arc::new(move || configuration.clone()),
            Arc::new(move || workspace_folders.clone()),
        )
        .with_notification_handler(Arc::new(move |method, params| {
            readiness_tx.send_if_modified(|state| state.observe(language, &component, &expectations, method, params));
        }));
        let client = LspClient::start(stdout, stdin, hooks);
        let mut session = Self {
            config,
            services,
            timeouts,
            state,
            generation,
            sequence,
            epoch: 0,
            position_encoding: PositionEncoding::Utf16,
            client: Some(client),
            readiness: readiness_rx,
            readiness_gaps: Vec::new(),
            control,
            stderr_task,
            documents: BTreeMap::new(),
            queue: Arc::new(Semaphore::new(MAX_QUEUED_REQUESTS + MAX_CONCURRENT_READS)),
            reads: Arc::new(Semaphore::new(MAX_CONCURRENT_READS)),
            restart_budget,
            evidence_sequence: AtomicU64::new(0),
        };
        session.transition(LanguageSessionState::Initializing, "process spawned").await?;

        let response = session
            .client()
            .request_with_cancellation(
                session.timeouts.initialize,
                "initialize",
                session.initialize_params(),
                &SymbolCancellation::new(),
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                return Err(session.initialization_failure(error).await);
            }
        };
        let capabilities = match response.get("capabilities").and_then(Value::as_object) {
            Some(capabilities) => capabilities,
            None => {
                let error = SymbolError::new(
                    SymbolErrorCode::ServerInitializationFailed,
                    "initialize result omitted capabilities",
                );
                return Err(session.initialization_failure(error).await);
            }
        };
        let missing_required: Vec<_> = session
            .config
            .required_capabilities
            .iter()
            .copied()
            .filter(|capability| !has_capability(capabilities, *capability))
            .collect();
        if !missing_required.is_empty() {
            let error = SymbolError::new(
                SymbolErrorCode::ServerInitializationFailed,
                format!("server omitted required capabilities: {missing_required:?}"),
            );
            return Err(session.initialization_failure(error).await);
        }
        session.position_encoding = match capabilities.get("positionEncoding").and_then(Value::as_str) {
            Some("utf-8") => PositionEncoding::Utf8,
            _ => PositionEncoding::Utf16,
        };
        let mut gaps: Vec<String> = session.config.initial_gaps.clone();
        gaps.extend(session.config
            .optional_capabilities
            .iter()
            .copied()
            .filter(|capability| !has_capability(capabilities, *capability))
            .map(|capability| format!("missing_optional_{capability:?}").to_ascii_lowercase())
            .collect::<Vec<_>>());
        if let Err(error) = session.client().notify("initialized", json!({})).await {
            return Err(session.initialization_failure(error).await);
        }
        // Identity checks remain mandatory and bounded. Observe them together
        // so out-of-order notifications cannot be consumed by another check.
        let mut identities = session.readiness.clone();
        let _ = tokio::time::timeout(session.timeouts.initialize, async {
            loop {
                if identities.borrow_and_update().identities.iter().all(Option::is_some) {
                    break;
                }
                if identities.changed().await.is_err() { break; }
            }
        }).await;
        let observed = identities.borrow().identities.clone();
        for (expectation, matched) in session.config.expected_notifications.clone().into_iter().zip(observed) {
            let matched = matched == Some(true);
            if !matched && expectation.required {
                let error = SymbolError::new(
                    SymbolErrorCode::ServerInitializationFailed,
                    format!("required server notification failed identity check: {}", expectation.method),
                );
                return Err(session.initialization_failure(error).await);
            }
            if !matched {
                gaps.push(format!("notification_unverified_{}", expectation.method));
            }
        }
        gaps.sort();
        gaps.dedup();
        session.readiness_gaps = gaps;
        session.transition(LanguageSessionState::Indexing, "initialized accepted").await?;
        // Indexing is not the initialize handshake. A bounded initial wait may
        // expire while a healthy server is still working; retain ownership and
        // gate semantic operations until the adapter confirms readiness.
        match session.wait_for_readiness(false, session.timeouts.indexing_wait, &SymbolCancellation::new()).await {
            Ok(()) => session.refresh_readiness().await?,
            Err(error) if error.code == SymbolErrorCode::ServerBusy => {
                session.record_evidence("indexing_pending", None, vec!["workspace_not_ready".into()], Vec::new()).await;
            }
            Err(error) => return Err(session.initialization_failure(error).await),
        }
        Ok(session)
    }

    pub async fn restart_after_crash(
        mut self,
        now_millis: u64,
        reason: &str,
    ) -> Result<Self, SymbolError> {
        if matches!(self.state(), LanguageSessionState::Ready | LanguageSessionState::Degraded | LanguageSessionState::Indexing) {
            self.transition(LanguageSessionState::Crashed, reason).await?;
        }
        if self.state() != LanguageSessionState::Crashed {
            return Err(SymbolError::new(
                SymbolErrorCode::ServerUnhealthy,
                "only a crashed language session can restart",
            ));
        }
        let Some(delay) = self.restart_budget.record_crash(now_millis) else {
            let _ = self.control.terminate().await;
            self.record_evidence("restart_budget_exhausted", Some(SymbolErrorCode::ServerCrashed), Vec::new(), Vec::new()).await;
            return Err(SymbolError::new(
                SymbolErrorCode::ServerCrashed,
                "automatic restart budget exhausted",
            ));
        };
        let _ = self.control.terminate().await;
        self.client = None;
        self.stderr_task.abort();
        tokio::time::sleep(delay).await;
        Self::start_inner(
            self.config.clone(),
            self.services.clone(),
            self.timeouts,
            self.generation + 1,
            self.state,
            self.sequence,
            self.restart_budget,
        )
        .await
    }

    pub fn state(&self) -> LanguageSessionState {
        self.state.state()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn set_initial_epoch(&mut self, epoch: u64) {
        self.epoch = epoch;
    }

    pub fn mutation_epoch(&self) -> u64 {
        self.epoch
    }

    pub fn position_encoding(&self) -> PositionEncoding {
        self.position_encoding
    }

    /// Current bounded request load as `(active_reads, queued_reads)`.
    pub fn request_load(&self) -> (usize, usize) {
        let active = MAX_CONCURRENT_READS - self.reads.available_permits();
        let accepted = MAX_QUEUED_REQUESTS + MAX_CONCURRENT_READS - self.queue.available_permits();
        (active, accepted.saturating_sub(active))
    }

    pub(crate) fn semantic_context(&self) -> SemanticContext {
        SemanticContext {
            project: self.config.project.clone(),
            language: self.config.language,
            generation: self.generation,
            epoch: self.epoch,
            adapter_version: self.config.adapter_version,
            catalog_version: self.config.catalog_version.clone(),
            policy_fingerprint: self.config.policy_fingerprint.clone(),
            settings_fingerprint: self.config.settings_fingerprint.clone(),
            position_encoding: self.position_encoding,
            server: self.config.server_identity.clone(),
        }
    }

    pub(crate) async fn read_versioned_file(&self, path: &Path) -> Result<crate::VersionedFile, SymbolError> {
        self.services.workspace.read_versioned(path).await
    }

    pub async fn request_read(
        &self,
        kind: OperationKind,
        method: &str,
        params: Value,
        cancellation: SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        if !matches!(self.state(), LanguageSessionState::Ready | LanguageSessionState::Degraded | LanguageSessionState::Indexing) {
            return Err(SymbolError::new(SymbolErrorCode::ServerUnhealthy, "language session is not readable"));
        }
        let queue = match Arc::clone(&self.queue).try_acquire_owned() {
            Ok(queue) => queue,
            Err(_) => {
                let error = SymbolError::new(SymbolErrorCode::ServerBusy, "language request queue is full");
                self.record_evidence("request_failed", Some(error.code), Vec::new(), vec![method.into()]).await;
                return Err(error);
            }
        };
        let reads = Arc::clone(&self.reads);
        let active = tokio::select! {
            permit = reads.acquire_owned() => permit.map_err(|_| SymbolError::new(SymbolErrorCode::ServerUnhealthy, "language request gate closed"))?,
            _ = cancellation.cancelled() => {
                let error = SymbolError::new(SymbolErrorCode::RequestCancelled, "request cancelled while queued");
                self.record_evidence("request_cancelled", Some(error.code), Vec::new(), vec![method.into()]).await;
                return Err(error);
            },
        };
        if cancellation.is_cancelled() {
            let error = SymbolError::new(
                SymbolErrorCode::RequestCancelled,
                "request cancelled while queued",
            );
            self.record_evidence("request_cancelled", Some(error.code), Vec::new(), vec![method.into()]).await;
            return Err(error);
        }
        if let Err(error) = self.wait_for_readiness(false, self.timeouts.indexing_wait, &cancellation).await {
            self.record_evidence("request_failed", Some(error.code), vec!["workspace_not_ready".into()], Vec::new()).await;
            return Err(error);
        }
        let result = match self
            .client()
            .request_with_cancellation(kind.default_timeout(), method, params, &cancellation)
            .await
        {
            Ok(result) => Ok(result),
            Err(error) => Err(self.go_toolchain_error(error).await),
        };
        match &result {
            Ok(_) => self.record_evidence("request_completed", None, Vec::new(), vec![method.into()]).await,
            Err(error) => self.record_evidence("request_failed", Some(error.code), Vec::new(), vec![method.into()]).await,
        }
        drop(active);
        drop(queue);
        result
    }

    async fn go_toolchain_error(&self, error: SymbolError) -> SymbolError {
        let error = go_missing_toolchain_error(self.config.language, &self.config.initial_gaps, error);
        if self.config.language != LanguageKey::Go
            || error.code != SymbolErrorCode::OperationUnsupported
            || !error.message.starts_with("server error 0: no package metadata for file ")
        {
            return error;
        }
        let Ok(manifest) = self.services.workspace.read_versioned(Path::new("go.mod")).await else {
            return error;
        };
        let Some((required, available)) = go_toolchain_version_mismatch(
            &manifest.bytes, &self.config.child_capabilities,
        ) else {
            return error;
        };
        SymbolError::new(
            SymbolErrorCode::ProjectToolchainRequired,
            format!("go.mod requires Go {required}, but the verified Go toolchain is {available} (GOTOOLCHAIN=local)"),
        ).with_steer(SymbolSteerKind::ResolveProjectToolchain)
    }


    pub async fn open_document(&mut self, path: &Path) -> Result<(), SymbolError> {
        validate_project_relative(path)?;
        if self.documents.contains_key(path) {
            return Ok(());
        }
        let decoded = decode_document(self.services.workspace.read_versioned(path).await?)?;
        self.client()
            .notify(
                "textDocument/didOpen",
                json!({"textDocument": {
                    "uri": self.document_uri(path),
                    "languageId": language_id(self.config.language),
                    "version": 1,
                    "text": decoded.text
                }}),
            )
            .await?;
        self.documents.insert(path.to_path_buf(), OpenDocument { decoded, version: 1 });
        Ok(())
    }

    pub async fn refresh_readiness(&mut self) -> Result<(), SymbolError> {
        if !matches!(self.state(), LanguageSessionState::Indexing | LanguageSessionState::Ready | LanguageSessionState::Degraded) {
            return Ok(());
        }
        let workspace_ready = self.readiness.borrow().workspace_ready;
        if self.readiness.has_changed().is_err() {
            self.transition(LanguageSessionState::Crashed, "language server transport closed").await?;
        } else if self.state() == LanguageSessionState::Indexing && workspace_ready {
            let ready = self.readiness_gaps.is_empty();
            self.transition(if ready { LanguageSessionState::Ready } else { LanguageSessionState::Degraded },
                if ready { "ready" } else { "optional capability missing" }).await?;
            self.record_evidence(if ready { "ready" } else { "degraded" }, None, self.readiness_gaps.clone(), vec!["initialize".into()]).await;
        } else if self.state() != LanguageSessionState::Indexing && !workspace_ready {
            self.transition(LanguageSessionState::Indexing, "server reports project indexing").await?;
        }
        Ok(())
    }

    async fn wait_for_readiness(
        &self,
        typescript: bool,
        budget: Duration,
        cancellation: &SymbolCancellation,
    ) -> Result<(), SymbolError> {
        let mut readiness = self.readiness.clone();
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            if cancellation.is_cancelled() {
                return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "project indexing wait cancelled"));
            }
            if readiness.has_changed().is_err() {
                return Err(SymbolError::new(SymbolErrorCode::ServerCrashed, "language server transport closed while waiting for project readiness"));
            }
            {
                let state = readiness.borrow_and_update();
                if state.workspace_ready && (!typescript || state.typescript_project_loaded) {
                    return Ok(());
                }
            }
            tokio::select! {
                _ = cancellation.cancelled() => return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "project indexing wait cancelled")),
                _ = tokio::time::sleep_until(deadline) => {
                    let state = readiness.borrow();
                    return Err(SymbolError::new(SymbolErrorCode::ServerBusy, format!(
                        "{} has not confirmed project readiness ({} progress notifications{}); session retained, retry when indexing completes",
                        self.config.server_identity.component_id, state.progress_events,
                        if state.rust_health_error { ", Rust Analyzer reports health=error" } else { "" }
                    )).with_steer(SymbolSteerKind::RetrySymbolOperation));
                }
                changed = readiness.changed() => {
                    if changed.is_err() {
                        return Err(SymbolError::new(SymbolErrorCode::ServerCrashed, "language server transport closed while waiting for project readiness"));
                    }
                }
            }
        }
    }

    pub(crate) async fn ensure_workspace_ready(&mut self, cancellation: &SymbolCancellation) -> Result<(), SymbolError> {
        self.refresh_readiness().await?;
        let result = self.wait_for_readiness(false, self.timeouts.indexing_wait, cancellation).await;
        self.refresh_readiness().await?;
        result
    }

    pub(crate) async fn ensure_typescript_project_loaded(
        &mut self,
        cancellation: &SymbolCancellation,
    ) -> Result<(), SymbolError> {
        if self.config.language != LanguageKey::TypeScript {
            return Ok(());
        }
        self.wait_for_readiness(true, self.timeouts.indexing_wait, cancellation).await
    }

    pub async fn synchronize(&mut self, event: &WorkspaceMutationEventV2) -> Result<(), SymbolError> {
        if event.project.project_id != self.config.project.project_id || event.epoch <= self.epoch {
            return Err(SymbolError::new(SymbolErrorCode::AddressStale, "mutation event is for a stale or different project"));
        }
        self.epoch = event.epoch;
        if !event.complete || event.paths.iter().any(|path| path.kind == MutationKind::CoverageLost) {
            self.close_all_documents().await?;
            return Ok(());
        }
        for mutation in &event.paths {
            match mutation.kind {
                MutationKind::Modified if self.documents.contains_key(&mutation.path) => {
                    let decoded = decode_document(self.services.workspace.read_versioned(&mutation.path).await?)?;
                    if self
                        .documents
                        .get(&mutation.path)
                        .is_some_and(|document| document.decoded.identity == decoded.identity)
                    {
                        continue;
                    }
                    let version = self.documents.get(&mutation.path).map_or(1, |document| document.version + 1);
                    self.client().notify("textDocument/didChange", json!({
                        "textDocument": {"uri": self.document_uri(&mutation.path), "version": version},
                        "contentChanges": [{"text": decoded.text}]
                    })).await?;
                    self.documents.insert(mutation.path.clone(), OpenDocument { decoded, version });
                }
                MutationKind::Removed => self.close_document(&mutation.path).await?,
                MutationKind::Renamed => {
                    if let Some(old) = &mutation.renamed_from {
                        let was_open = self.documents.contains_key(old);
                        self.close_document(old).await?;
                        if was_open {
                            self.open_document(&mutation.path).await?;
                        }
                    }
                }
                MutationKind::Created | MutationKind::Modified | MutationKind::CoverageLost => {}
            }
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<(), SymbolError> {
        if self.state() == LanguageSessionState::Stopped {
            return Ok(());
        }
        self.transition(LanguageSessionState::Stopping, "shutdown requested").await?;
        self.close_all_documents().await?;
        if let Some(client) = &self.client {
            let _ = client
                .request_with_timeout(self.timeouts.shutdown_request, "shutdown", Value::Null)
                .await;
            let _ = client.notify("exit", Value::Null).await;
        }
        if tokio::time::timeout(self.timeouts.exit_wait, self.control.wait()).await.is_err() {
            self.control.terminate().await?;
        }
        self.client = None;
        self.stderr_task.abort();
        self.transition(LanguageSessionState::Stopped, "process reaped").await?;
        self.record_evidence("stopped", None, Vec::new(), vec!["shutdown".into(), "exit".into()]).await;
        Ok(())
    }

    fn client(&self) -> &LspClient<BoxRead, BoxWrite> {
        self.client.as_ref().expect("active session owns a client")
    }

    fn initialize_params(&self) -> Value {
        let mut params = json!({
            "processId": null,
            "rootUri": self.document_uri(Path::new("")),
            // Servers such as Pyright load projects from initialize, not from
            // rootUri or a later workspace/workspaceFolders request alone.
            "workspaceFolders": self.config.workspace_folders.clone(),
            "capabilities": {
                "general": {"positionEncodings": ["utf-8", "utf-16"]},
                "textDocument": {
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                    "references": {},
                    "rename": {"prepareSupport": true},
                    "synchronization": {"dynamicRegistration": false, "didSave": false}
                },
                "workspace": {"workspaceFolders": true},
                "window": {"workDoneProgress": true}
            },
            "initializationOptions": self.config.initialization_options
        });
        if self.config.language == LanguageKey::Rust {
            params["capabilities"]["experimental"] = json!({"serverStatusNotification": true});
        }
        params
    }

    pub(crate) fn document_uri(&self, path: &Path) -> String {
        let path = self
            .config
            .project
            .canonical_root
            .join(path)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(unc) = path.strip_prefix("//?/UNC/") {
            format!("file://{unc}")
        } else {
            let path = path.strip_prefix("//?/").unwrap_or(&path);
            format!("file:///{}", path.trim_start_matches('/'))
        }
    }

    async fn close_document(&mut self, path: &Path) -> Result<(), SymbolError> {
        if self.documents.remove(path).is_some() {
            self.client().notify("textDocument/didClose", json!({
                "textDocument": {"uri": self.document_uri(path)}
            })).await?;
        }
        Ok(())
    }

    async fn close_all_documents(&mut self) -> Result<(), SymbolError> {
        let paths: Vec<_> = self.documents.keys().cloned().collect();
        for path in paths {
            self.close_document(&path).await?;
        }
        Ok(())
    }

    async fn transition(&mut self, next: LanguageSessionState, reason: &str) -> Result<(), SymbolError> {
        transition_and_emit(
            &mut self.state,
            next,
            &self.config,
            &self.services,
            self.generation,
            &mut self.sequence,
            reason,
        )
        .await
    }

    async fn initialization_failure(&mut self, error: SymbolError) -> SymbolError {
        let _ = self.transition(LanguageSessionState::Crashed, "initialization failed").await;
        let _ = self.control.terminate().await;
        self.client = None;
        self.stderr_task.abort();
        self.record_evidence(
            "initialization_failed",
            Some(SymbolErrorCode::ServerInitializationFailed),
            Vec::new(),
            vec!["initialize".into()],
        )
        .await;
        SymbolError::new(SymbolErrorCode::ServerInitializationFailed, error.message)
    }

    async fn record_evidence(
        &self,
        outcome: &str,
        error_code: Option<SymbolErrorCode>,
        gaps: Vec<String>,
        lsp_methods: Vec<String>,
    ) {
        let evidence_sequence = self.evidence_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.services.evidence.record(SymbolOperationEvidence {
            schema_version: 1,
            evidence_id: format!("evidence-{}-{evidence_sequence}", self.config.operation_id),
            operation_id: self.config.operation_id.clone(),
            project: self.config.project.clone(),
            mutation_epoch: self.epoch,
            language: self.config.language,
            generation: self.generation,
            lsp_methods,
            cache_source_evidence_id: None,
            cache_key_sha256: None,
            no_new_lsp_request: false,
            outcome: outcome.into(),
            error_code,
            gaps,
        }).await;
    }
}

impl LanguageSession {
    pub(crate) async fn record_cache_hit(&self, hit: crate::cache::CacheHitEvidence) -> Result<(), SymbolError> {
        self.services.evidence.record(SymbolOperationEvidence {
            schema_version: 1,
            evidence_id: hit.evidence_id,
            operation_id: self.config.operation_id.clone(),
            project: self.config.project.clone(),
            mutation_epoch: self.epoch,
            language: self.config.language,
            generation: self.generation,
            lsp_methods: Vec::new(),
            cache_source_evidence_id: Some(hit.source_evidence_id),
            cache_key_sha256: Some(hit.cache_key_sha256),
            no_new_lsp_request: hit.no_new_lsp_request,
            outcome: "cache_hit".into(),
            error_code: None,
            gaps: vec!["no_new_lsp_request".into()],
        }).await
    }
}

async fn record_pre_spawn_failure(
    state: &mut SessionStateMachine,
    config: &LanguageSessionConfig,
    services: &SessionServices,
    generation: u64,
    sequence: &mut u64,
    error: &SymbolError,
) {
    let _ = transition_and_emit(
        state,
        LanguageSessionState::Crashed,
        config,
        services,
        generation,
        sequence,
        "spawn failed",
    )
    .await;
    let _ = services.evidence.record(SymbolOperationEvidence {
        schema_version: 1,
        evidence_id: format!("evidence-{}-spawn", config.operation_id),
        operation_id: config.operation_id.clone(),
        project: config.project.clone(),
        mutation_epoch: 0,
        language: config.language,
        generation,
        lsp_methods: Vec::new(),
        cache_source_evidence_id: None,
        cache_key_sha256: None,
        no_new_lsp_request: false,
        outcome: "start_failed".into(),
        error_code: Some(error.code),
        gaps: Vec::new(),
    }).await;
}

async fn transition_and_emit(
    state: &mut SessionStateMachine,
    next: LanguageSessionState,
    config: &LanguageSessionConfig,
    services: &SessionServices,
    generation: u64,
    sequence: &mut u64,
    reason: &str,
) -> Result<(), SymbolError> {
    let previous = state.state();
    state.transition(next)?;
    *sequence += 1;
    services.events.emit(SymbolRuntimeEvent {
        schema_version: 1,
        project: config.project.clone(),
        language: config.language,
        generation,
        sequence: *sequence,
        previous_state: previous,
        state: next,
        reason: reason.into(),
        operation_id: config.operation_id.clone(),
    }).await
}

fn has_capability(map: &serde_json::Map<String, Value>, capability: ServerCapability) -> bool {
    let present = |name: &str| map.get(name).is_some_and(|value| value != &Value::Bool(false) && !value.is_null());
    match capability {
        ServerCapability::DocumentSymbols => present("documentSymbolProvider"),
        ServerCapability::WorkspaceSymbols => present("workspaceSymbolProvider"),
        ServerCapability::References => present("referencesProvider"),
        ServerCapability::Rename => present("renameProvider"),
        ServerCapability::PrepareRename => map.get("renameProvider").is_some_and(|value| {
            value.get("prepareProvider").and_then(Value::as_bool).unwrap_or(false)
        }),
    }
}

fn validate_project_relative(path: &Path) -> Result<(), SymbolError> {
    if path.is_absolute() || path.components().any(|component| !matches!(component, std::path::Component::Normal(_))) {
        return Err(SymbolError::new(SymbolErrorCode::PathOutsideProject, "document path must be project-relative"));
    }
    Ok(())
}

fn language_id(language: LanguageKey) -> &'static str {
    match language {
        LanguageKey::Rust => "rust",
        LanguageKey::Python => "python",
        LanguageKey::TypeScript => "typescript",
        LanguageKey::Go => "go",
    }
}

async fn read_stderr_ring(mut stderr: BoxRead) -> Vec<u8> {
    let mut ring = VecDeque::with_capacity(STDERR_RING_BYTES);
    let mut chunk = [0u8; 8192];
    while let Ok(read) = stderr.read(&mut chunk).await {
        if read == 0 { break; }
        for byte in &chunk[..read] {
            if ring.len() == STDERR_RING_BYTES {
                ring.pop_front();
            }
            ring.push_back(*byte);
        }
    }
    ring.into_iter().collect()
}

// Pyright 1.1.411 SourceFileScanner._finish emits these exact English messages.
// This is a startup signal only; unrelated log messages cannot mark it ready.
fn pyright_workspace_loaded(method: &str, params: &Value) -> bool {
    if method != "window/logMessage" {
        return false;
    }
    let Some(message) = params.get("message").and_then(Value::as_str) else {
        return false;
    };
    if message == "No source files found." {
        return true;
    }
    let Some(rest) = message.strip_prefix("Found ") else {
        return false;
    };
    let Some((count, suffix)) = rest.split_once(" source ") else {
        return false;
    };
    matches!(suffix, "file" | "files")
        && !count.is_empty()
        && count.bytes().all(|byte| byte.is_ascii_digit())
        && count.parse::<u64>().is_ok_and(|count| count > 0)
}

fn rust_analyzer_indexed(method: &str, params: &Value) -> bool {
    method == "experimental/serverStatus" && params.get("quiescent") == Some(&Value::Bool(true))
}

fn go_missing_toolchain_error(language: LanguageKey, gaps: &[String], error: SymbolError) -> SymbolError {
    if language == LanguageKey::Go
        && gaps.iter().any(|gap| gap == "project_toolchain_missing")
        && error.code == SymbolErrorCode::OperationUnsupported
        && error.message == "server error 0: no views"
    {
        return SymbolError::new(
            SymbolErrorCode::ProjectToolchainRequired,
            "gopls could not create a Go project view without a verified Go toolchain (server error 0: no views)",
        ).with_steer(SymbolSteerKind::ResolveProjectToolchain);
    }
    error
}

fn go_release_parts(version: &str) -> Option<(u32, u32, u32)> {
    let mut fields = version.split('.');
    let major = fields.next()?.parse().ok()?;
    let minor = fields.next()?.parse().ok()?;
    let patch = fields.next().map_or(Some(0), |part| part.parse().ok())?;
    fields.next().is_none().then_some((major, minor, patch))
}

fn go_toolchain_version_mismatch(manifest: &[u8], capabilities: &[String]) -> Option<(String, String)> {
    if manifest.len() > 64 * 1024 { return None; }
    let text = std::str::from_utf8(manifest).ok()?;
    let required = text.lines().find_map(|line| {
        let mut words = line.split_ascii_whitespace();
        (words.next() == Some("go")).then(|| words.next()).flatten()
    })?;
    let available = capabilities.iter().find_map(|value| value.strip_prefix("go@"))?;
    (go_release_parts(required)? > go_release_parts(available)?)
        .then(|| (required.to_string(), available.to_string()))
}

fn advance_typescript_loading(
    loading_token: &mut Option<Value>, loaded: &mut bool, method: &str, params: &Value,
) {
    if method != "$/progress" { return; }
    let Some(token) = params.get("token") else { return; };
    match params.pointer("/value/kind").and_then(Value::as_str) {
        Some("begin") if params.pointer("/value/title").and_then(Value::as_str)
            == Some("Initializing JS/TS language features…") => {
                *loading_token = Some(token.clone());
                *loaded = false;
            }
        Some("end") if loading_token.as_ref() == Some(token) => {
            *loading_token = None;
            *loaded = true;
        }
        _ => {}
    }
}

#[cfg(test)]
mod rust_readiness_tests {
    use super::rust_analyzer_indexed;
    use serde_json::json;

    #[test]
    fn rust_project_waits_for_server_reported_quiescence() {
        assert!(!rust_analyzer_indexed("experimental/serverStatus", &json!({"health":"ok","quiescent":false})));
        assert!(!rust_analyzer_indexed("$/progress", &json!({"quiescent":true})));
        assert!(!rust_analyzer_indexed("experimental/serverStatus", &json!({"health":"ok"})));
        assert!(rust_analyzer_indexed("experimental/serverStatus", &json!({"health":"warning","quiescent":true})));
    }
}

#[cfg(test)]
mod typescript_readiness_tests {
    use super::advance_typescript_loading;
    use serde_json::json;

    #[test]
    fn project_loading_requires_matched_type_script_begin_and_end() {
        let mut token = None;
        let mut loaded = false;
        let notify = |token: &mut _, loaded: &mut _, event| advance_typescript_loading(token, loaded, "$/progress", &event);
        notify(&mut token, &mut loaded, json!({"token":"other","value":{"kind":"begin","title":"Compiling"}}));
        assert!(!loaded);
        notify(&mut token, &mut loaded, json!({"token":"project-1","value":{"kind":"begin","title":"Initializing JS/TS language features…"}}));
        assert!(!loaded);
        notify(&mut token, &mut loaded, json!({"token":"wrong","value":{"kind":"end"}}));
        assert!(!loaded);
        notify(&mut token, &mut loaded, json!({"token":"project-1","value":{"kind":"end"}}));
        assert!(loaded);
        notify(&mut token, &mut loaded, json!({"token":"project-2","value":{"kind":"begin","title":"Initializing JS/TS language features…"}}));
        assert!(!loaded);
    }
}

#[cfg(test)]
mod go_toolchain_error_tests {
    use super::{go_missing_toolchain_error, go_toolchain_version_mismatch};
    use crate::{LanguageKey, SymbolError, SymbolErrorCode, SymbolSteerKind};

    #[test]
    fn only_go_no_views_with_missing_toolchain_maps_to_actionable_error() {
        let gaps = vec!["project_toolchain_missing".into()];
        let response = || SymbolError::new(SymbolErrorCode::OperationUnsupported, "server error 0: no views");
        let missing = go_missing_toolchain_error(LanguageKey::Go, &gaps, response());
        assert_eq!(missing.code, SymbolErrorCode::ProjectToolchainRequired);
        assert_eq!(missing.steer.unwrap().kind, SymbolSteerKind::ResolveProjectToolchain);
        assert_eq!(go_missing_toolchain_error(LanguageKey::Go, &[], response()).code, SymbolErrorCode::OperationUnsupported);
        assert_eq!(go_missing_toolchain_error(LanguageKey::Rust, &gaps, response()).code, SymbolErrorCode::OperationUnsupported);
        assert_eq!(go_missing_toolchain_error(LanguageKey::Go, &gaps, SymbolError::new(SymbolErrorCode::OperationUnsupported, "server error 0: another failure")).message, "server error 0: another failure");
    }

    #[test]
    fn unsupported_go_mod_version_requires_a_verified_newer_compiler() {
        let verified = vec!["go@1.26.5".to_string()];
        assert_eq!(
            go_toolchain_version_mismatch(b"module fixture\r\n\r\ngo 1.99.0\r\n", &verified),
            Some(("1.99.0".into(), "1.26.5".into())),
        );
        for manifest in [
            b"module fixture\ngo 1.23\n".as_slice(),
            b"module fixture\ngo 1.26.5\n".as_slice(),
            b"module fixture\ngo wrong\n".as_slice(),
            b"module fixture\n".as_slice(),
        ] {
            assert_eq!(go_toolchain_version_mismatch(manifest, &verified), None);
        }
        assert_eq!(go_toolchain_version_mismatch(b"go 1.99.0\n", &[]), None);
        assert_eq!(go_toolchain_version_mismatch(b"go 1.99.0\n", &["go@unknown".into()]), None);
    }
}

#[cfg(test)]
mod pyright_readiness_tests {
    use super::pyright_workspace_loaded;
    use serde_json::json;

    #[test]
    fn only_a_source_scan_completion_marks_pyright_ready() {
        for message in ["Found 1 source file", "Found 12 source files", "No source files found."] {
            assert!(pyright_workspace_loaded("window/logMessage", &json!({"message": message})));
        }
        for message in ["Starting service", "Found a cycle", "Found many source files", "Found 0 source files", "Found 1 source files outside the project"] {
            assert!(!pyright_workspace_loaded("window/logMessage", &json!({"message": message})));
        }
        assert!(!pyright_workspace_loaded("window/showMessage", &json!({"message": "Found 1 source file"})));
        assert!(!pyright_workspace_loaded("window/logMessage", &json!({})));
    }
}
