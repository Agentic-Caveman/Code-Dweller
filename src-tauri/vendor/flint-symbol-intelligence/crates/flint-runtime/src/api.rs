use crate::builtins::{
    interpret_builtin_effects_with_home, parse_timeout_plan, plan_exit, plan_xargs,
    run_builtin_with_effects, run_sleep, BuiltinEffects, BuiltinOutput, DuEntrySnapshot, DuPlan,
    DuTargetSnapshot, DuTraversalSnapshot, ExitPlan, FOUNDATION_BUILTINS,
    XARGS_CHILD_FAILURE_STATUS,
};
use crate::evidence::{EvidenceEvent, OperationIdentity};
use crate::host::{
    AuthorizationRequest, CapabilityProbe, CapabilityRequest, CapabilityResolution,
    CapabilityResolver, EventSink, EvidenceSink, HostError, PolicyDecision, PolicyEngine,
    RuntimeEvent, WorkspaceMutationSink,
};
use async_trait::async_trait;
use flint_core::{
    check, command_substitutions, expand_word, parse, ErrorCode, ExpansionContext,
    ExpansionStatus, FlintError, RedirectionKind, Steer, SubstitutionResult,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionRequest {
    pub script: String,
    pub cwd: PathBuf,
    pub state_root: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub limits: ExecutionLimits,
    pub correlation: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionLimits {
    pub timeout: Duration,
    pub stdout_retained_bytes: usize,
    pub stderr_retained_bytes: usize,
    pub combined_observed_bytes: u64,
    pub network_response_bytes: u64,
    pub archive_entries: u64,
    pub archive_expanded_bytes: u64,
    pub process_count: u32,
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            stdout_retained_bytes: 1024 * 1024,
            stderr_retained_bytes: 1024 * 1024,
            combined_observed_bytes: 64 * 1024 * 1024,
            network_response_bytes: 16 * 1024 * 1024,
            archive_entries: u64::MAX,
            archive_expanded_bytes: u64::MAX,
            process_count: 32,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ExecutionOutcome {
    Completed,
    Denied,
    TimedOut,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OutputDescriptor {
    pub retained: Vec<u8>,
    pub observed_bytes: u64,
    pub sha256: String,
    pub truncated: bool,
}

impl OutputDescriptor {
    pub fn from_bytes(bytes: &[u8], retained_limit: usize) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Self {
            retained: bytes[..bytes.len().min(retained_limit)].to_vec(),
            observed_bytes: bytes.len() as u64,
            sha256: format!("{:x}", hasher.finalize()),
            truncated: bytes.len() > retained_limit,
        }
    }
}

// Not `Eq`: evidence fields carry `serde_json::Value`, which is only `PartialEq`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionResult {
    pub execution_id: String,
    pub outcome: ExecutionOutcome,
    pub shell_exit_code: Option<i32>,
    pub stdout: OutputDescriptor,
    pub stderr: OutputDescriptor,
    pub evidence: Vec<EvidenceEvent>,
    pub runtime_error: Option<FlintError>,
}

pub struct FlintRuntimeBuilder {
    policy: Option<Arc<dyn PolicyEngine>>,
    capabilities: Option<Arc<dyn CapabilityResolver>>,
    evidence: Option<Arc<dyn EvidenceSink>>,
    events: Option<Arc<dyn EventSink>>,
    mutations: Option<Arc<dyn WorkspaceMutationSink>>,
    #[cfg(feature = "symbols")]
    symbol_session_provider: Option<Arc<dyn crate::symbols::SymbolSessionProvider>>,
    #[cfg(feature = "symbols")]
    symbol_trust_provider: Option<Arc<dyn crate::symbols::SymbolTrustProvider>>,
    #[cfg(feature = "symbols")]
    symbol_approval_broker: Option<Arc<crate::symbols::SymbolApprovalBroker>>,
    #[cfg(feature = "symbols")]
    symbol_artifact_provider: Option<Arc<dyn flint_symbols::ComponentArtifactProvider>>,
    #[cfg(feature = "symbols")]
    symbol_state_root: Option<std::path::PathBuf>,
    /// C15: trusted preference evidence. See [`crate::preference`].
    preference: crate::preference::PreferenceContext,
}

impl Default for FlintRuntimeBuilder {
    fn default() -> Self {
        Self::new()
    }
}
impl FlintRuntimeBuilder {
    pub fn new() -> Self {
        Self {
            policy: None,
            capabilities: None,
            evidence: None,
            events: None,
            mutations: None,
            #[cfg(feature = "symbols")]
            symbol_session_provider: None,
            #[cfg(feature = "symbols")]
            symbol_trust_provider: None,
            #[cfg(feature = "symbols")]
            symbol_approval_broker: None,
            #[cfg(feature = "symbols")]
            symbol_artifact_provider: None,
            #[cfg(feature = "symbols")]
            symbol_state_root: None,
            preference: crate::preference::PreferenceContext::none(),
        }
    }
    /// C15: express the trusted preference evidence for every execution this
    /// runtime performs.
    ///
    /// It lives on the runtime rather than on [`ExecutionRequest`] because it is
    /// a property of the host/session — the user's stated intent and the
    /// project's package manager do not change between two scripts in one
    /// session — and because that keeps it structurally outside anything a
    /// script can influence. The default is "no trusted evidence", which is the
    /// canonical-preference case.
    pub fn preference(mut self, value: crate::preference::PreferenceContext) -> Self {
        self.preference = value;
        self
    }
    pub fn policy_engine(mut self, value: Arc<dyn PolicyEngine>) -> Self {
        self.policy = Some(value);
        self
    }
    pub fn capability_resolver(mut self, value: Arc<dyn CapabilityResolver>) -> Self {
        self.capabilities = Some(value);
        self
    }
    pub fn evidence_sink(mut self, value: Arc<dyn EvidenceSink>) -> Self {
        self.evidence = Some(value);
        self
    }
    pub fn event_sink(mut self, value: Arc<dyn EventSink>) -> Self {
        self.events = Some(value);
        self
    }
    pub fn mutation_sink(mut self, value: Arc<dyn WorkspaceMutationSink>) -> Self {
        self.mutations = Some(value);
        self
    }
    #[cfg(feature = "symbols")]
    pub fn symbol_session_provider(mut self, value: Arc<dyn crate::symbols::SymbolSessionProvider>) -> Self {
        self.symbol_session_provider = Some(value);
        self
    }
    #[cfg(feature = "symbols")]
    pub fn symbol_trust_provider(mut self, value: Arc<dyn crate::symbols::SymbolTrustProvider>) -> Self {
        self.symbol_trust_provider = Some(value);
        self
    }
    #[cfg(feature = "symbols")]
    pub fn symbol_approval_broker(mut self, value: Arc<crate::symbols::SymbolApprovalBroker>) -> Self {
        self.symbol_approval_broker = Some(value);
        self
    }
    #[cfg(feature = "symbols")]
    pub fn symbol_artifact_provider(mut self, value: Arc<dyn flint_symbols::ComponentArtifactProvider>) -> Self {
        self.symbol_artifact_provider = Some(value);
        self
    }
    #[cfg(feature = "symbols")]
    pub fn symbol_state_root(mut self, value: std::path::PathBuf) -> Self {
        self.symbol_state_root = Some(value);
        self
    }
    pub fn build(self) -> Result<FlintRuntime, crate::host::BuilderError> {
        let mut missing = Vec::new();
        if self.policy.is_none() {
            missing.push("policy");
        }
        if self.capabilities.is_none() {
            missing.push("capabilities");
        }
        if self.evidence.is_none() {
            missing.push("evidence");
        }
        if self.events.is_none() {
            missing.push("events");
        }
        if self.mutations.is_none() {
            missing.push("mutations");
        }
        if !missing.is_empty() {
            return Err(crate::host::BuilderError { missing });
        }
        #[cfg(feature = "symbols")]
        let symbols = match (
            self.symbol_session_provider,
            self.symbol_trust_provider,
            self.symbol_approval_broker,
            self.symbol_artifact_provider,
            self.symbol_state_root,
        ) {
            (Some(session), Some(trust), Some(approval), Some(artifacts), Some(state_root)) => {
                Some(Arc::new(crate::symbols::SymbolRuntimeManager::new(
                    session,
                    trust,
                    approval,
                    artifacts,
                    state_root,
                    self.evidence.as_ref().unwrap().clone(),
                    self.events.as_ref().unwrap().clone(),
                )))
            }
            _ => None,
        };
        Ok(FlintRuntime {
            services: RuntimeServices {
                policy: self.policy.unwrap(),
                capabilities: self.capabilities.unwrap(),
                evidence: self.evidence.unwrap(),
                events: self.events.unwrap(),
                mutations: self.mutations.unwrap(),
                projects: Arc::new(crate::project::ProjectRegistry::new()),
                #[cfg(feature = "symbols")]
                symbols,
                preference: self.preference,
            },
        })
    }
}

struct RuntimeServices {
    policy: Arc<dyn PolicyEngine>,
    capabilities: Arc<dyn CapabilityResolver>,
    evidence: Arc<dyn EvidenceSink>,
    events: Arc<dyn EventSink>,
    mutations: Arc<dyn WorkspaceMutationSink>,
    projects: Arc<crate::project::ProjectRegistry>,
    #[cfg(feature = "symbols")]
    symbols: Option<Arc<crate::symbols::SymbolRuntimeManager>>,
    /// C15: trusted preference evidence. It travels with the services because
    /// that is exactly the set of host-supplied facts every dispatch path
    /// already receives, and because it keeps the value structurally outside
    /// anything a script can influence.
    preference: crate::preference::PreferenceContext,
}
impl Clone for RuntimeServices {
    fn clone(&self) -> Self {
        Self {
            policy: self.policy.clone(),
            capabilities: self.capabilities.clone(),
            evidence: self.evidence.clone(),
            events: self.events.clone(),
            mutations: self.mutations.clone(),
            projects: self.projects.clone(),
            #[cfg(feature = "symbols")]
            symbols: self.symbols.clone(),
            preference: self.preference.clone(),
        }
    }
}

pub struct FlintRuntime {
    services: RuntimeServices,
}

pub struct ProjectHandle {
    lease: crate::project::ProjectLease,
    #[cfg(feature = "symbols")]
    symbols: Option<Arc<crate::symbols::ProjectSymbolState>>,
}

impl std::ops::Deref for ProjectHandle {
    type Target = crate::project::ProjectLease;

    fn deref(&self) -> &Self::Target {
        &self.lease
    }
}

impl ProjectHandle {
    #[cfg(feature = "symbols")]
    pub fn symbols(&self) -> crate::symbols::ProjectSymbols {
        crate::symbols::ProjectSymbols::new(self.symbols.clone(), self.lease.identity().clone())
    }
}
impl FlintRuntime {
    pub fn builder() -> FlintRuntimeBuilder {
        FlintRuntimeBuilder::new()
    }

    /// The exact policy installed by the trusted embedding host. This accessor
    /// neither changes a decision nor grants authority; operator delivery and
    /// command execution must consult the same service instance.
    pub fn policy_engine(&self) -> Arc<dyn PolicyEngine> {
        Arc::clone(&self.services.policy)
    }

    /// The shared project-session registry. A lease acquired here shares the
    /// same mutation epoch and subscriptions as command executions for the
    /// same canonical project.
    pub fn projects(&self) -> &Arc<crate::project::ProjectRegistry> {
        &self.services.projects
    }

    /// Acquire a project lease, joining any live session for the same
    /// canonical root.
    pub async fn open_project(&self, root: &std::path::Path) -> Result<ProjectHandle, FlintError> {
        let lease = self.services.projects.lease(root).map_err(|error| {
            FlintError::new(ErrorCode::InternalError, format!("project open failed: {error}"))
        })?;
        #[cfg(feature = "symbols")]
        let symbols = self
            .services
            .symbols
            .as_ref()
            .map(|manager| manager.project(&lease))
            .transpose()
            .map_err(|error| FlintError::new(ErrorCode::InternalError, error.message))?;
        Ok(ProjectHandle {
            lease,
            #[cfg(feature = "symbols")]
            symbols,
        })
    }

    #[cfg(feature = "symbols")]
    pub fn symbol_approval_control(&self) -> Option<Arc<crate::symbols::SymbolApprovalBroker>> {
        self.services.symbols.as_ref().map(|manager| manager.approval())
    }

    pub async fn start(&self, request: ExecutionRequest) -> Result<ExecutionHandle, FlintError> {
        let id = execution_id(&request);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (result_tx, result_rx) = oneshot::channel();
        let (events_tx, _) = broadcast::channel(64);
        let services = self.services.clone();
        let public_events = events_tx.clone();
        let task_id = id.clone();
        tokio::spawn(async move {
            let host_events = services.events.clone();
            let limits = request.limits.clone();
            let budget = ExecutionBudget::default();
            let started = RuntimeEvent::Started {
                execution_id: task_id.clone(),
            };
            let _ = public_events.send(started.clone());
            let startup_error = host_events.emit(started).await.err().map(host_error);
            let mut result = if let Some(error) = startup_error {
                failed_result(
                    task_id.clone(),
                    ExecutionOutcome::Failed,
                    error.cleanup(true),
                    &limits,
                )
            } else if let Err(error) = check(&request.script) {
                failed_result(
                    task_id.clone(),
                    ExecutionOutcome::Failed,
                    error.cleanup(true),
                    &limits,
                )
            } else {
                let timeout = limits.timeout;
                let cancel_reason = Arc::new(AtomicU8::new(0));
                let coordinator_reason = cancel_reason.clone();
                let (execution_cancel_tx, execution_cancel_rx) = oneshot::channel();
                let coordinator = tokio::spawn(async move {
                    let deadline = tokio::time::sleep(timeout);
                    tokio::pin!(deadline);
                    tokio::select! {
                        cancellation = cancel_rx => {
                            if cancellation.is_ok() {
                                coordinator_reason.store(1, Ordering::Release);
                            } else {
                                deadline.await;
                                coordinator_reason.store(2, Ordering::Release);
                            }
                        }
                        _ = &mut deadline => coordinator_reason.store(2, Ordering::Release),
                    }
                    let _ = execution_cancel_tx.send(());
                });
                let execution = execute_request(
                    request,
                    task_id.clone(),
                    services.clone(),
                    execution_cancel_rx,
                    cancel_reason,
                    public_events.clone(),
                    &budget,
                    "root".into(),
                    None,
                    true,
                    0,
                )
                .await;
                coordinator.abort();
                match execution {
                    Ok(outcome) => outcome.result,
                    Err(error) => {
                        let execution_outcome = match error.code {
                            ErrorCode::PolicyDenied
                            | ErrorCode::ApprovalRequired
                            | ErrorCode::CapabilityRequired
                            | ErrorCode::CapabilityUnknown
                            | ErrorCode::NetworkDenied
                            | ErrorCode::SecretEgressDenied => ExecutionOutcome::Denied,
                            ErrorCode::TimedOut => ExecutionOutcome::TimedOut,
                            ErrorCode::Cancelled => ExecutionOutcome::Cancelled,
                            _ => ExecutionOutcome::Failed,
                        };
                        let (stdout, stderr) = budget.output_snapshot();
                        failed_result_with_output_evidence(
                            task_id.clone(),
                            execution_outcome,
                            error.cleanup(true),
                            &limits,
                            stdout,
                            stderr,
                            budget.evidence_snapshot(),
                        )
                    }
                }
            };

            result.evidence = budget.evidence_snapshot();
            if result.outcome != ExecutionOutcome::Completed {
                let (partial_stdout, partial_stderr) = budget.output_snapshot();
                if result.stdout.observed_bytes == 0 && !partial_stdout.is_empty() {
                    result.stdout = OutputDescriptor::from_bytes(
                        &partial_stdout,
                        limits.stdout_retained_bytes,
                    );
                }
                if result.stderr.observed_bytes == 0 && !partial_stderr.is_empty() {
                    result.stderr = OutputDescriptor::from_bytes(
                        &partial_stderr,
                        limits.stderr_retained_bytes,
                    );
                }
                if let Some(error) = result.runtime_error.take() {
                    // An operation that already recorded its own cleanup
                    // outcome owns that field. Archive publication reports
                    // `false` when it could not roll back what it wrote, and
                    // overwriting it here would make a partial publication
                    // indistinguishable from a clean failure.
                    result.runtime_error = Some(if error.cleanup_complete.is_some() {
                        error
                    } else {
                        error.cleanup(true)
                    });
                }
                let terminal = EvidenceEvent {
                    execution_id: task_id.clone(),
                    sequence: 0,
                    kind: if matches!(result.outcome, ExecutionOutcome::Cancelled | ExecutionOutcome::TimedOut) {
                        "execution_cancelled"
                    } else if result.outcome == ExecutionOutcome::Denied {
                        "execution_denied"
                    } else {
                        "execution_failed"
                    }
                    .into(),
                    fields: BTreeMap::from([
                        ("outcome".into(), serde_json::to_value(&result.outcome).unwrap_or_default()),
                        ("errorCode".into(), serde_json::to_value(result.runtime_error.as_ref().map(|error| &error.code)).unwrap_or_default()),
                        ("cleanupComplete".into(), serde_json::Value::Bool(true)),
                        ("stdout".into(), serde_json::to_value(&result.stdout).unwrap_or_default()),
                        ("stderr".into(), serde_json::to_value(&result.stderr).unwrap_or_default()),
                    ]),
                };
                let terminal_operation = budget
                    .active_operation()
                    .unwrap_or_else(|| OperationIdentity::new("request", None));
                if let Err(error) = record_evidence(
                    &services,
                    &public_events,
                    &mut result.evidence,
                    &budget,
                    &terminal_operation,
                    terminal,
                )
                .await
                {
                    result.outcome = ExecutionOutcome::Failed;
                    result.shell_exit_code = None;
                    result.runtime_error = Some(error.cleanup(true));
                }
            }

            {
                let finished = RuntimeEvent::Finished {
                    execution_id: result.execution_id.clone(),
                    outcome: result.outcome.clone(),
                };
                let _ = public_events.send(finished.clone());
                // A terminal host-event failure cannot change an already-complete execution result.
                let _ = host_events.emit(finished).await;
            }
            let _ = result_tx.send(Ok(result));
        });
        Ok(ExecutionHandle {
            id,
            cancel: Arc::new(Mutex::new(Some(cancel_tx))),
            result: Some(result_rx),
            events: events_tx,
        })
    }

    pub async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionResult, FlintError> {
        self.start(request).await?.wait().await
    }
}

pub struct ExecutionHandle {
    id: String,
    cancel: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    result: Option<oneshot::Receiver<Result<ExecutionResult, FlintError>>>,
    events: broadcast::Sender<RuntimeEvent>,
}
impl ExecutionHandle {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn cancel(&self) {
        if let Ok(mut sender) = self.cancel.lock() {
            if let Some(sender) = sender.take() {
                let _ = sender.send(());
            }
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        self.events.subscribe()
    }
    pub async fn wait(mut self) -> Result<ExecutionResult, FlintError> {
        self.result
            .take()
            .expect("result receiver")
            .await
            .map_err(|_| {
                FlintError::new(
                    ErrorCode::InternalError,
                    "runtime task ended without a result",
                )
            })?
    }
}

/// Request-wide resource accounting, shared by the outer execution and every
/// nested command substitution. Work must not gain a fresh budget merely
/// because it happens inside `$()`.
struct ExecutionBudget {
    project: OnceLock<crate::project::ProjectLease>,
    /// Processes spawned across the whole request, nested bodies included.
    processes: AtomicU32,
    /// stdout+stderr bytes observed across the whole request. Substitution
    /// text that is spliced into a later command's output is legitimately
    /// observed twice (captured, then re-emitted); the protection is an
    /// upper bound, so conservative counting is acceptable.
    observed_bytes: AtomicU64,
    /// THE evidence sequence authority for the request. Assigned at record
    /// time — before anything is persisted or emitted — so nested executions
    /// publish the same globally monotonic sequence they return.
    evidence: AtomicU64,
    /// The durable prefix shared by nested executions, retained if a later
    /// fatal error unwinds their local result vectors.
    evidence_events: Mutex<Vec<EvidenceEvent>>,
    /// Top-level semantic output completed before a fatal boundary. This is
    /// independent of the per-stream presentation retention limits.
    partial_output: Mutex<(Vec<u8>, Vec<u8>)>,
    /// The last structural operation entered by the request, used to bind a
    /// terminal failure when dispatch exits before a completion event exists.
    active_operation: Mutex<Option<OperationIdentity>>,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            project: OnceLock::new(),
            processes: AtomicU32::new(0),
            observed_bytes: AtomicU64::new(0),
            evidence: AtomicU64::new(0),
            evidence_events: Mutex::new(Vec::new()),
            partial_output: Mutex::new((Vec::new(), Vec::new())),
            active_operation: Mutex::new(None),
        }
    }
}

impl ExecutionBudget {
    fn evidence_snapshot(&self) -> Vec<EvidenceEvent> {
        self.evidence_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn output_snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        self.partial_output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn update_partial_output(&self, stdout: &[u8], stderr: &[u8]) {
        let mut output = self
            .partial_output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        output.0.clear();
        output.0.extend_from_slice(stdout);
        output.1.clear();
        output.1.extend_from_slice(stderr);
    }

    fn set_active_operation(&self, operation: OperationIdentity) {
        *self
            .active_operation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(operation);
    }

    fn active_operation(&self) -> Option<OperationIdentity> {
        self.active_operation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[allow(clippy::too_many_arguments)]
struct InternalExecutionOutcome {
    result: ExecutionResult,
    environment: BTreeMap<String, String>,
    cwd: std::path::PathBuf,
    status: i32,
}

impl From<ExecutionResult> for InternalExecutionOutcome {
    fn from(result: ExecutionResult) -> Self {
        Self {
            result,
            environment: BTreeMap::new(),
            cwd: std::path::PathBuf::new(),
            status: 1,
        }
    }
}

struct NestedShellState {
    variables: BTreeMap<String, String>,
    cwd: std::path::PathBuf,
    status: i32,
}

/// FLINT-ENV-001: which `$NAME` / `${NAME}` tokens the raw script references
/// that the shell withholds because the host defines them.
///
/// This is deliberately a raw-text scan against the FINAL environment rather
/// than a question asked during expansion: the notice must explain the filter
/// after the fact without widening it, and it must read identically to the
/// embedded implementation -- same token grammar (ASCII alphanumeric plus
/// underscore), same "host defines a non-empty value" oracle, same one-notice-
/// per-name dedup for the whole script.
fn filtered_names_referenced(
    script: &str,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    let bytes = script.as_bytes();
    let mut names: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            index += 1;
            continue;
        }
        let mut cursor = index + 1;
        if bytes.get(cursor) == Some(&b'{') {
            cursor += 1;
        }
        let start = cursor;
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
        {
            cursor += 1;
        }
        if cursor > start {
            let name = &script[start..cursor];
            if !env.contains_key(name)
                && std::env::var(name).is_ok_and(|value| !value.is_empty())
                && !names.iter().any(|seen| seen == name)
            {
                names.push(name.to_string());
            }
        }
        index = cursor.max(index + 1);
    }
    names
}

#[allow(clippy::too_many_arguments)]
async fn execute_request(
    request: ExecutionRequest,
    id: String,
    services: RuntimeServices,
    mut cancel: oneshot::Receiver<()>,
    cancel_reason: Arc<AtomicU8>,
    events: broadcast::Sender<RuntimeEvent>,
    budget: &ExecutionBudget,
    operation_prefix: String,
    parent_operation_id: Option<String>,
    capture_partial: bool,
    // The status `$?` starts from. A top-level request starts fresh at 0; a
    // nested command substitution inherits the enclosing shell's last
    // completed pipeline status, exactly as embedded's sub_state clone does.
    initial_status: i32,
) -> Result<InternalExecutionOutcome, FlintError> {
    let ast = parse(&request.script)?;
    let filesystem = crate::filesystem::FileSystem::for_execution(&request.cwd, &request.state_root)?;
    if budget.project.get().is_none() {
        let lease = services.projects.lease_for_execution(filesystem.root()).map_err(|error| {
            FlintError::new(ErrorCode::InternalError, format!("project session failed: {error}"))
        })?;
        let _ = budget.project.set(lease);
    }
    let project = budget.project.get().expect("request project initialized above");
    // Parent variables seed each pipeline. Only a one-command pipeline
    // commits its command-local mutations; multi-stage members stay isolated.
    // FLINT-ENV-001: the filter marker is part of the shell's own environment
    // on both sides -- a script asks `${FLINT_ENV_FILTERED}` whether what it
    // sees is the whole truth. It is seeded BEFORE the request's additions so
    // an explicit request value still wins, exactly as embedded orders
    // seed -> marker -> additions.
    let mut variables = BTreeMap::from([(
        String::from("FLINT_ENV_FILTERED"),
        String::from("1"),
    )]);
    variables.extend(
        request
            .environment
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    let mut cwd = request.cwd.clone();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut last_code = initial_status;
    // C30: `exit` ends the script. A top-level exit records the status here
    // and the list loop stops after the current pipeline; an exit inside a
    // multi-stage pipeline only contributes its stage status (the executed
    // reference continues the script in that case).
    let mut pending_exit: Option<i32> = None;
    let mut evidence = Vec::new();
    if parent_operation_id.is_none() {
        if let Some(serde_json::Value::Object(metadata)) = services.policy.policy_metadata() {
            let operation = OperationIdentity::new(operation_prefix.clone(), None);
            record_evidence(&services, &events, &mut evidence, budget, &operation, EvidenceEvent {
                execution_id: id.clone(), sequence: 0, kind: "effective_policy".into(),
                fields: metadata.into_iter().collect(),
            }).await?;
        }
    }

    'lists: for (list_position, list) in ast.lists.iter().enumerate() {
        for (index, pipeline) in std::iter::once(&list.first)
            .chain(list.rest.iter().map(|(_, p)| p))
            .enumerate()
        {
            let should_run = if index == 0 {
                true
            } else {
                match list.rest[index - 1].0 {
                    flint_core::AndOrOp::And => last_code == 0,
                    flint_core::AndOrOp::Or => last_code != 0,
                }
            };
            if !should_run {
                continue;
            }
            if cancel.try_recv().is_ok() {
                return Ok(InternalExecutionOutcome {
                    result: cancellation_result(id, &request.limits, &cancel_reason, Vec::new(), Vec::new(), evidence),
                    environment: variables,
                    cwd,
                    status: last_code,
                });
            }
            let mut pipeline_input = Vec::new();
            let pipeline_cwd = cwd.clone();
            let mut pipeline_code = 0;
            for (command_index, command) in pipeline.commands.iter().enumerate() {
                let operation = OperationIdentity::new(
                    format!("{operation_prefix}/list:{list_position}/pipeline:{index}/stage:{command_index}"),
                    parent_operation_id.clone(),
                );
                budget.set_active_operation(operation.clone());
                let mut command_variables = variables.clone();
                // One status per COMMAND, shared by every word it expands: a
                // substitution in word one is visible to `$?` in word two
                let mut expansion_status = ExpansionStatus {
                    current: last_code,
                    last_substitution: None,
                };
                let mut substitution_stderr = Vec::new();
                let mut substitution_operation_ids = Vec::new();
                let mut forwarded_stderr_operation_ids = Vec::new();
                let mut words: Vec<String> = Vec::new();
                for (word_index, word) in command.words.iter().enumerate() {
                    let mut nested_state = NestedShellState {
                        variables: command_variables.clone(),
                        cwd: pipeline_cwd.clone(),
                        status: last_code,
                    };
                    // `$(...)` bodies execute through the SAME authorization,
                    // policy, and effect path as the outer command: each body
                    // is parsed, gated, and run as a nested execution before
                    // its captured stdout is spliced into the word.
                    let substitution_outputs = match run_command_substitutions(
                        &word.raw,
                        &id,
                        &request,
                        &services,
                        &events,
                        &cancel_reason,
                        &mut evidence,
                        budget,
                        &operation,
                        word_index,
                        &mut nested_state,
                    )
                    .await
                    {
                        Ok(outputs) => {
                            // A substitution's stderr belongs to the outer
                            // command's stderr, exactly as bash forwards it.
                            for output in &outputs {
                                substitution_stderr.extend_from_slice(&output.stderr);
                                substitution_operation_ids.push(output.operation_id.clone());
                                if !output.stderr.is_empty() {
                                    forwarded_stderr_operation_ids.push(output.operation_id.clone());
                                }
                            }
                            outputs
                        }
                        Err(SubstitutionFailure::Execution { error, outcome, stderr: nested_stderr }) => {
                            stderr.extend(nested_stderr);
                            return Ok(InternalExecutionOutcome {
                                result: failed_result_with_output_evidence(
                                    id,
                                    outcome,
                                    error.cleanup(true),
                                    &request.limits,
                                    stdout,
                                    stderr,
                                    evidence,
                                ),
                                environment: variables,
                                cwd,
                                status: last_code,
                            });
                        }
                        Err(SubstitutionFailure::Cancelled { stderr: nested_stderr }) => {
                            stderr.extend(nested_stderr);
                            return Ok(InternalExecutionOutcome {
                                result: cancellation_result(
                                    id,
                                    &request.limits,
                                    &cancel_reason,
                                    stdout,
                                    stderr,
                                    evidence,
                                ),
                                environment: variables,
                                cwd,
                                status: last_code,
                            });
                        }
                    };
                    let substitution_results: Vec<SubstitutionResult> = substitution_outputs
                        .iter()
                        .map(|output| output.result.clone())
                        .collect();
                    // Word expansion sees the PRE-assignment environment at
                    // the start of this word, while braced `:=` mutations
                    // update this command's state clone at their scan position.
                    // The home value is copied so the mutable variable map
                    // can be held by the expansion context without aliasing.
                    let home = command_variables
                        .get("HOME")
                        .or_else(|| command_variables.get("USERPROFILE"))
                        .cloned();
                    let mut context = ExpansionContext {
                        variables: &mut command_variables,
                        home: home.as_deref(),
                    };
                    let expanded = expand_word(
                        word,
                        &mut context,
                        &substitution_results,
                        &mut expansion_status,
                    )?;
                    for ((field, glob_mask), backslash_separator_mask) in expanded
                        .fields
                        .into_iter()
                        .zip(expanded.glob_masks)
                        .zip(expanded.backslash_separator_masks)
                    {
                        let field_requests_glob = field
                            .chars()
                            .enumerate()
                            .any(|(index, character)| {
                                glob_mask.get(index).copied().unwrap_or(false)
                                    && matches!(character, '*' | '?' | '[')
                            });
                        if field_requests_glob && !words.is_empty() {
                            let parent = if crate::filesystem::has_literal_windows_backslash(
                                &field,
                                &backslash_separator_mask,
                            ) {
                                std::path::Path::new(".")
                            } else {
                                std::path::Path::new(&field)
                                    .parent()
                                    .filter(|path| !path.as_os_str().is_empty())
                                    .unwrap_or_else(|| std::path::Path::new("."))
                            };
                            let glob_parent = filesystem.lexical(&pipeline_cwd, parent);
                            let decision = services
                                .policy
                                .evaluate(AuthorizationRequest::FileRead {
                                    execution_id: id.clone(),
                                    path: glob_parent.clone(),
                                })
                                .await
                                .map_err(host_error)?;
                            record_evidence(&services, &events, &mut evidence, budget, &operation, EvidenceEvent {
                                execution_id: id.clone(), sequence: 0, kind: "authorization_decision".into(),
                                fields: BTreeMap::from([("command".into(), serde_json::Value::String(words[0].clone())), ("decision".into(), serde_json::Value::String(policy_decision_name(&decision).into())), ("effect".into(), serde_json::Value::String("glob".into()))]),
                            }).await?;
                            if let PolicyDecision::Deny { code, reason, steer } = decision {
                                let mut error = FlintError::new(code, reason).construct("glob");
                                if let Some(steer) = steer { error = error.with_steer(steer); }
                                return Ok(failed_result_with_evidence(id, ExecutionOutcome::Denied, error, &request.limits, evidence).into());
                            }
                            filesystem.permit_effect(crate::filesystem::EffectKind::Read, &glob_parent);
                            words.extend(filesystem.glob_with_masks(
                                &pipeline_cwd,
                                &field,
                                &glob_mask,
                                &backslash_separator_mask,
                            )?);
                        } else {
                            words.push(field);
                        }
                    }
                }
                // Assignment prefixes apply to this command's state clone.
                // A one-command pipeline commits it below; a multi-stage
                // pipeline discards it with the rest of that member's state.
                // The command actually authorized is the post-assignment argv.
                while words.first().is_some_and(|word| is_assignment(word)) {
                    let assignment = words.remove(0);
                    let (key, value) = assignment.split_once('=').unwrap();
                    command_variables.insert(key.to_string(), value.to_string());
                }
                // C56 supplement (receipt a9eaff0b): CD's executor lowercases
                // the head before registry lookup (executor.rs:2702), so the
                // CANONICAL head drives registry/dispatch/capability paths;
                // the RAW spelling drives the compatibility refusals, whose
                // observed messages preserve the user's spelling (h1-h5).
                let raw_head = words.first().map(String::as_str).unwrap_or_default().to_string();
                let name = canonical_fetch_head(words.first().map(String::as_str).unwrap_or_default());
                let args = words.into_iter().skip(1).collect::<Vec<_>>();
                let external_grant = if !name.is_empty()
                    && !FOUNDATION_BUILTINS.contains(&name.as_str())
                {
                    if let Some(error) = head_refusal(&raw_head) {
                        let outcome = head_refusal_outcome(&error);
                        return Ok(failed_result_with_evidence(
                            id,
                            outcome,
                            error,
                            &request.limits,
                            evidence,
                        )
                        .into());
                    }
                    if let Some(error) = unsupported_command_error(&raw_head) {
                        return Ok(failed_result_with_evidence(
                            id,
                            ExecutionOutcome::Failed,
                            error,
                            &request.limits,
                            evidence,
                        )
                        .into());
                    }
                    // C15: preference classification is decided BEFORE capability
                    // resolution is even consulted. A grant answers "may npm run?",
                    // never "should the agent be choosing npm here?", so a durable
                    // grant must not by itself suppress the preference. A
                    // preference is bypassed only by trusted user/project evidence,
                    // and is emitted only when its destination is actionable.
                    //
                    // Deciding it here also means the destination probe uses the
                    // side-effect-free `probe`, so a preference can never
                    // reach the resolver and therefore can never fabricate the
                    // grant card the agent has to earn by running the destination.
                    if let Some(error) = preference_redirect_error(
                        &name,
                        &services.preference,
                        &pipeline_cwd,
                        &*services.capabilities,
                    ) {
                        return Ok(failed_result_with_evidence(
                            id,
                            ExecutionOutcome::Failed,
                            error,
                            &request.limits,
                            evidence,
                        )
                        .into());
                    }
                    let resolution = services
                        .capabilities
                        .resolve(CapabilityRequest {
                            execution_id: id.clone(),
                            command: name.clone(),
                        })
                        .await
                        .map_err(host_error)?;
                    record_evidence(
                        &services,
                        &events,
                        &mut evidence,
                        budget,
                        &operation,
                        EvidenceEvent {
                            execution_id: id.clone(),
                            sequence: 0,
                            kind: "capability_resolution".into(),
                            fields: BTreeMap::from([
                                ("command".into(), serde_json::Value::String(name.clone())),
                                (
                                    "resolution".into(),
                                    serde_json::Value::String(
                                        capability_resolution_name(&resolution).into(),
                                    ),
                                ),
                            ]),
                        },
                    )
                    .await?;

                    Some(match resolution {
                        CapabilityResolution::Granted(grant) => grant,
                        CapabilityResolution::KnownUnavailable(_) => {
                            // A Flint-owned alias/redirect is an UNCONDITIONAL
                            // compatibility form, so it outranks the acquisition
                            // path. The preference above was already decided.
                            if let Some(error) = alias_redirect_error(&name) {
                                return Ok(failed_result_with_evidence(
                                    id,
                                    ExecutionOutcome::Failed,
                                    error,
                                    &request.limits,
                                    evidence,
                                )
                                .into());
                            }
                            let error = FlintError::new(
                                ErrorCode::CapabilityRequired,
                                format!("{name} requires a capability grant"),
                            )
                            .construct("command")
                            .with_steer(
                                Steer::new("request_capability").detail("command", &name),
                            );
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Denied,
                                error,
                                &request.limits,
                                evidence,
                            )
                            .into());
                        }
                        CapabilityResolution::Denied { reason } => {
                            let error = FlintError::new(ErrorCode::PolicyDenied, reason)
                                .construct("command");
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Denied,
                                error,
                                &request.limits,
                                evidence,
                            )
                            .into());
                        }
                        CapabilityResolution::Unknown => {
                            // The resolver found no grant and no evidence, so
                            // there is nothing to acquire. A recognized
                            // compatibility form is still a teaching refusal and
                            // must not be reported as an unknown command.
                            if let Some(error) = alias_redirect_error(&name) {
                                return Ok(failed_result_with_evidence(
                                    id,
                                    ExecutionOutcome::Failed,
                                    error,
                                    &request.limits,
                                    evidence,
                                )
                                .into());
                            }
                            // C56 (g5): CD's manifest resolution consults PATH
                            // evidence before the honest unknown. A real
                            // executable that merely lacks a manifest entry is
                            // requestable (CapabilityRequired), not unknown.
                            if services
                                .capabilities
                                .find_executable_on_path(&name)
                                .is_some()
                            {
                                return Ok(failed_result_with_evidence(
                                    id,
                                    ExecutionOutcome::Denied,
                                    FlintError::new(
                                        ErrorCode::CapabilityRequired,
                                        format!(
                                            "external command is not present in the Flint capability manifest: {name}"
                                        ),
                                    )
                                    .with_steer(
                                        Steer::new("request_capability").detail("command", &name),
                                    ),
                                    &request.limits,
                                    evidence,
                                )
                                .into());
                            }
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Denied,
                                unknown_capability_error(&name),
                                &request.limits,
                                evidence,
                            )
                            .into());
                        }
                    })
                } else {
                    None
                };
                // Redirection targets expand with the POST-assignment
                // environment, exactly as embedded expands them after the
                // assignment loop.
                let home = variables
                    .get("HOME")
                    .or_else(|| variables.get("USERPROFILE"))
                    .cloned();
                let mut redirect_context = ExpansionContext {
                    variables: &mut variables,
                    home: home.as_deref(),
                };
                let redirections = prepare_redirections(
                    command,
                    &mut redirect_context,
                    &pipeline_cwd,
                    &filesystem,
                    &expansion_status,
                )?;
                for authorization in redirection_authorizations(&id, &redirections) {
                    let permitted = permitted_effect(&authorization);
                    let decision = services.policy.evaluate(authorization).await.map_err(host_error)?;
                    record_evidence(&services, &events, &mut evidence, budget, &operation, EvidenceEvent {
                        execution_id: id.clone(), sequence: 0, kind: "authorization_decision".into(),
                        fields: BTreeMap::from([("command".into(), serde_json::Value::String(name.clone())), ("decision".into(), serde_json::Value::String(policy_decision_name(&decision).into()))]),
                    }).await?;
                    if let PolicyDecision::Deny { code, reason, steer } = decision {
                        let mut error = FlintError::new(code, reason).construct("redirection"); if let Some(steer) = steer { error = error.with_steer(steer); }
                        return Ok(failed_result_with_evidence(id, ExecutionOutcome::Denied, error, &request.limits, evidence).into());
                    }
                    // The host allowed this redirection target. Record the exact
                    // effect so a later filesystem check outside the workspace
                    // boundary honors the granted capability, not a blanket root
                    // rule. A declared operand alone never grants anything.
                    if let Some((kind, path)) = permitted {
                        filesystem.permit_effect(kind, &path);
                    }
                }
                let (command_input, routes) = apply_input_redirections(&pipeline_input, &redirections, &filesystem, &pipeline_cwd)?;
                let (result, command_kind) = if name.is_empty() {
                    // An assignment-only command has no command of its own, so
                    // it reports the status of the last substitution that
                    // produced its value:
                    //
                    //   x=plain       -> 0
                    //   x=$(false)    -> 1
                    //
                    // Returning a flat 0 would let `x=$(cmd)` claim success no
                    // matter what the command did. (An argv that emptied for
                    // other reasons — every word expanded to nothing — lands
                    // here too, exactly as embedded's `if argv.is_empty()`.)
                    let status = expansion_status.last_substitution.unwrap_or(0);
                    record_evidence(
                        &services,
                        &events,
                        &mut evidence,
                        budget,
                        &operation,
                        EvidenceEvent {
                            execution_id: id.clone(),
                            sequence: 0,
                            kind: "command_finished".into(),
                            fields: BTreeMap::from([
                                ("command".into(), serde_json::Value::String("assignment".into())),
                                ("kind".into(), serde_json::Value::String("builtin".into())),
                                ("exitCode".into(), serde_json::Value::from(status)),
                            ]),
                        },
                    )
                    .await?;
                    (
                        BuiltinOutput {
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                            code: status,
                            cwd: pipeline_cwd.clone(),
                            mutations: Vec::new(),
                        },
                        "builtin",
                    )
                } else if !FOUNDATION_BUILTINS.contains(&name.as_str()) {
                    let grant = external_grant.expect("external capability preflight");

                    let decision = services
                        .policy
                        .evaluate(AuthorizationRequest::ExternalProcess {
                            execution_id: id.clone(),
                            command: name.clone(),
                            executable: grant.executable.clone(),
                            cwd: pipeline_cwd.clone(),
                        })
                        .await
                        .map_err(host_error)?;
                    record_evidence(
                        &services,
                        &events,
                        &mut evidence,
                        budget,
                        &operation,
                        EvidenceEvent {
                            execution_id: id.clone(),
                            sequence: 0,
                            kind: "authorization_decision".into(),
                            fields: BTreeMap::from([
                                ("command".into(), serde_json::Value::String(name.clone())),
                                (
                                    "decision".into(),
                                    serde_json::Value::String(
                                        policy_decision_name(&decision).into(),
                                    ),
                                ),
                            ]),
                        },
                    )
                    .await?;

                    match decision {
                        PolicyDecision::Allow => {}
                        PolicyDecision::Deny {
                            code,
                            reason,
                            steer,
                        } => {
                            let mut error = FlintError::new(code, reason).construct("command");
                            if let Some(steer) = steer {
                                error = error.with_steer(steer);
                            }
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Denied,
                                error,
                                &request.limits,
                                evidence,
                            ).into());
                        }
                    }
                    if let Err(error) = verify_capability_digest(&grant) {
                        return Ok(failed_result_with_evidence(
                            id,
                            ExecutionOutcome::Failed,
                            error,
                            &request.limits,
                            evidence,
                        ).into());
                    }
                    let environment = external_process_environment(&command_variables, &grant.environment);
                    // Debit the REQUEST-wide budget: nested substitutions
                    // draw on the same allowance as flat commands.
                    if budget.processes.load(Ordering::Relaxed) >= request.limits.process_count {
                        return Ok(failed_result_with_evidence(
                            id,
                            ExecutionOutcome::Failed,
                            FlintError::new(
                                ErrorCode::CapabilitySpawnFailed,
                                format!("process count limit exceeded: {}", request.limits.process_count),
                            )
                            .construct("process_count"),
                            &request.limits,
                            evidence,
                        ).into());
                    }
                    budget.processes.fetch_add(1, Ordering::Relaxed);
                    let process = match crate::process::run(
                        crate::process::ProcessSpec {
                            executable: grant.executable,
                            args: args.iter().map(OsString::from).collect(),
                            cwd: crate::process::host_execution_form(&pipeline_cwd),
                            environment,
                            stdin: if command_input.is_empty() {
                                crate::process::ProcessStdin::Closed
                            } else {
                                crate::process::ProcessStdin::Bytes(command_input.clone())
                            },
                        },
                        &mut cancel,
                        request.limits.combined_observed_bytes,
                    )
                    .await
                    {
                        Ok(process) => process,
                        Err(error) => {
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Failed,
                                error,
                                &request.limits,
                                evidence,
                            ).into())
                        }
                    };
                    if process.cancelled {
                        return Ok(cancellation_result(
                            id,
                            &request.limits,
                            &cancel_reason,
                            process.stdout,
                            process.stderr,
                            evidence,
                        ).into());
                    }
                    if process.output_limit_exceeded {
                        return Ok(failed_result_with_output_evidence(
                            id,
                            ExecutionOutcome::Failed,
                            FlintError::new(
                                ErrorCode::OutputLimitExceeded,
                                "combined output limit exceeded",
                            ),
                            &request.limits,
                            process.stdout,
                            process.stderr,
                            evidence,
                        ).into());
                    }
                    (
                        BuiltinOutput {
                            stdout: process.stdout,
                            stderr: process.stderr,
                            code: process.exit_code,
                            cwd: pipeline_cwd.clone(),
                            mutations: Vec::new(),
                        },
                        "external",
                    )
                } else {
                    let fetch_plan = if is_fetch_command(&name) {
                        match parse_fetch_args(&name, &args) {
                            Ok(plan) => Some(plan),
                            Err(error) => {
                                let outcome = if matches!(error.code, ErrorCode::NetworkDenied | ErrorCode::PolicyDenied) {
                                    ExecutionOutcome::Denied
                                } else {
                                    ExecutionOutcome::Failed
                                };
                                return Ok(failed_result_with_evidence(
                                    id,
                                    outcome,
                                    error,
                                    &request.limits,
                                    evidence,
                                ).into());
                            }
                        }
                    } else {
                        None
                    };
                    let archive_plan = match parse_archive_plan(&name, &args) {
                        Ok(plan) => plan,
                        Err(error) => {
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Failed,
                                error,
                                &request.limits,
                                evidence,
                            ).into());
                        }
                    };
                    let mut effects = match interpret_builtin_effects_with_home(
                        &name,
                        &args,
                        command_variables.get("HOME").map(String::as_str),
                    ) {
                        Ok(effects) => effects,
                        Err(error) => {
                            return Ok(failed_result_with_evidence(
                                id,
                                ExecutionOutcome::Failed,
                                error,
                                &request.limits,
                                evidence,
                            ).into());
                        }
                    };
                    if let Some(plan) = &archive_plan {
                        plan.add_effects(&mut effects);
                    }
                    if let Some(plan) = &fetch_plan {
                        if let Some(path) = &plan.output_path {
                            effects.writes.push(path.clone());
                        }
                    }
                    if let Err(error) = prepare_recursive_remove_effects(
                        &mut effects,
                        &pipeline_cwd,
                        &filesystem,
                    ) {
                        return Ok(failed_result_with_evidence(
                            id,
                            ExecutionOutcome::Failed,
                            error,
                            &request.limits,
                            evidence,
                        )
                        .into());
                    }
                    for authorization in builtin_authorizations(&id, &name, &effects, &pipeline_cwd, &filesystem)? {
                        let permitted = permitted_effect(&authorization);
                        let decision = services.policy.evaluate(authorization).await.map_err(host_error)?;
                        record_evidence(&services, &events, &mut evidence, budget, &operation, EvidenceEvent {
                            execution_id: id.clone(), sequence: 0, kind: "authorization_decision".into(),
                            fields: BTreeMap::from([("command".into(), serde_json::Value::String(name.clone())), ("decision".into(), serde_json::Value::String(policy_decision_name(&decision).into()))]),
                        }).await?;
                        if let PolicyDecision::Deny { code, reason, steer } = decision {
                            let mut error = FlintError::new(code, reason).construct("builtin");
                            if let Some(steer) = steer { error = error.with_steer(steer); }
                            return Ok(failed_result_with_evidence(id, ExecutionOutcome::Denied, error, &request.limits, evidence).into());
                        }
                        // The host allowed this declared effect: record the
                        // exact granted path so out-of-root operands execute
                        // and everything else still refuses as undeclared.
                        if let Some((kind, path)) = permitted {
                            filesystem.permit_effect(kind, &path);
                        }
                    }
                    let archive_sources = match archive_plan.as_ref() {
                        Some(ArchivePlan::ZipCreate { sources, .. })
                        | Some(ArchivePlan::TarCreate { sources, .. }) => Some(sources.as_slice()),
                        _ => None,
                    };
                    let archive_collection = if let Some(sources) = archive_sources {
                        match collect_authorized_archive_entries(
                            &id,
                            &name,
                            sources,
                            &pipeline_cwd,
                            &filesystem,
                            &services,
                            &events,
                            &mut evidence,
                            budget,
                            &operation,
                        )
                        .await
                        {
                            Ok(collection) => Some(collection),
                            Err(error) => {
                                let outcome = if matches!(error.code, ErrorCode::PolicyDenied) {
                                    ExecutionOutcome::Denied
                                } else {
                                    ExecutionOutcome::Failed
                                };
                                return Ok(failed_result_with_evidence(
                                    id,
                                    outcome,
                                    error,
                                    &request.limits,
                                    evidence,
                                )
                                .into());
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(plan) = &effects.du_plan {
                        match collect_authorized_du_traversal(
                            &id,
                            &name,
                            plan,
                            &pipeline_cwd,
                            &filesystem,
                            &services,
                            &events,
                            &mut evidence,
                            budget,
                            &operation,
                        )
                        .await
                        {
                            Ok(snapshot) => effects.du_snapshot = Some(snapshot),
                            Err(error) => {
                                let outcome = if matches!(error.code, ErrorCode::PolicyDenied) {
                                    ExecutionOutcome::Denied
                                } else {
                                    ExecutionOutcome::Failed
                                };
                                return Ok(failed_result_with_evidence(
                                    id,
                                    outcome,
                                    error,
                                    &request.limits,
                                    evidence,
                                )
                                .into());
                            }
                        }
                    }
                    let result = if is_fetch_command(&name) && fetch_plan.as_ref().is_some_and(|plan| plan.url.is_none()) {
                        BuiltinOutput {
                            stdout: Vec::new(),
                            stderr: format!("{name}: missing URL\n").into_bytes(),
                            code: 1,
                            cwd: pipeline_cwd.clone(),
                            mutations: Vec::new(),
                        }
                    } else if is_fetch_command(&name) {
                        let fetch = run_fetch_builtin(
                            &name,
                            &id,
                            fetch_plan.as_ref().expect("fetch plan"),
                            &pipeline_cwd,
                            &request.limits,
                            &services,
                            &filesystem,
                        );
                        let fetched = tokio::select! {
                            result = fetch => result,
                            _ = &mut cancel => {
                                return Ok(cancellation_result(
                                    id,
                                    &request.limits,
                                    &cancel_reason,
                                    Vec::new(),
                                    Vec::new(),
                                    evidence,
                                ).into());
                            }
                        };
                        match fetched {
                            Ok((result, response)) => {
                                for url in &response.authorized_urls {
                                    record_evidence(
                                        &services,
                                        &events,
                                        &mut evidence,
                                        budget,
                                        &operation,
                                        EvidenceEvent {
                                            execution_id: id.clone(),
                                            sequence: 0,
                                            kind: "authorization_decision".into(),
                                            fields: BTreeMap::from([
                                                ("command".into(), serde_json::Value::String(name.clone())),
                                                ("decision".into(), serde_json::Value::String("allow".into())),
                                                ("url".into(), serde_json::Value::String(url.clone())),
                                            ]),
                                        },
                                    )
                                    .await?;
                                }
                                record_evidence(
                                    &services,
                                    &events,
                                    &mut evidence,
                                    budget,
                                    &operation,
                                    EvidenceEvent {
                                        execution_id: id.clone(),
                                        sequence: 0,
                                        kind: "fetch_response".into(),
                                        fields: BTreeMap::from([
                                            ("command".into(), serde_json::json!(name.clone())),
                                            ("method".into(), serde_json::json!(response.method)),
                                            ("host".into(), serde_json::json!(response.host)),
                                            ("status".into(), serde_json::json!(response.status)),
                                            ("headers".into(), serde_json::json!(response.headers)),
                                            ("responseBytes".into(), serde_json::json!(response.bytes.len())),
                                            ("finalUrl".into(), serde_json::json!(response.final_url)),
                                            ("hops".into(), serde_json::json!(response.authorized_urls)),
                                            ("truncated".into(), serde_json::json!(response.truncated)),
                                        ]),
                                    },
                                )
                                .await?;
                                result
                            }
                            Err(error) if error.code == ErrorCode::ExecutionFailed => BuiltinOutput {
                                stdout: Vec::new(),
                                stderr: format!("{}\n", error.message).into_bytes(),
                                code: 7,
                                cwd: pipeline_cwd.clone(),
                                mutations: Vec::new(),
                            },
                            Err(error) => return Ok(failed_result_with_evidence(id, if matches!(error.code, ErrorCode::PolicyDenied | ErrorCode::NetworkDenied) { ExecutionOutcome::Denied } else { ExecutionOutcome::Failed }, error, &request.limits, evidence).into()),
                        }
                    } else if let Some(plan) = archive_plan.as_ref() {
                        match run_archive_builtin(
                            plan,
                            &pipeline_cwd,
                            &request.limits,
                            &filesystem,
                            archive_collection.as_ref(),
                        ) {
                            Ok(result) => result,
                            Err(error) => return Ok(failed_result_with_evidence(id, if matches!(error.code, ErrorCode::PolicyDenied) { ExecutionOutcome::Denied } else { ExecutionOutcome::Failed }, error, &request.limits, evidence).into()),
                        }
                    } else if name == "xargs" {
                        let plan = match plan_xargs(&args, &command_input) {
                            Ok(plan) => plan,
                            Err(error) => return Ok(failed_result_with_evidence(id, ExecutionOutcome::Failed, error, &request.limits, evidence).into()),
                        };
                        // C56 supplement: the xargs child head lowercases for
                        // the registry lookup and builtin dispatch (CD
                        // executor.rs:2702); the plan keeps the raw spelling.
                        let xargs_head = plan.command.to_ascii_lowercase();
                        if FOUNDATION_BUILTINS.contains(&xargs_head.as_str()) {
                            let mut combined = BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 0, cwd: pipeline_cwd.clone(), mutations: Vec::new() };
                            let mut any_child_failed = false;
                            for (batch_index, invocation) in plan.invocations.into_iter().enumerate() {
                                let invocation_operation = operation.child(format!("xargs:{batch_index}"));
                                let mut invocation_effects = match interpret_builtin_effects_with_home(
                                    &xargs_head,
                                    &invocation,
                                    command_variables.get("HOME").map(String::as_str),
                                ) {
                                    Ok(effects) => effects,
                                    Err(error) => return Ok(failed_result_with_evidence(id, ExecutionOutcome::Failed, error, &request.limits, evidence).into()),
                                };
                                if let Err(error) = prepare_recursive_remove_effects(
                                    &mut invocation_effects,
                                    &pipeline_cwd,
                                    &filesystem,
                                ) {
                                    return Ok(failed_result_with_evidence(
                                        id,
                                        ExecutionOutcome::Failed,
                                        error,
                                        &request.limits,
                                        evidence,
                                    )
                                    .into());
                                }
                                for authorization in builtin_authorizations(&id, &plan.command, &invocation_effects, &pipeline_cwd, &filesystem)? {
                                    let permitted = permitted_effect(&authorization);
                                    let decision = services.policy.evaluate(authorization).await.map_err(host_error)?;
                                    record_evidence(&services, &events, &mut evidence, budget, &invocation_operation, EvidenceEvent {
                                        execution_id: id.clone(), sequence: 0, kind: "authorization_decision".into(),
                                        fields: BTreeMap::from([("command".into(), serde_json::Value::String(xargs_head.clone())), ("decision".into(), serde_json::Value::String(policy_decision_name(&decision).into()))]),
                                    }).await?;
                                    if let PolicyDecision::Deny { code, reason, steer } = decision {
                                        let mut error = FlintError::new(code, reason).construct("builtin");
                                        if let Some(steer) = steer { error = error.with_steer(steer); }
                                        return Ok(failed_result_with_evidence(id, ExecutionOutcome::Denied, error, &request.limits, evidence).into());
                                    }
                                    if let Some((kind, path)) = permitted {
                                        filesystem.permit_effect(kind, &path);
                                    }
                                }
                                if let Some(du_plan) = &invocation_effects.du_plan {
                                    match collect_authorized_du_traversal(
                                        &id,
                                        &plan.command,
                                        du_plan,
                                        &pipeline_cwd,
                                        &filesystem,
                                        &services,
                                        &events,
                                        &mut evidence,
                                        budget,
                                        &invocation_operation,
                                    )
                                    .await
                                    {
                                        Ok(snapshot) => invocation_effects.du_snapshot = Some(snapshot),
                                        Err(error) => {
                                            let outcome = if matches!(error.code, ErrorCode::PolicyDenied) {
                                                ExecutionOutcome::Denied
                                            } else {
                                                ExecutionOutcome::Failed
                                            };
                                            return Ok(failed_result_with_evidence(
                                                id,
                                                outcome,
                                                error,
                                                &request.limits,
                                                evidence,
                                            )
                                            .into());
                                        }
                                    }
                                }
                                let result = match run_builtin_with_effects(&plan.command, &invocation, &[], &pipeline_cwd, &filesystem, &invocation_effects) {
                                    Ok(result) => result,
                                    Err(error) => return Ok(failed_result_with_evidence(id, ExecutionOutcome::Failed, error, &request.limits, evidence).into()),
                                };
                                combined.stdout.extend(result.stdout);
                                combined.stderr.extend(result.stderr);
                                combined.mutations.extend(result.mutations);
                                // Keep dispatching after a failing child, then report the
                                // one aggregate status the reference uses.
                                any_child_failed |= result.code != 0;
                            }
                            combined.code = if any_child_failed { XARGS_CHILD_FAILURE_STATUS } else { 0 };
                            combined
                        } else {
                            let mut combined = BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 0, cwd: pipeline_cwd.clone(), mutations: Vec::new() };
                            let mut any_child_failed = false;
                            for (batch_index, invocation) in plan.invocations.into_iter().enumerate() {
                                let invocation_operation = operation.child(format!("xargs:{batch_index}"));
                                let result = match run_xargs_capability(
                                    &id,
                                    &plan.command,
                                    &invocation,
                                    &pipeline_cwd,
                                    &command_variables,
                                    &request,
                                    &services,
                                    &events,
                                    &mut evidence,
                                    &mut cancel,
                                    &cancel_reason,
                                    budget,
                                    &invocation_operation,
                                ).await {
                                    Ok(result) => result,
                                    Err(error) => {
                                        let outcome = if matches!(error.code, ErrorCode::CapabilityRequired | ErrorCode::CapabilityUnknown | ErrorCode::PolicyDenied) { ExecutionOutcome::Denied }
                                            else if error.code == ErrorCode::TimedOut { ExecutionOutcome::TimedOut }
                                            else if error.code == ErrorCode::Cancelled { ExecutionOutcome::Cancelled }
                                            else { ExecutionOutcome::Failed };
                                        return Ok(failed_result_with_evidence(id, outcome, error, &request.limits, evidence).into());
                                    }
                                };

                                combined.stdout.extend(result.stdout);
                                combined.stderr.extend(result.stderr);
                                // Keep dispatching after a failing child, then report the one
                                // aggregate status the reference uses.
                                any_child_failed |= result.code != 0;
                            }
                            combined.code = if any_child_failed { XARGS_CHILD_FAILURE_STATUS } else { 0 };
                            combined
                        }
                    } else if name == "export" || name == "unset" {
                        if name == "export" {
                            for arg in &args {
                                if let Some((key, value)) = arg.split_once('=') {
                                    command_variables.insert(key.to_string(), value.to_string());
                                }
                            }
                        } else {
                            for key in &args {
                                command_variables.remove(key);
                            }
                        }
                        BuiltinOutput {
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                            code: 0,
                            cwd: pipeline_cwd.clone(),
                            mutations: Vec::new(),
                        }
                    } else if name == "env" {
                        let plan = effects.env_plan.as_ref().expect("env interpretation").clone();
                        if plan.policy {
                            BuiltinOutput {
                                stdout: ENV_POLICY_NOTICE.as_bytes().to_vec(),
                                stderr: Vec::new(),
                                code: 0,
                                cwd: pipeline_cwd.clone(),
                                mutations: Vec::new(),
                            }
                        } else if let Some((child_head, child_args)) = plan.child {
                            // The observed reference treats the first
                            // non-assignment word as the child command name; a
                            // word that cannot name a capability refuses
                            // exactly as the top-level dispatch refuses it.
                            if let Some(error) = head_refusal(&child_head) {
                                let outcome = head_refusal_outcome(&error);
                                return Ok(failed_result_with_evidence(
                                    id,
                                    outcome,
                                    error,
                                    &request.limits,
                                    evidence,
                                ).into());
                            }
                            let mut overlay = command_variables.clone();
                            for (key, value) in &plan.assignments {
                                overlay.insert(key.clone(), value.clone());
                            }
                            // C56 supplement: the child head lowercases for
                            // the registry lookup and dispatch (CD
                            // executor.rs:2702); head_refusal above already saw
                            // the raw spelling.
                            let child_canonical = child_head.to_ascii_lowercase();
                            if child_canonical == "env" {
                                // Unobserved in the executed reference; refuse
                                // rather than invent nested env semantics.
                                return Ok(failed_result_with_evidence(
                                    id,
                                    ExecutionOutcome::Failed,
                                    FlintError::new(
                                        ErrorCode::UnsupportedConstruct,
                                        "env does not support env as its child command",
                                    )
                                    .construct("env"),
                                    &request.limits,
                                    evidence,
                                ).into());
                            }
                            if FOUNDATION_BUILTINS.contains(&child_canonical.as_str()) {
                                match run_builtin_child(
                                    &id,
                                    &child_canonical,
                                    &child_args,
                                    &pipeline_cwd,
                                    command_variables.get("HOME").map(String::as_str),
                                    &filesystem,
                                    &services,
                                    &events,
                                    &mut evidence,
                                    budget,
                                    &operation.child("env:child"),
                                    &command_input,
                                ).await {
                                    Ok(result) => result,
                                    Err(refusal) => return Ok(failed_result_with_evidence(id, refusal.outcome, refusal.error, &request.limits, evidence).into()),
                                }
                            } else {
                                // The overlay reaches external children through
                                // the same capability path any command uses.
                                match run_xargs_capability(
                                    &id,
                                    &child_canonical,
                                    &child_args,
                                    &pipeline_cwd,
                                    &overlay,
                                    &request,
                                    &services,
                                    &events,
                                    &mut evidence,
                                    &mut cancel,
                                    &cancel_reason,
                                    budget,
                                    &operation.child("env:child"),
                                ).await {
                                    Ok(result) => result,
                                    Err(error) => {
                                        let outcome = if matches!(error.code, ErrorCode::CapabilityRequired | ErrorCode::CapabilityUnknown | ErrorCode::CapabilityDenied | ErrorCode::PolicyDenied) { ExecutionOutcome::Denied } else { ExecutionOutcome::Failed };
                                        return Ok(failed_result_with_evidence(id, outcome, error, &request.limits, evidence).into());
                                    }
                                }
                            }
                        } else {
                            // Print the merged environment, sorted. Assignments
                            // live only in this merged copy: the shell's own
                            // environment is untouched (the observed
                            // `env Q=1; printf '%s\n' $Q` prints an empty line).
                            let mut merged = command_variables.clone();
                            for (key, value) in &plan.assignments {
                                merged.insert(key.clone(), value.clone());
                            }
                            let mut stdout = Vec::new();
                            for (key, value) in &merged {
                                stdout.extend_from_slice(format!("{key}={value}\n").as_bytes());
                            }
                            BuiltinOutput { stdout, stderr: Vec::new(), code: 0, cwd: pipeline_cwd.clone(), mutations: Vec::new() }
                        }
                    } else if name == "timeout" {
                        let plan = effects.timeout_plan.as_ref().expect("timeout interpretation").clone();
                        if plan.seconds_raw.is_empty() {
                            // C47 matrix shapes: no operands at all is a
                            // missing DURATION; a duration with no command is
                            // a missing COMMAND. Both are shell results.
                            let mut result = BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 1, cwd: pipeline_cwd.clone(), mutations: Vec::new() };
                            result.stderr = b"timeout: missing duration operand\n".to_vec();
                            result
                        } else if plan.child_head.is_empty() {
                            let mut result = BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 1, cwd: pipeline_cwd.clone(), mutations: Vec::new() };
                            result.stderr = b"timeout: missing command operand\n".to_vec();
                            result
                        } else {
                            let seconds = match plan.seconds_raw.parse::<f64>() {
                                Ok(value) => value,
                                Err(_) => {
                                    return Ok(failed_result_with_evidence(
                                        id,
                                        ExecutionOutcome::Failed,
                                        FlintError::new(
                                            ErrorCode::ExecutionFailed,
                                            format!("timeout: invalid duration: {}", plan.seconds_raw),
                                        ),
                                        &request.limits,
                                        evidence,
                                    ).into());
                                }
                            };
                            // C47 clamp: every layer clamps its own duration
                            // into [0.05s, 600s] before binding its deadline.
                            let mut effective = std::time::Instant::now()
                                + std::time::Duration::from_secs_f64(seconds.clamp(0.05, 600.0));
                            // Nested timeouts narrow: the effective deadline is
                            // the earliest of every layer, which is why the
                            // observed `timeout 5 timeout 1 sleep 30` fires at
                            // one second, not five.
                            let mut head = plan.child_head.clone();
                            let mut child_args = plan.child_args.clone();
                            while head == "timeout" {
                                let inner = parse_timeout_plan(&child_args)
                                    .expect("timeout plan parsing is infallible");
                                if inner.child_head.is_empty() {
                                    head = String::new();
                                    break;
                                }
                                let inner_seconds = inner.seconds_raw.parse::<f64>().map_err(|_| {
                                    FlintError::new(
                                        ErrorCode::ExecutionFailed,
                                        format!("timeout: invalid duration: {}", inner.seconds_raw),
                                    )
                                })?;
                                let inner_deadline = std::time::Instant::now()
                                    + std::time::Duration::from_secs_f64(inner_seconds.clamp(0.05, 600.0));
                                if inner_deadline < effective {
                                    effective = inner_deadline;
                                }
                                head = inner.child_head;
                                child_args = inner.child_args;
                            }
                            // C56 supplement: the timeout child head lowercases
                            // for the registry lookup and dispatch (CD
                            // executor.rs:2702).
                            let head_canonical = head.to_ascii_lowercase();
                            if head.is_empty() {
                                let mut result = BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 1, cwd: pipeline_cwd.clone(), mutations: Vec::new() };
                                result.stderr = b"timeout: missing command operand\n".to_vec();
                                result
                            } else if head_canonical == "sleep" {
                                // The one long-running builtin: sleeps in slices
                                // and reports 124 when the deadline fires, which
                                // is exactly the timeout convention.
                                run_sleep(&child_args, Some(effective), &pipeline_cwd)?
                            } else if FOUNDATION_BUILTINS.contains(&head_canonical.as_str()) {
                                match run_builtin_child(
                                    &id,
                                    &head_canonical,
                                    &child_args,
                                    &pipeline_cwd,
                                    command_variables.get("HOME").map(String::as_str),
                                    &filesystem,
                                    &services,
                                    &events,
                                    &mut evidence,
                                    budget,
                                    &operation.child("timeout:child"),
                                    &command_input,
                                ).await {
                                    Ok(result) => result,
                                    Err(refusal) => return Ok(failed_result_with_evidence(id, refusal.outcome, refusal.error, &request.limits, evidence).into()),
                                }
                            } else {
                                let remaining = effective
                                    .saturating_duration_since(std::time::Instant::now());
                                match tokio::time::timeout(
                                    remaining,
                                    run_xargs_capability(
                                        &id,
                                        &head,
                                        &child_args,
                                        &pipeline_cwd,
                                        &command_variables,
                                        &request,
                                        &services,
                                        &events,
                                        &mut evidence,
                                        &mut cancel,
                                        &cancel_reason,
                                        budget,
                                        &operation.child("timeout:child"),
                                    ),
                                ).await {
                                    Ok(Ok(result)) => result,
                                    Ok(Err(error)) => {
                                        let outcome = if matches!(error.code, ErrorCode::CapabilityRequired | ErrorCode::CapabilityUnknown | ErrorCode::CapabilityDenied | ErrorCode::PolicyDenied) { ExecutionOutcome::Denied }
                                            else if error.code == ErrorCode::TimedOut { ExecutionOutcome::TimedOut }
                                            else if error.code == ErrorCode::Cancelled { ExecutionOutcome::Cancelled }
                                            else { ExecutionOutcome::Failed };
                                        return Ok(failed_result_with_evidence(id, outcome, error, &request.limits, evidence).into());
                                    }
                                    Err(_elapsed) => BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 124, cwd: pipeline_cwd.clone(), mutations: Vec::new() },
                                }
                            }
                        }
                    } else if name == "exit" {
                        // C30. Termination is recorded for the list loop and
                        // the command itself reports the exit status. Inside a
                        // multi-stage pipeline the status is the stage's own
                        // contribution and the script continues, matching the
                        // executed reference (`echo hi | exit 3; echo after`
                        // prints only `after`, status 0; `exit | echo hi`
                        // prints `hi`, status 0).
                        let (code, stderr_bytes, terminates) = match plan_exit(&args) {
                            ExitPlan::Bare => (0, Vec::new(), true),
                            ExitPlan::TooMany => (1, b"exit: too many arguments\n".to_vec(), false),
                            ExitPlan::Status(value) => ((value & 0xff) as i32, Vec::new(), true),
                            ExitPlan::Malformed(raw) => (
                                2,
                                format!("exit: {raw}: numeric argument required\n").into_bytes(),
                                true,
                            ),
                        };
                        if terminates && pipeline.commands.len() == 1 {
                            pending_exit = Some(code);
                        }
                        BuiltinOutput {
                            stdout: Vec::new(),
                            stderr: stderr_bytes,
                            code,
                            cwd: pipeline_cwd.clone(),
                            mutations: Vec::new(),
                        }
                    } else { match run_builtin_with_effects(&name, &args, &command_input, &pipeline_cwd, &filesystem, &effects) {
                        Ok(result) => result,
                        Err(error) => {
                            // A builtin's own refusal keeps its class: the
                            // undeclared-Read denial (cd's sentinel and /dev/
                            // targets, refused exactly as the effect layer
                            // refuses an undeclared read) is a denial with the
                            // same code and outcome embedded reports. Nothing
                            // else changes: an authorization-phase PolicyDenied
                            // (Denied) is a different moment from a builtin-
                            // internal one (Failed), and find's fail-closed
                            // walk pins exactly that distinction.
                            let outcome = if error.code == ErrorCode::IoDenied {
                                ExecutionOutcome::Denied
                            } else {
                                ExecutionOutcome::Failed
                            };
                            return Ok(failed_result_with_evidence(
                                id,
                                outcome,
                                error,
                                &request.limits,
                                evidence,
                            ).into())
                        }
                    }};
                    (result, "builtin")
                };
                let mut result = result;
                // C23/D-09: a successful `cd` publishes the new directory into
                // the shell's PWD as part of the builtin itself. The write is
                // keyed on cd's success, not on the directory having changed:
                // a failed cd is transactional and leaves PWD untouched, and
                // `cd .` re-seeds a PWD the script unset -- both exactly as
                // embedded behaves. Nothing else writes PWD: `PWD=x` and
                // `export PWD=x` are ordinary assignments that never move the
                // real directory.
                if name == "cd" && result.code == 0 {
                    command_variables.insert(
                        String::from("PWD"),
                        result.cwd.to_string_lossy().into_owned(),
                    );
                }
                if !substitution_stderr.is_empty() {
                    let mut combined = substitution_stderr;
                    combined.extend(result.stderr);
                    result.stderr = combined;
                }
                let (routed_stdout, routed_stderr, redirected_paths) = route_outputs(result.stdout, result.stderr, routes, &filesystem, &pipeline_cwd)?;
                result.stdout = routed_stdout; result.stderr = routed_stderr; result.mutations.extend(redirected_paths);
                record_evidence(
                    &services,
                    &events,
                    &mut evidence,
                    budget,
                    &operation,
                    EvidenceEvent {
                        execution_id: id.clone(),
                        sequence: 0,
                        kind: "command_finished".into(),
                        fields: BTreeMap::from([
                            (
                                "command".into(),
                                serde_json::Value::String(if name.is_empty() {
                                    "assignment".into()
                                } else {
                                    name
                                }),
                            ),
                            (
                                "kind".into(),
                                serde_json::Value::String(command_kind.into()),
                            ),
                            ("exitCode".into(), serde_json::Value::from(result.code)),
                            ("stdoutBytes".into(), serde_json::Value::from(result.stdout.len())),
                            ("stdoutSha256".into(), serde_json::Value::String(format!("{:x}", Sha256::digest(&result.stdout)))),
                            ("stderrBytes".into(), serde_json::Value::from(result.stderr.len())),
                            ("stderrSha256".into(), serde_json::Value::String(format!("{:x}", Sha256::digest(&result.stderr)))),
                            ("consumedSubstitutionOperationIds".into(), serde_json::json!(substitution_operation_ids)),
                            ("forwardedStderrOperationIds".into(), serde_json::json!(forwarded_stderr_operation_ids)),
                        ]),
                    },
                )
                .await?;
                result.mutations.retain(|path| !crate::filesystem::is_null(path));
                if !result.mutations.is_empty() {
                    let paths = crate::mutation::command_mutation_paths(project.canonical_root(), &result.mutations);
                    let event = project.broker().publish(
                        flint_core::MutationSourceClass::Command,
                        &format!("{id}:{}:mutation:", operation.id),
                        paths,
                        Some(id.clone()),
                        true,
                    );
                    services.mutations.append(crate::mutation::project_to_v1(
                        &event,
                        project.canonical_root(),
                    ))
                    .await
                    .map_err(host_error)?;
                }
                pipeline_input = result.stdout;
                stderr.extend(result.stderr);
                pipeline_code = result.code;
                if pipeline.commands.len() == 1 {
                    variables = command_variables;
                    cwd = result.cwd;
                }
            }
            stdout.extend(pipeline_input);
            last_code = if pipeline.negated {
                if pipeline_code == 0 { 1 } else { 0 }
            } else {
                pipeline_code
            };
            if let Some(code) = pending_exit {
                last_code = code;
                break 'lists;
            }
            if capture_partial {
                budget.update_partial_output(&stdout, &stderr);
            }
        }
    }
    let observed = stdout.len() as u64 + stderr.len() as u64;
    // The check is against the REQUEST-wide total: nested executions already
    // debited their observed bytes while running.
    let total_observed = budget.observed_bytes.fetch_add(observed, Ordering::Relaxed) + observed;
    if total_observed > request.limits.combined_observed_bytes {
        return Ok(InternalExecutionOutcome {
            result: failed_result_with_output_evidence(
                id,
                ExecutionOutcome::Failed,
                FlintError::new(
                    ErrorCode::OutputLimitExceeded,
                    "combined output limit exceeded",
                ),
                &request.limits,
                stdout,
                stderr,
                evidence,
            ),
            environment: variables,
            cwd,
            status: last_code,
        });
    }
    // FLINT-ENV-001: after a script COMPLETES, name every referenced variable
    // the shell withheld because the host defines it, so an empty read is
    // attributable to the filter instead of reading as an absence. Embedded
    // appends exactly these notices to the script's semantic stderr: one scan
    // of the raw script against the final environment, deduplicated, top-level
    // only (a nested substitution never adds notices of its own), and never
    // on a refusal or failure -- those already carry their own error.
    if parent_operation_id.is_none() {
        for name in filtered_names_referenced(&request.script, &variables) {
            stderr.extend_from_slice(
                format!(
                    "flint: {name} is unset inside Flint's sanitized environment, but the host defines it. This is a filter, not a missing tool - run `env --policy` for the rule.\n"
                )
                .as_bytes(),
            );
        }
    }
    let result = ExecutionResult {
        execution_id: id.clone(),
        outcome: ExecutionOutcome::Completed,
        shell_exit_code: Some(last_code),
        stdout: OutputDescriptor::from_bytes(&stdout, request.limits.stdout_retained_bytes),
        stderr: OutputDescriptor::from_bytes(&stderr, request.limits.stderr_retained_bytes),
        evidence,
        runtime_error: None,
    };
    let _ = events.send(RuntimeEvent::Stdout {
        execution_id: id.clone(),
        bytes: result.stdout.retained.clone(),
    });
    let _ = services
        .events
        .emit(RuntimeEvent::Stdout {
            execution_id: id.clone(),
            bytes: result.stdout.retained.clone(),
        })
        .await;
    let _ = events.send(RuntimeEvent::Stderr {
        execution_id: id.clone(),
        bytes: result.stderr.retained.clone(),
    });
    let _ = services
        .events
        .emit(RuntimeEvent::Stderr {
            execution_id: id.clone(),
            bytes: result.stderr.retained.clone(),
        })
        .await;
    Ok(InternalExecutionOutcome {
        result,
        environment: variables,
        cwd,
        status: last_code,
    })
}

/// One output struct per `$(...)` body: the splice payload (captured stdout
/// plus the body's exit status, which becomes `$?` for the rest of the
/// command at splice time), and the body's stderr, which bash forwards to
/// the outer command's stderr (only stdout is captured).
struct SubstitutionOutput {
    result: SubstitutionResult,
    stderr: Vec<u8>,
    operation_id: String,
}

/// Whether an EXPANDED word is an assignment prefix (`NAME=value`): non-empty
/// name of alphanumerics/underscores not starting with a digit. Mirrors
/// embedded's `is_assignment` exactly.
fn is_assignment(value: &str) -> bool {
    value.split_once('=').is_some_and(|(key, _)| {
        !key.is_empty()
            && key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            && !key.starts_with(|ch: char| ch.is_ascii_digit())
    })
}

/// Why a command substitution could not produce its output. The caller turns
/// these into the same structured results the outer execution would produce
/// for the equivalent failure — a denial inside a substitution denies the
/// whole command, exactly as if it had been written flat.
enum SubstitutionFailure {
    Execution { error: FlintError, outcome: ExecutionOutcome, stderr: Vec<u8> },
    Cancelled { stderr: Vec<u8> },
}

/// Execute every `$(...)` in a raw word, left to right, and return the
/// captured stdout of each body. Each body runs as a FULL nested execution —
/// parsed, policy-gated, capability-resolved, evidenced — never as a shortcut
/// around the broker. The command actually authorized is the command actually
/// executed, for the substitution's contents too.
#[allow(clippy::too_many_arguments)]
async fn run_command_substitutions(
    raw: &str,
    id: &str,
    request: &ExecutionRequest,
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    cancel_reason: &Arc<AtomicU8>,
    evidence: &mut Vec<EvidenceEvent>,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
    word_index: usize,
    state: &mut NestedShellState,
) -> Result<Vec<SubstitutionOutput>, SubstitutionFailure> {
    let mut outputs = Vec::new();
    for (body_index, body) in command_substitutions(raw)
        .map_err(|error| SubstitutionFailure::Execution {
            outcome: ExecutionOutcome::Failed,
            error,
            stderr: Vec::new(),
        })?
        .into_iter()
        .enumerate()
    {
        // Nested output is CONSUMED semantically — spliced into command text
        // and forwarded as stderr — never merely presented. Its retention
        // therefore floors at the semantic observed limit, so a presentation
        // cap can never silently truncate the command text a substitution
        // produces. The semantic limit itself (combined_observed_bytes) and
        // everything else inherit unchanged.
        let semantic_retention =
            usize::try_from(request.limits.combined_observed_bytes).unwrap_or(usize::MAX);
        let mut nested_limits = request.limits.clone();
        nested_limits.stdout_retained_bytes = nested_limits.stdout_retained_bytes.max(semantic_retention);
        nested_limits.stderr_retained_bytes = nested_limits.stderr_retained_bytes.max(semantic_retention);
        let nested_request = ExecutionRequest {
            script: body,
            cwd: state.cwd.clone(),
            state_root: request.state_root.clone(),
            environment: state.variables.clone(),
            limits: nested_limits,
            correlation: request.correlation.clone(),
        };
        // Relay the outer cancellation/timeout into the nested execution so a
        // substitution can never outlive the command that contains it.
        let (nested_cancel_tx, nested_cancel_rx) = oneshot::channel();
        let relay_done = Arc::new(AtomicBool::new(false));
        let relay = {
            let done = relay_done.clone();
            let reason = cancel_reason.clone();
            tokio::spawn(async move {
                loop {
                    if done.load(Ordering::Acquire) {
                        return;
                    }
                    if reason.load(Ordering::Acquire) != 0 {
                        let _ = nested_cancel_tx.send(());
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };
        // Nested runs keep the outer execution id and reuse the outer
        // services; their public event stream is discarded because the
        // substitution's stdout is captured, not streamed.
        // Boxed to break the recursion cycle: a substitution body can itself
        // contain substitutions, so the future graph is genuinely recursive.
        let nested_operation_prefix = format!(
            "{}/substitution:{word_index}:body:{body_index}",
            operation.id
        );
        let nested = Box::pin(execute_request(
            nested_request,
            id.to_string(),
            services.clone(),
            nested_cancel_rx,
            cancel_reason.clone(),
            broadcast::channel(64).0,
            budget,
            nested_operation_prefix.clone(),
            Some(nested_operation_prefix.clone()),
            false,
            state.status,
        ))
        .await;
        relay_done.store(true, Ordering::Release);
        relay.abort();
        let outcome = nested.map_err(|error| SubstitutionFailure::Execution {
            outcome: ExecutionOutcome::Failed,
            error,
            stderr: Vec::new(),
        })?;
        // Nested evidence joins the outer result in assignment order: every
        // sequence was already assigned globally at record time, so the merge
        // is a plain append — no post-hoc renumbering anywhere.
        evidence.extend(outcome.result.evidence);
        match outcome.result.outcome {
            // A nonzero inner status does NOT fail the outer command — bash
            // splices the captured output and carries on.
            ExecutionOutcome::Completed => {
                let status = outcome.result.shell_exit_code.unwrap_or(0);
                state.variables = outcome.environment;
                state.cwd = outcome.cwd;
                state.status = outcome.status;
                let substitution_identity = OperationIdentity::new(
                    nested_operation_prefix.clone(),
                    Some(operation.id.clone()),
                );
                record_evidence(
                    services,
                    events,
                    evidence,
                    budget,
                    &substitution_identity,
                    EvidenceEvent {
                        execution_id: id.to_string(),
                        sequence: 0,
                        kind: "substitution_completed".into(),
                        fields: BTreeMap::from([
                            ("shellExitCode".into(), serde_json::json!(status)),
                            ("cleanupComplete".into(), serde_json::Value::Bool(true)),
                            ("stdout".into(), serde_json::to_value(&outcome.result.stdout).unwrap_or_default()),
                            ("stderr".into(), serde_json::to_value(&outcome.result.stderr).unwrap_or_default()),
                        ]),
                    },
                )
                .await
                .map_err(|error| SubstitutionFailure::Execution {
                    outcome: ExecutionOutcome::Failed,
                    error,
                    stderr: outcome.result.stderr.retained.clone(),
                })?;
                outputs.push(SubstitutionOutput {
                    result: SubstitutionResult {
                        stdout: String::from_utf8_lossy(&outcome.result.stdout.retained).into_owned(),
                        status,
                    },
                    stderr: outcome.result.stderr.retained,
                    operation_id: nested_operation_prefix,
                });
            }
            ExecutionOutcome::Cancelled | ExecutionOutcome::TimedOut => {
                let mut partial_stderr: Vec<u8> = outputs
                    .iter()
                    .flat_map(|output| output.stderr.iter().copied())
                    .collect();
                partial_stderr.extend_from_slice(&outcome.result.stderr.retained);
                let error = outcome.result.runtime_error.clone().unwrap_or_else(|| {
                    FlintError::new(ErrorCode::Cancelled, "nested execution cancelled")
                });
                let terminal = OperationIdentity::new(
                    nested_operation_prefix,
                    Some(operation.id.clone()),
                );
                record_evidence(
                    services,
                    events,
                    evidence,
                    budget,
                    &terminal,
                    EvidenceEvent {
                        execution_id: id.to_string(),
                        sequence: 0,
                        kind: "execution_cancelled".into(),
                        fields: BTreeMap::from([
                            ("errorCode".into(), serde_json::to_value(&error.code).unwrap_or_default()),
                            ("cleanupComplete".into(), serde_json::Value::Bool(true)),
                            ("stdout".into(), serde_json::to_value(&outcome.result.stdout).unwrap_or_default()),
                            ("stderr".into(), serde_json::to_value(&outcome.result.stderr).unwrap_or_default()),
                        ]),
                    },
                )
                .await
                .map_err(|error| SubstitutionFailure::Execution {
                    outcome: ExecutionOutcome::Failed,
                    error,
                    stderr: partial_stderr.clone(),
                })?;
                return Err(SubstitutionFailure::Cancelled {
                    stderr: partial_stderr,
                });
            }
            res_outcome => {
                let mut partial_stderr: Vec<u8> = outputs
                    .iter()
                    .flat_map(|output| output.stderr.iter().copied())
                    .collect();
                partial_stderr.extend_from_slice(&outcome.result.stderr.retained);
                let error = outcome.result.runtime_error.clone().unwrap_or_else(|| {
                        FlintError::new(
                            ErrorCode::InternalError,
                            "nested command substitution failed",
                        )
                    });
                let terminal = OperationIdentity::new(
                    nested_operation_prefix,
                    Some(operation.id.clone()),
                );
                record_evidence(
                    services,
                    events,
                    evidence,
                    budget,
                    &terminal,
                    EvidenceEvent {
                        execution_id: id.to_string(),
                        sequence: 0,
                        kind: "execution_failed".into(),
                        fields: BTreeMap::from([
                            ("outcome".into(), serde_json::to_value(&res_outcome).unwrap_or_default()),
                            ("errorCode".into(), serde_json::to_value(&error.code).unwrap_or_default()),
                            ("cleanupComplete".into(), serde_json::Value::Bool(true)),
                            ("stdout".into(), serde_json::to_value(&outcome.result.stdout).unwrap_or_default()),
                            ("stderr".into(), serde_json::to_value(&outcome.result.stderr).unwrap_or_default()),
                        ]),
                    },
                )
                .await
                .map_err(|error| SubstitutionFailure::Execution {
                    outcome: ExecutionOutcome::Failed,
                    error,
                    stderr: partial_stderr.clone(),
                })?;
                return Err(SubstitutionFailure::Execution {
                    error,
                    outcome: res_outcome,
                    stderr: partial_stderr,
                });
            }
        }
    }
    Ok(outputs)
}

fn failed_result(
    id: String,
    outcome: ExecutionOutcome,
    error: FlintError,
    limits: &ExecutionLimits,
) -> ExecutionResult {
    ExecutionResult {
        execution_id: id,
        outcome,
        shell_exit_code: None,
        stdout: OutputDescriptor::from_bytes(&[], limits.stdout_retained_bytes),
        stderr: OutputDescriptor::from_bytes(&[], limits.stderr_retained_bytes),
        evidence: Vec::new(),
        runtime_error: Some(error),
    }
}

fn failed_result_with_evidence(
    id: String,
    outcome: ExecutionOutcome,
    error: FlintError,
    limits: &ExecutionLimits,
    evidence: Vec<EvidenceEvent>,
) -> ExecutionResult {
    ExecutionResult {
        evidence,
        ..failed_result(id, outcome, error, limits)
    }
}

fn failed_result_with_output_evidence(
    id: String,
    outcome: ExecutionOutcome,
    error: FlintError,
    limits: &ExecutionLimits,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    evidence: Vec<EvidenceEvent>,
) -> ExecutionResult {
    ExecutionResult {
        stdout: OutputDescriptor::from_bytes(&stdout, limits.stdout_retained_bytes),
        stderr: OutputDescriptor::from_bytes(&stderr, limits.stderr_retained_bytes),
        evidence,
        ..failed_result(id, outcome, error, limits)
    }
}

fn cancellation_result(
    id: String,
    limits: &ExecutionLimits,
    reason: &AtomicU8,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    evidence: Vec<EvidenceEvent>,
) -> ExecutionResult {
    let (outcome, error) = if reason.load(Ordering::Acquire) == 2 {
        (
            ExecutionOutcome::TimedOut,
            FlintError::new(ErrorCode::TimedOut, "execution timed out").cleanup(true),
        )
    } else {
        (
            ExecutionOutcome::Cancelled,
            FlintError::new(ErrorCode::Cancelled, "execution cancelled").cleanup(true),
        )
    };
    failed_result_with_output_evidence(id, outcome, error, limits, stdout, stderr, evidence)
}

async fn record_evidence(
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    evidence: &mut Vec<EvidenceEvent>,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
    mut event: EvidenceEvent,
) -> Result<(), FlintError> {
    // The sequence is assigned HERE, once, from the request-wide counter —
    // before persistence, emission, and the returned copy. Nested executions
    // therefore publish exactly the sequence they were assigned; there is no
    // post-hoc renumbering and no duplicate or restarted number anywhere.
    operation.attach(&mut event);
    event.sequence = budget.evidence.fetch_add(1, Ordering::Relaxed) + 1;
    services
        .evidence
        .append(event.clone())
        .await
        .map_err(host_error)?;
    budget
        .evidence_events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(event.clone());
    evidence.push(event.clone());
    let runtime_event = RuntimeEvent::Evidence(event.clone());
    let _ = events.send(runtime_event.clone());
    services
        .events
        .emit(runtime_event)
        .await
        .map_err(host_error)?;
    Ok(())
}

fn capability_resolution_name(resolution: &CapabilityResolution) -> &'static str {
    match resolution {
        CapabilityResolution::Granted(_) => "granted",
        CapabilityResolution::KnownUnavailable(_) => "known_unavailable",
        CapabilityResolution::Denied { .. } => "denied",
        CapabilityResolution::Unknown => "unknown",
    }
}

/// Classify a non-builtin command head before any capability resolution.
///
/// Recognized compatibility forms are refused here so they can never become
/// external acquisition requests:
///
/// - PowerShell cmdlet heads (the frozen convergence set) follow PowerShell's
///   case-insensitive convention; four map onto Flint builtins and five are
///   refused with a rewrite steer.
/// - DOS/CMD verbs (move/ren/rename/copy/del/erase/md/dir/findstr) are owned
///   builtins as of C56: they dispatch through FOUNDATION_BUILTINS and never
///   reach this classification (CD executed reference,
///   the_cave/convergence_reference/c56/). ST's registry match is
///   case-sensitive, so uppercase spellings (FINDSTR) stay external
///   candidates -- the C15-executed casing pin, kept.
///
/// The tables never consult ambient PATH. `dir.exe` on a Git-for-Windows
/// install or `rename.exe` from an MSYS2 checkout must not turn a cmd-internal
/// verb into an executable, and the absence of such entries must not turn
/// `findstr` into a refusal. Conversely, a genuine external name
/// (`powershell.exe`, `sed`, `findstr`, ...) keeps its external classification
/// whatever its casing or executable suffix; an explicit grant still runs it.
/// The POSIX shell forms below stay case-sensitive: those keywords are
/// case-sensitive in the shells they come from.
/// C30. The command-head shape the executed reference enforces when a head
/// reaches capability resolution: length 1..=64, the first byte must be an
/// CD canonicalizes the command name before classification: lowercased,
/// with a trailing `.exe`/`.cmd` extension stripped. The executed capshape
/// probe pinned `FOO` -> `foo` and `foo.exe` -> `foo`, both UNKNOWN with
/// the canonical form in the diagnostic.
fn canonical_command_name(command: &str) -> String {
    let lower = command.to_ascii_lowercase();
    let stripped = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .unwrap_or(&lower);
    stripped.to_string()
}

/// The head-shape check. A head outside the canonical shape is denied
/// (`CapabilityDenied`) rather than reported unknown — `]` and `(exit`
/// from the executed C30 matrix and the `env -u` child word all refuse
/// exactly here. Validation runs on the CANONICAL name, so uppercase
/// letters and executable suffixes never deny: the executed capshape probe
/// confirmed `FOO` and `foo.exe` both classify UNKNOWN on current CD.
fn capability_name_error(command: &str) -> Option<FlintError> {
    let canonical = canonical_command_name(command);
    let valid_len = (1..=64).contains(&canonical.len());
    let valid_chars = canonical.bytes().enumerate().all(|(index, byte)| {
        if index == 0 {
            byte.is_ascii_alphanumeric()
        } else {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-')
        }
    });
    if !valid_len || !valid_chars {
        return Some(FlintError::new(
            ErrorCode::CapabilityDenied,
            format!("invalid capability name for Flint projection: {command:?}"),
        ));
    }
    None
}

/// The head-classification order the executed capshape probe pinned: a
/// shell-conditional head refuses as UnsupportedConstruct BEFORE the
/// capability-name shape check (`[[ x ]]` -> "Flint does not support shell
/// conditional expressions"), which denies only names still invalid after
/// canonicalization, and only then does an unknown-shaped name reach the
/// CapabilityUnknown fallback.
fn head_refusal(command: &str) -> Option<FlintError> {
    if command == "[[" {
        return Some(
            FlintError::new(ErrorCode::UnsupportedConstruct, "Flint does not support shell conditional expressions")
                .construct("command")
                .with_steer(
                    Steer::new("unsupported_construct")
                        .detail("supportedAlternative", "rewrite using Flint's supported shell subset"),
                ),
        );
    }
    capability_name_error(command)
}

/// The outcome a head-classification refusal carries: name-shape denials are
/// Denied; the shell-conditional refusal is a Failed structural refusal, the
/// same outcome every other unsupported shell command carries.
fn head_refusal_outcome(error: &FlintError) -> ExecutionOutcome {
    if error.code == ErrorCode::UnsupportedConstruct {
        ExecutionOutcome::Failed
    } else {
        ExecutionOutcome::Denied
    }
}

fn unsupported_command_error(command: &str) -> Option<FlintError> {
    let substitute = [
        ("Get-ChildItem", "ls"),
        ("Get-Content", "cat"),
        ("Get-Location", "pwd"),
        ("Select-String", "grep"),
    ]
    .iter()
    .find_map(|(head, builtin)| command.eq_ignore_ascii_case(head).then_some(*builtin));
    if let Some(builtin) = substitute {
        return Some(
            FlintError::new(
                ErrorCode::UnsupportedConstruct,
                format!(
                    "Flint does not support PowerShell cmdlet {command}; rewrite using the supported batch-shell subset"
                ),
            )
            .construct(format!("PowerShell cmdlet {command}"))
            .with_steer(
                Steer::new("unsupported_construct")
                    .command(builtin)
                    .detail("command", command),
            ),
        );
    }

    // C56: the DOS/CMD verbs (move/ren/rename/copy/del/erase/md/dir/findstr)
    // are owned builtins now -- they dispatch through FOUNDATION_BUILTINS and
    // never reach this classification (CD executed reference,
    // the_cave/convergence_reference/c56/).

    let shell_form = matches!(
        command,
        "command" | "read" | "exit" | "eval" | "set" | "source" | "[["
    );
    let unsupported_powershell = [
        "ForEach-Object",
        "Get-Date",
        "Out-String",
        "Select-Object",
        "Start-Process",
    ]
    .iter()
    .any(|head| command.eq_ignore_ascii_case(head));
    if !shell_form && !unsupported_powershell {
        return None;
    }

    let message = if shell_form {
        format!("{command} shell semantics are unsupported by Flint")
    } else {
        format!(
            "Flint does not support PowerShell cmdlet {command}; rewrite using the supported batch-shell subset"
        )
    };
    let construct = if shell_form {
        "command".to_string()
    } else {
        format!("PowerShell cmdlet {command}")
    };
    Some(
        FlintError::new(ErrorCode::UnsupportedConstruct, message)
            .construct(construct)
            .with_steer(
                Steer::new("unsupported_construct")
                    .detail("command", command)
                    .detail(
                        "supportedAlternative",
                        "rewrite using Flint's supported shell subset",
                    ),
            ),
    )
}

/// A recognized compatibility form whose supported destination is a real,
/// already-implemented path in THIS runtime. Data, not match arms, so a rename
/// can never silently orphan a steer and the matrix test can assert the whole
/// surface.
struct AliasSteer {
    commands: &'static [&'static str],
    /// The sanctioned alternative, spelled exactly as it is taught. When
    /// `runnable`, it is also a real command head here.
    use_instead: &'static str,
    example: &'static str,
    runnable: bool,
}

/// C15: the Flint-owned alias/redirect family.
///
/// A row is legitimate only when its destination is a path this runtime can
/// actually take:
///
/// 1. The destination must be a real supported path on BOTH sides. `fetch`
///    qualifies: it is a foundation builtin here and a builtin in Code Dweller.
///    So does "the command directly", because this runtime is already the shell.
///
/// Package-manager and interpreter-ecosystem rows live in
/// [`PREFERENCE_STEERS`] instead, because `bun` and `python` are ordinary
/// external capabilities on both sides rather than Flint-owned paths, so the
/// claim they support is only a preference. They are classified as preferences
/// — never removed, and never described as unreachable.
const ALIAS_STEERS: &[AliasSteer] = &[
    AliasSteer {
        commands: &["httpie", "http"],
        use_instead: "fetch",
        example: "fetch http://127.0.0.1:8000/page.html",
        runnable: true,
    },
    AliasSteer {
        commands: &["sh", "bash", "zsh", "dash"],
        use_instead: "the command directly",
        example: "printf '%s\\n' hello | grep hello",
        runnable: false,
    },
    AliasSteer {
        commands: &["cmd", "cmd.exe"],
        use_instead: "POSIX syntax directly",
        example: "ls -a | grep pattern",
        runnable: false,
    },
];

/// C15: preference steers — "no trusted reason to choose this noncanonical tool,
/// so use the canonical one."
///
/// These make a deliberately WEAKER claim than [`ALIAS_STEERS`] and are therefore
/// bypassable by trusted preference evidence, and are only emitted when their
/// destination is provably reachable.
///
/// The package-manager family is a genuine external-capability family on both
/// sides, so a preference is the honest classification — NOT a removal, and NOT
/// a claim that the tool is unavailable. A prior C15 revision deleted these rows
/// on the premise that `bun` and `python` were unreachable for lacking a builtin
/// or static registry entry; production contradicts that (`INITIAL_CAPABILITIES`
/// seeds them and the host resolves real executables), so they are restored here
/// as preferences.
///
/// The destination gate is what keeps this honest from BOTH directions: a
/// preference toward a tool the host cannot reach would replace one dead end
/// with another, so the steer is withheld and the original tool is classified on
/// its own evidence instead.
const PREFERENCE_STEERS: &[AliasSteer] = &[
    AliasSteer {
        commands: &["npx", "bunx"],
        use_instead: "bun x",
        example: "bun x <package> [args]",
        runnable: false,
    },
    AliasSteer {
        commands: &["npm", "pnpm", "yarn"],
        use_instead: "bun",
        example: "bun install",
        runnable: false,
    },
    AliasSteer {
        commands: &["pip", "pip3"],
        use_instead: "python -m pip",
        example: "python -m pip install <package>",
        runnable: false,
    },
];

/// C15: is a preference row's destination something the agent could actually
/// reach if it followed the advice?
///
/// A preference steer naming an unreachable tool is itself a dead end, so it may
/// only be emitted when the destination is actionable: a Flint builtin, an
/// already-granted command, or a `KnownUnavailable` command for which the host
/// has real acquisition evidence. Standalone has no built-in PATH scanner or
/// static registry; the resolver owns this evidence.
///
/// The probe is SIDE-EFFECT FREE: it calls `probe`, never `resolve`, so it
/// never records a capability request and never fabricates the grant the agent
/// would have to earn by running the destination.
fn preference_destination_is_actionable(
    head: &str,
    capabilities: &dyn CapabilityResolver,
) -> bool {
    crate::builtins::FOUNDATION_BUILTINS.contains(&head)
        || matches!(
            capabilities.probe(head),
            CapabilityProbe::Granted | CapabilityProbe::KnownUnavailable
        )
}

/// C15: the refusal a Flint-owned alias/redirect produces.
///
/// This is a *classification*, not a coverage gap, so it is decided before any
/// capability or policy acquisition. It carries the `builtin_alias` steer kind
/// Code Dweller uses, so the same compatibility intent is named identically on
/// both sides; only the representation of the destination differs (Code Dweller
/// has a `use_instead` field, this runtime has `details["use"]`).
///
/// A granted command still runs: the caller consults this only once the
/// resolver has not returned a grant, so an explicit capability grant keeps its
/// authority over the redirect.
fn alias_redirect_error(command: &str) -> Option<FlintError> {
    // C56 g2: CD's manifest resolution reports the CANONICAL name ('cmd' for
    // a `cmd.exe` invocation). Canonicalize here so the message matches while
    // the resolver request payload keeps the raw head (the C15 pin).
    let canonical = canonical_command_name(command);
    let row = ALIAS_STEERS
        .iter()
        .find(|row| row.commands.iter().any(|name| name.eq_ignore_ascii_case(&canonical)))?;
    Some(compatibility_steer_error(&canonical, row, "builtin_alias"))
}

/// C15: the preference-aware steer, or `None` when trusted evidence says this
/// tool is the one that belongs here, or when the advertised destination is not
/// actionable.
///
/// Bypassing restores ordinary capability classification — granted, then
/// known-unavailable, then an honest unknown — so a user or project that
/// genuinely needs `npm` is never blocked by a preference. Equally, a preference
/// is never emitted toward a tool the host cannot prove it can run, because that
/// would replace one dead end with another.
fn preference_redirect_error(
    command: &str,
    preferences: &crate::preference::PreferenceContext,
    cwd: &Path,
    capabilities: &dyn CapabilityResolver,
) -> Option<FlintError> {
    // User deny-always is a stronger authority than preference. Standalone's
    // denial lives behind the resolver abstraction, so use the side-effect-free
    // probe to let the normal capability path return the real denial/reason.
    if matches!(capabilities.probe(command), CapabilityProbe::Denied) {
        return None;
    }
    if preferences.bypasses_preference(command) {
        return None;
    }
    // Trusted project evidence for this tool, read from the command's EFFECTIVE
    // cwd and bounded by the authoritative workspace root.
    if let Some(tool) = preferences.project_tool(cwd) {
        if tool == crate::preference::PackageTool::from_command(command)? {
            return None;
        }
    }
    let row = PREFERENCE_STEERS
        .iter()
        .find(|row| row.commands.iter().any(|name| name.eq_ignore_ascii_case(command)))?;
    let head = row.use_instead.split_whitespace().next().unwrap_or(row.use_instead);
    if !preference_destination_is_actionable(head, capabilities) {
        return None;
    }
    let mut steer = Steer::new("preference")
        .detail("command", command)
        .detail("use", row.use_instead)
        .detail("example", row.example);
    if row.runnable {
        steer = steer.command(row.use_instead);
    }
    Some(
        FlintError::new(
            ErrorCode::PreferenceRedirect,
            format!(
                "Flint prefers {} over {command} in this context",
                row.use_instead
            ),
        )
        .construct("command")
        .with_steer(steer),
    )
}

fn compatibility_steer_error(
    command: &str,
    row: &AliasSteer,
    kind: &str,
) -> FlintError {
    let mut steer = Steer::new(kind)
        .detail("command", command)
        .detail("use", row.use_instead)
        .detail("example", row.example);
    if row.runnable {
        steer = steer.command(row.use_instead);
    }
    // CD's manifest resolution renders every alias row with this message and
    // no construct (C56 g1/g2: "Flint redirects unsupported command 'cmd' to
    // a supported path", construct empty).
    FlintError::new(
        ErrorCode::UnsupportedConstruct,
        format!("Flint redirects unsupported command '{command}' to a supported path"),
    )
    .with_steer(steer)
}

fn unknown_capability_error(command: &str) -> FlintError {
    // The executed capshape probe pinned the diagnostic verbatim:
    // `unknown or unsupported command: foo` for both `FOO` and `foo.exe`.
    let canonical = canonical_command_name(command);
    // C56 g3: CD's manifest unknown error carries NO construct (observed
    // construct empty for `cls`).
    FlintError::new(
        ErrorCode::CapabilityUnknown,
        format!("unknown or unsupported command: {canonical}"),
    )
    .with_steer(Steer::new("unknown_command").detail("command", command))
}

fn policy_decision_name(decision: &PolicyDecision) -> &'static str {
    match decision {
        PolicyDecision::Allow => "allow",
        PolicyDecision::Deny { .. } => "deny",
    }
}

fn host_error(error: HostError) -> FlintError {
    FlintError::new(
        ErrorCode::InternalError,
        format!("host service {}: {}", error.code, error.message),
    )
}

/// One validated archive interpretation. The parser is side-effect-free; the
/// executor receives only this plan, so it cannot switch command family, mode,
/// archive path, or member operands after authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ArchivePlan {
    ZipCreate {
        archive: String,
        sources: Vec<String>,
    },
    Unzip {
        source: String,
        destination: String,
        list: bool,
    },
    TarCreate {
        archive: String,
        sources: Vec<String>,
        gzip: bool,
    },
    TarList {
        source: String,
        gzip: bool,
    },
    TarExtract {
        source: String,
        destination: String,
        gzip: bool,
    },
}

#[derive(Default)]
struct AuthorizedArchiveCollection {
    entries: Vec<AuthorizedArchiveEntry>,
    directories: BTreeMap<PathBuf, Vec<PathBuf>>,
}

enum AuthorizedArchiveEntry {
    Directory(PathBuf),
    File { source: PathBuf, name: PathBuf },
}

impl ArchivePlan {
    fn add_effects(&self, effects: &mut BuiltinEffects) {
        match self {
            Self::ZipCreate { archive, sources } => {
                effects.writes.push(archive.clone());
                effects.reads.extend(sources.iter().cloned());
            }
            Self::Unzip { source, destination, list } => {
                effects.reads.push(source.clone());
                if !list {
                    effects.writes.push(destination.clone());
                    effects.archive_expand = Some((source.clone(), destination.clone()));
                }
            }
            Self::TarCreate {
                archive, sources, ..
            } => {
                effects.writes.push(archive.clone());
                effects.reads.extend(sources.iter().cloned());
            }
            Self::TarExtract {
                source,
                destination,
                ..
            } => {
                effects.reads.push(source.clone());
                effects.writes.push(destination.clone());
                effects.archive_expand = Some((source.clone(), destination.clone()));
            }
            Self::TarList { source, .. } => effects.reads.push(source.clone()),
        }
    }
}

fn parse_archive_plan(name: &str, args: &[String]) -> Result<Option<ArchivePlan>, FlintError> {
    match name {
        "zip" => {
            let mut operands = Vec::new();
            let mut options = true;
            for arg in args {
                if options && arg == "--" {
                    options = false;
                    continue;
                }
                if options && arg.starts_with('-') && arg != "-" {
                    let cluster = arg.strip_prefix('-').unwrap_or_default();
                    if !cluster.is_empty()
                        && cluster.chars().all(|flag| matches!(flag, 'q' | 'r'))
                    {
                        continue;
                    }
                    return Err(FlintError::new(
                        ErrorCode::UnsupportedOption,
                        format!("unsupported option: {arg}"),
                    ));
                }
                operands.push(arg.clone());
            }
            if operands.len() < 2 {
                return Err(FlintError::new(
                    ErrorCode::ParseError,
                    "zip requires an archive and paths",
                ));
            }
            if operands.iter().any(String::is_empty) {
                return Err(FlintError::new(ErrorCode::ParseError, "zip operands must not be empty"));
            }
            Ok(Some(ArchivePlan::ZipCreate {
                archive: operands[0].clone(),
                sources: operands[1..].to_vec(),
            }))
        }
        "unzip" => {
            let (source, destination, list) = parse_unzip_args(args)?;
            Ok(Some(ArchivePlan::Unzip {
                source: source.to_string(),
                destination: destination.to_string(),
                list,
            }))
        }
        "tar" => {
            let mut create = false;
            let mut extract = false;
            let mut list = false;
            let mut gzip = false;
            let mut file = None;
            let mut directory = None;
            let mut members = Vec::new();
            let mut expect_file = false;
            let mut expect_directory = false;
            let mut options = true;
            let mut index = 0;
            while index < args.len() {
                let arg = &args[index];
                if expect_file {
                    if arg.is_empty() || (arg.starts_with('-') && arg != "-") {
                        return Err(FlintError::new(ErrorCode::ParseError, "tar -f requires an archive name"));
                    }
                    file = Some(arg.clone());
                    expect_file = false;
                    index += 1;
                    continue;
                }
                if expect_directory {
                    if arg.is_empty() || (arg.starts_with('-') && arg != "-") {
                        return Err(FlintError::new(ErrorCode::ParseError, "tar -C requires a directory"));
                    }
                    if directory.replace(arg.clone()).is_some() {
                        return Err(FlintError::new(ErrorCode::ParseError, "tar accepts one -C directory"));
                    }
                    expect_directory = false;
                    index += 1;
                    continue;
                }
                if options && arg == "--" {
                    options = false;
                    index += 1;
                    continue;
                }
                if options && arg == "-C" {
                    if directory.is_some() {
                        return Err(FlintError::new(ErrorCode::ParseError, "tar accepts one -C directory"));
                    }
                    expect_directory = true;
                    index += 1;
                    continue;
                }
                let cluster = arg.strip_prefix('-').unwrap_or(arg);
                if options && !cluster.is_empty() && cluster.chars().all(|flag| "cxtzfv".contains(flag)) {
                    for flag in cluster.chars() {
                        match flag {
                            'c' => create = true,
                            'x' => extract = true,
                            't' => list = true,
                            'z' => gzip = true,
                            'v' => {}
                            'f' => {
                                if file.is_some() || expect_file {
                                    return Err(FlintError::new(ErrorCode::ParseError, "tar accepts one -f archive"));
                                }
                                expect_file = true;
                            }
                            _ => unreachable!(),
                        }
                    }
                    index += 1;
                    continue;
                }
                if options && arg.starts_with('-') && arg != "-" {
                    return Err(FlintError::new(ErrorCode::UnsupportedOption, format!("unsupported option: {arg}")));
                }
                members.push(arg.clone());
                index += 1;
            }
            if expect_file {
                return Err(FlintError::new(ErrorCode::ParseError, "tar -f requires an archive name"));
            }
            if expect_directory {
                return Err(FlintError::new(ErrorCode::ParseError, "tar -C requires a directory"));
            }
            if [create, extract, list].into_iter().filter(|mode| *mode).count() != 1 {
                return Err(FlintError::new(ErrorCode::ParseError, "tar requires exactly one of -c, -x, -t"));
            }
            let archive = file.ok_or_else(|| FlintError::new(ErrorCode::ParseError, "tar requires -f and an archive"))?;
            if archive.is_empty() || members.iter().any(String::is_empty) {
                return Err(FlintError::new(ErrorCode::ParseError, "tar operands must not be empty"));
            }
            if create {
                if members.is_empty() {
                    return Err(FlintError::new(ErrorCode::ParseError, "tar creation requires paths"));
                }
                if directory.is_some() {
                    return Err(FlintError::new(ErrorCode::UnsupportedOption, "tar -C is supported for extraction only"));
                }
                Ok(Some(ArchivePlan::TarCreate { archive, sources: members, gzip }))
            } else if list {
                if !members.is_empty() || directory.is_some() {
                    return Err(FlintError::new(ErrorCode::ParseError, "tar listing accepts only an archive"));
                }
                Ok(Some(ArchivePlan::TarList { source: archive, gzip }))
            } else {
                if !members.is_empty() {
                    return Err(FlintError::new(ErrorCode::ParseError, "tar extraction accepts no member operands"));
                }
                Ok(Some(ArchivePlan::TarExtract {
                    source: archive,
                    destination: directory.unwrap_or_else(|| ".".into()),
                    gzip,
                }))
            }
        }
        _ => Ok(None),
    }
}

fn prepare_recursive_remove_effects(
    effects: &mut BuiltinEffects,
    cwd: &Path,
    filesystem: &crate::filesystem::FileSystem,
) -> Result<(), FlintError> {
    let Some((recursive, paths)) = effects
        .rm_plan
        .as_ref()
        .map(|plan| (plan.recursive, plan.paths.clone()))
    else {
        return Ok(());
    };
    if !recursive {
        return Ok(());
    }
    let targets = paths
        .iter()
        .map(|path| filesystem.recursive_delete_targets(cwd, std::path::Path::new(path)))
        .collect::<Result<Vec<_>, _>>()?;
    effects.deletes = targets
        .iter()
        .flatten()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if let Some(plan) = effects.rm_plan.as_mut() {
        plan.recursive_targets = targets;
    }
    Ok(())
}

/// The filesystem effect an authorization request carries, if any.
/// Recorded after a policy Allow so the runtime honors exactly what the
/// host allowed — a declared operand alone never grants anything.
fn permitted_effect(
    request: &AuthorizationRequest,
) -> Option<(crate::filesystem::EffectKind, std::path::PathBuf)> {
    match request {
        AuthorizationRequest::FileRead { path, .. } => {
            Some((crate::filesystem::EffectKind::Read, path.clone()))
        }
        AuthorizationRequest::FileWrite { path, .. } => {
            Some((crate::filesystem::EffectKind::Write, path.clone()))
        }
        AuthorizationRequest::FileDelete { path, .. } => {
            Some((crate::filesystem::EffectKind::Delete, path.clone()))
        }
        _ => None,
    }
}

fn builtin_authorizations(
    execution_id: &str,
    name: &str,
    effects: &BuiltinEffects,
    cwd: &std::path::Path,
    filesystem: &crate::filesystem::FileSystem,
) -> Result<Vec<AuthorizationRequest>, FlintError> {
    let read = |path: &str| {
        Ok(AuthorizationRequest::FileRead {
            execution_id: execution_id.to_string(),
            path: filesystem.lexical(cwd, std::path::Path::new(path)),
        })
    };
    let write = |path: &str| {
        Ok(AuthorizationRequest::FileWrite {
            execution_id: execution_id.to_string(),
            path: filesystem.lexical(cwd, std::path::Path::new(path)),
        })
    };
    let delete = |path: &str| {
        Ok(AuthorizationRequest::FileDelete {
            execution_id: execution_id.to_string(),
            path: filesystem.lexical(cwd, std::path::Path::new(path)),
        })
    };
    let mut requests = Vec::new();
    if name == "zip" || (name == "tar" && effects.archive_expand.is_none()) {
        // Archive creation declares its output before its input files, matching
        // the operation order of the archive builtin.
        for path in &effects.writes {
            requests.push(write(path)?);
        }
        for path in &effects.reads {
            requests.push(read(path)?);
        }
    } else if effects.reads.len() == 1 && effects.deletes.len() == 1 && effects.writes.len() == 1 {
        requests.push(read(&effects.reads[0])?);
        // `mv` declares read, delete, write in operation order. The shape is
        // intentionally recognized from the interpreted effect set, not from
        // a second argv parser.
        for path in &effects.deletes {
            requests.push(delete(path)?);
        }
        for path in &effects.writes {
            requests.push(write(path)?);
        }
    } else {
        for path in &effects.reads {
            requests.push(read(path)?);
        }
        for path in &effects.writes {
            requests.push(write(path)?);
        }
        for path in &effects.deletes {
            requests.push(delete(path)?);
        }
    }
    if let Some((source, destination)) = &effects.archive_expand {
        requests.push(AuthorizationRequest::ArchiveExpand {
            execution_id: execution_id.to_string(),
            source: filesystem.lexical(cwd, std::path::Path::new(source)),
            destination: filesystem.lexical(cwd, std::path::Path::new(destination)),
        });
    }
    Ok(requests)
}

#[allow(
    clippy::too_many_arguments,
    reason = "descendant authorization records policy decisions before filesystem access"
)]
async fn authorize_descendant_read(
    execution_id: &str,
    command: &str,
    path: &Path,
    cwd: &Path,
    filesystem: &crate::filesystem::FileSystem,
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    evidence: &mut Vec<EvidenceEvent>,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
) -> Result<(), FlintError> {
    let decision = services
        .policy
        .evaluate(AuthorizationRequest::FileRead {
            execution_id: execution_id.to_string(),
            path: filesystem.lexical(cwd, path),
        })
        .await
        .map_err(host_error)?;
    record_evidence(
        services,
        events,
        evidence,
        budget,
        operation,
        EvidenceEvent {
            execution_id: execution_id.to_string(),
            sequence: 0,
            kind: "authorization_decision".into(),
            fields: BTreeMap::from([
                ("command".into(), serde_json::Value::String(command.into())),
                (
                    "decision".into(),
                    serde_json::Value::String(policy_decision_name(&decision).into()),
                ),
            ]),
        },
    )
    .await?;
    if let PolicyDecision::Deny { code, reason, steer } = decision {
        let mut error = FlintError::new(code, reason).construct("builtin");
        if let Some(steer) = steer {
            error = error.with_steer(steer);
        }
        return Err(error);
    }
    filesystem.permit_effect(crate::filesystem::EffectKind::Read, path);
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "archive traversal spans policy, evidence, and filesystem state"
)]
async fn collect_authorized_archive_entries(
    execution_id: &str,
    command: &str,
    sources: &[String],
    cwd: &Path,
    filesystem: &crate::filesystem::FileSystem,
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    evidence: &mut Vec<EvidenceEvent>,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
) -> Result<AuthorizedArchiveCollection, FlintError> {
    if sources.is_empty() {
        return Err(FlintError::new(
            ErrorCode::ParseError,
            "archive requires at least one path",
        ));
    }

    let mut collection = AuthorizedArchiveCollection::default();
    let mut pending = Vec::new();
    for raw in sources.iter().rev() {
        let name = crate::archive::safe_path(raw.trim_end_matches(['/', '\\']))?;
        if name.file_name().is_none() {
            return Err(crate::archive::unsafe_entry(raw));
        }
        let source = filesystem.resolve_existing(cwd, Path::new(raw), crate::filesystem::EffectKind::Read)?;
        pending.push((source, name, true));
    }

    while let Some((source, name, root)) = pending.pop() {
        if !root {
            authorize_descendant_read(
                execution_id,
                command,
                &source,
                cwd,
                filesystem,
                services,
                events,
                evidence,
                budget,
                operation,
            )
            .await?;
        }

        let metadata = filesystem.entry_metadata(cwd, &source)?;
        if crate::filesystem::is_reparse_point(&metadata) {
            return Err(crate::archive::unsafe_entry(&source.to_string_lossy()));
        }
        if metadata.is_dir() {
            let children = filesystem.read_dir(cwd, &source)?;
            collection
                .entries
                .push(AuthorizedArchiveEntry::Directory(name.clone()));
            collection
                .directories
                .insert(source.clone(), children.clone());
            for child in children.into_iter().rev() {
                let child_name = child
                    .file_name()
                    .map(PathBuf::from)
                    .ok_or_else(|| crate::archive::unsafe_entry(&child.to_string_lossy()))?;
                let child_name = crate::archive::safe_path(
                    &name.join(child_name).to_string_lossy(),
                )?;
                pending.push((child, child_name, false));
            }
        } else if metadata.is_file() {
            collection
                .entries
                .push(AuthorizedArchiveEntry::File { source, name });
        } else {
            return Err(crate::archive::unsafe_entry(&source.to_string_lossy()));
        }
    }
    Ok(collection)
}

#[allow(
    clippy::too_many_arguments,
    reason = "du traversal authorizes each discovered path before collecting its metadata"
)]
async fn collect_authorized_du_traversal(
    execution_id: &str,
    command: &str,
    plan: &DuPlan,
    cwd: &Path,
    filesystem: &crate::filesystem::FileSystem,
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    evidence: &mut Vec<EvidenceEvent>,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
) -> Result<DuTraversalSnapshot, FlintError> {
    struct Frame {
        source: PathBuf,
        display: String,
        root: bool,
        initialized: bool,
        is_directory: bool,
        children: Vec<PathBuf>,
        next_child: usize,
        bytes: u64,
        entries_postorder: Vec<DuEntrySnapshot>,
    }

    let mut snapshot = DuTraversalSnapshot::default();
    for target in &plan.targets {
        let display = target.trim_end_matches(['/', '\\']).to_string();
        let mut frames = vec![Frame {
            source: PathBuf::from(target),
            display: display.clone(),
            root: true,
            initialized: false,
            is_directory: false,
            children: Vec::new(),
            next_child: 0,
            bytes: 0,
            entries_postorder: Vec::new(),
        }];
        while !frames.is_empty() {
            if !frames.last().expect("du frame").initialized {
                let (source, is_root) = {
                    let frame = frames.last().expect("du frame");
                    (frame.source.clone(), frame.root)
                };
                if !is_root {
                    authorize_descendant_read(
                        execution_id,
                        command,
                        &source,
                        cwd,
                        filesystem,
                        services,
                        events,
                        evidence,
                        budget,
                        operation,
                    )
                    .await?;
                }
                let metadata = filesystem.entry_metadata(cwd, &source)?;
                let is_reparse = crate::filesystem::is_reparse_point(&metadata);
                let is_directory = metadata.is_dir() && !is_reparse;
                let children = if is_directory {
                    filesystem.read_dir(cwd, &source)?
                } else {
                    Vec::new()
                };
                let frame = frames.last_mut().expect("du frame");
                frame.initialized = true;
                frame.is_directory = is_directory;
                if is_directory {
                    frame.children = children;
                } else if !is_reparse {
                    frame.bytes = metadata.len();
                    frame.entries_postorder.push(DuEntrySnapshot {
                        display: frame.display.clone(),
                        bytes: metadata.len(),
                        is_directory: false,
                    });
                }
                continue;
            }

            let child = {
                let frame = frames.last_mut().expect("du frame");
                if frame.next_child < frame.children.len() {
                    let child = frame.children[frame.next_child].clone();
                    frame.next_child += 1;
                    let name = child
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .ok_or_else(|| FlintError::new(ErrorCode::IoDenied, "du encountered an unnamed entry"))?;
                    Some((child, format!("{}/{}", frame.display, name)))
                } else {
                    None
                }
            };
            if let Some((source, display)) = child {
                frames.push(Frame {
                    source,
                    display,
                    root: false,
                    initialized: false,
                    is_directory: false,
                    children: Vec::new(),
                    next_child: 0,
                    bytes: 0,
                    entries_postorder: Vec::new(),
                });
                continue;
            }

            let mut finished = frames.pop().expect("du frame");
            if finished.is_directory {
                finished.entries_postorder.push(DuEntrySnapshot {
                    display: finished.display.clone(),
                    bytes: finished.bytes,
                    is_directory: true,
                });
            }
            if let Some(parent) = frames.last_mut() {
                parent.bytes = parent.bytes.saturating_add(finished.bytes);
                parent.entries_postorder.append(&mut finished.entries_postorder);
            } else {
                snapshot.targets.push(DuTargetSnapshot {
                    display: display.clone(),
                    bytes: finished.bytes,
                    is_directory: finished.is_directory,
                    entries_postorder: finished.entries_postorder,
                });
            }
        }
    }
    Ok(snapshot)
}

fn read_authorized_archive_entries(
    collection: &AuthorizedArchiveCollection,
    cwd: &Path,
    filesystem: &crate::filesystem::FileSystem,
) -> Result<Vec<crate::archive::ArchiveEntry>, FlintError> {
    collection
        .entries
        .iter()
        .map(|entry| match entry {
            AuthorizedArchiveEntry::Directory(name) => {
                Ok(crate::archive::ArchiveEntry::Directory(name.clone()))
            }
            AuthorizedArchiveEntry::File { source, name } => Ok(
                crate::archive::ArchiveEntry::File(name.clone(), filesystem.read(cwd, source)?),
            ),
        })
        .collect()
}

fn validate_archive_entry_set(
    collection: &AuthorizedArchiveCollection,
    cwd: &Path,
    filesystem: &crate::filesystem::FileSystem,
) -> Result<(), FlintError> {
    for (directory, expected) in &collection.directories {
        let observed = filesystem.read_dir(cwd, directory)?;
        if observed != *expected {
            return Err(FlintError::new(
                ErrorCode::IoDenied,
                format!(
                    "archive sources changed after authorization: {}",
                    directory.display()
                ),
            )
            .construct("archive"));
        }
    }
    Ok(())
}

fn is_fetch_command(name: &str) -> bool {
    matches!(name, "fetch" | "curl" | "wget")
}

/// C56 supplement (receipt a9eaff0b): CD's executor lowercases the command
/// head before registry lookup (executor.rs:2702 `to_ascii_lowercase`), so
/// head matching is case-insensitive BY DESIGN -- `DEL`, `Del`, `DIR`, and
/// `ECHO` all dispatch on CD. The canonical head is therefore the lowercased
/// spelling (with the curl/wget fetch aliases), uniformly for every dispatch
/// path: main pipeline, xargs children, env children, and timeout children.
fn canonical_fetch_head(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower == "curl" || lower == "curl.exe" {
        "curl".to_string()
    } else if lower == "wget" || lower == "wget.exe" {
        "wget".to_string()
    } else {
        lower
    }
}

fn fetch_remote_name(url: &str) -> Result<String, FlintError> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let name = without_query.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name.contains(':') || matches!(name, "." | "..") {
        return Err(FlintError::new(ErrorCode::ExecutionFailed, format!("curl -O cannot derive a filename from {url}; use -o <file>")));
    }
    Ok(name.to_string())
}

#[derive(Debug, Clone)]
struct FetchPlan {
    url: Option<String>,
    output_path: Option<String>,
    remote_name_output: bool,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout: Duration,
    head_only: bool,
    include_headers: bool,
    fail_on_http_error: bool,
}

impl Default for FetchPlan {
    fn default() -> Self {
        Self {
            url: None,
            output_path: None,
            remote_name_output: false,
            method: "GET".into(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(30),
            head_only: false,
            include_headers: false,
            fail_on_http_error: false,
        }
    }
}

fn fetch_value(args: &[String], index: &mut usize, flag: &str, name: &str) -> Result<String, FlintError> {
    *index += 1;
    args.get(*index).cloned().ok_or_else(|| FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: {flag} requires a value")))
}

fn reject_unspendable_fetch_handle(value: &str) -> Result<(), FlintError> {
    if value.contains("{{secret:") {
        Err(FlintError::new(ErrorCode::PolicyDenied, "standalone fetch cannot spend secret handles in headers, bodies, or URLs"))
    } else {
        Ok(())
    }
}

fn unsupported_fetch_flag(name: &str, flag: &str) -> FlintError {
    if name == "fetch" {
        return FlintError::new(ErrorCode::UnsupportedOption, format!("unsupported option: {flag}"));
    }
    let supported = if name == "curl" {
        "-s -S -f -L -o <file> -O -H <header> -X <method> -d <data> -m <secs> -I -i"
    } else {
        "-q -O <file> -H <header> -X <method> -d <data> -m <secs> -i -I -f -L"
    };
    FlintError::new(ErrorCode::UnsupportedConstruct, format!("{name} does not support {flag} in Flint"))
        .construct("option")
        .with_steer(Steer::new("flag_subset").detail("use", format!("the supported {name} subset: {supported}")))
}

fn parse_fetch_args(name: &str, args: &[String]) -> Result<FetchPlan, FlintError> {
    let mut plan = FetchPlan::default();
    let mut index = 0;
    let mut explicit_method = false;
    while index < args.len() {
        match args[index].as_str() {
            "-o" | "--output" => plan.output_path = Some(fetch_value(args, &mut index, "-o", name)?),
            "-O" if name == "curl" => plan.remote_name_output = true,
            "-O" if name == "wget" => plan.output_path = Some(fetch_value(args, &mut index, "-O", name)?),
            "-s" | "-S" | "--silent" | "--show-error" if name == "curl" => {}
            "-q" if name == "wget" => {}
            "-L" | "--location" => {}
            "-i" | "--include" => plan.include_headers = true,
            "-I" | "--head" => { plan.head_only = true; plan.include_headers = true; }
            "-f" | "--fail" => plan.fail_on_http_error = true,
            "-X" | "--request" => {
                plan.method = fetch_value(args, &mut index, "-X", name)?.to_ascii_uppercase();
                reqwest::Method::from_bytes(plan.method.as_bytes()).map_err(|error|
                    FlintError::new(ErrorCode::ExecutionFailed, format!("invalid HTTP method: {error}"))
                )?;
                explicit_method = true;
            }
            "-H" | "--header" => {
                let raw = fetch_value(args, &mut index, "-H", name)?;
                let (header_name, value) = raw.split_once(':').ok_or_else(|| FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: -H requires Name: value")))?;
                let header_name = header_name.trim();
                let value = value.trim();
                reqwest::header::HeaderName::from_bytes(header_name.as_bytes()).map_err(|error|
                    FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: invalid header name: {error}"))
                )?;
                reqwest::header::HeaderValue::from_str(value).map_err(|error|
                    FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: invalid header value: {error}"))
                )?;
                reject_unspendable_fetch_handle(value)?;
                if header_name.eq_ignore_ascii_case("authorization") || header_name.eq_ignore_ascii_case("proxy-authorization") {
                    return Err(FlintError::new(ErrorCode::PolicyDenied, "standalone fetch cannot spend credential headers"));
                }
                plan.headers.push((header_name.to_string(), value.to_string()));
            }
            "-d" | "--data" | "--data-raw" => {
                let raw = fetch_value(args, &mut index, "-d", name)?;
                reject_unspendable_fetch_handle(&raw)?;
                plan.body = Some(raw.into_bytes());
                if !explicit_method { plan.method = "POST".into(); }
            }
            "-m" | "--max-time" | "--timeout" => {
                let raw = fetch_value(args, &mut index, "-m", name)?;
                let seconds: f64 = raw.parse().map_err(|_| FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: invalid timeout value: {raw}")))?;
                if !seconds.is_finite() { return Err(FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: invalid timeout value: {raw}"))); }
                plan.timeout = Duration::from_secs_f64(seconds.clamp(0.05, 300.0));
            }
            "-u" | "--user" if name == "curl" => {
                let _ = fetch_value(args, &mut index, "-u", name)?;
                return Err(FlintError::new(ErrorCode::PolicyDenied, "standalone curl cannot spend vaulted or plaintext credentials"));
            }
            "-u" | "--user" if name == "wget" => {
                return Err(FlintError::new(ErrorCode::PolicyDenied, "wget does not accept -u; use a governed request header"));
            }
            value if value.starts_with('-') => {
                return Err(unsupported_fetch_flag(name, value));
            }
            value if plan.url.is_none() => {
                reject_unspendable_fetch_handle(value)?;
                plan.url = Some(value.to_string());
            }
            _ => return Err(FlintError::new(ErrorCode::ExecutionFailed, format!("{name}: only one URL per invocation is supported"))),
        }
        index += 1;
    }
    if plan.body.is_some() && !plan.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
        plan.headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
    }
    if plan.remote_name_output && plan.output_path.is_none() {
        if let Some(url) = &plan.url {
            plan.output_path = Some(fetch_remote_name(url)?);
        }
    }
    Ok(plan)
}

async fn run_fetch_builtin(
    command: &str,
    execution_id: &str,
    plan: &FetchPlan,
    cwd: &std::path::Path,
    limits: &ExecutionLimits,
    services: &RuntimeServices,
    filesystem: &crate::filesystem::FileSystem,
) -> Result<(BuiltinOutput, crate::fetch::FetchResponse), FlintError> {
    let request = crate::fetch::FetchRequest {
        url: plan.url.clone().ok_or_else(|| FlintError::new(ErrorCode::ParseError, "fetch requires a URL"))?,
        method: plan.method.clone(),
        headers: plan.headers.clone(),
        body: plan.body.clone(),
        timeout: plan.timeout,
        head_only: plan.head_only,
    };
    let response = crate::fetch::send(
        execution_id, &request,
        limits.network_response_bytes.min(crate::fetch::RESPONSE_LIMIT_BYTES),
        services.policy.as_ref(),
    ).await?;
    let failed_http = plan.fail_on_http_error && response.status >= 400;
    let mut result = BuiltinOutput {
        stdout: Vec::new(), stderr: Vec::new(), code: if failed_http { 22 } else { 0 },
        cwd: cwd.to_path_buf(), mutations: Vec::new(),
    };
    if plan.include_headers {
        result.stderr.extend_from_slice(format!("HTTP/1.1 {}\r\n", response.status).as_bytes());
        for (name, value) in &response.headers {
            result.stderr.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        result.stderr.extend_from_slice(b"\r\n");
    }
    if failed_http {
        result.stderr.extend_from_slice(format!("{command}: the requested URL returned error: {}\n", response.status).as_bytes());
    } else {
        let mut bytes = response.bytes.clone();
        if response.truncated { bytes.extend_from_slice(crate::fetch::TRUNCATION_MARKER.as_bytes()); }
        if let Some(path) = &plan.output_path {
            result.mutations.push(filesystem.write(cwd, std::path::Path::new(path), &bytes, false)?);
        } else {
            result.stdout = bytes;
        }
    }
    Ok((result, response))
}

fn parse_unzip_args(args: &[String]) -> Result<(&str, &str, bool), FlintError> {
    let mut operands = Vec::new();
    let mut destination = ".";
    let mut saw_destination = false;
    let mut list = false;
    let mut options = true;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if options && arg == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && arg == "-d" {
            if saw_destination {
                return Err(FlintError::new(ErrorCode::ParseError, "unzip accepts one -d directory"));
            }
            destination = args.get(index + 1).ok_or_else(|| {
                FlintError::new(ErrorCode::ParseError, "unzip -d requires a directory")
            })?;
            if destination.is_empty() || (destination.starts_with('-') && destination != "-") {
                return Err(FlintError::new(ErrorCode::ParseError, "unzip -d requires a directory"));
            }
            saw_destination = true;
            index += 2;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            let cluster = arg.strip_prefix('-').unwrap_or_default();
            if cluster.is_empty() || !cluster.chars().all(|flag| matches!(flag, 'l' | 'v' | 'q' | 'o')) {
                return Err(FlintError::new(ErrorCode::UnsupportedOption, format!("unsupported option: {arg}")));
            }
            list |= cluster.contains('l') || cluster.contains('v');
            index += 1;
            continue;
        }
        operands.push(arg.as_str());
        index += 1;
    }
    if operands.len() != 1 {
        return Err(FlintError::new(ErrorCode::ParseError, "unzip requires exactly one archive"));
    }
    if operands[0].is_empty() {
        return Err(FlintError::new(ErrorCode::ParseError, "unzip requires an archive"));
    }
    Ok((operands[0], destination, list))
}

fn run_archive_builtin(
    plan: &ArchivePlan,
    cwd: &std::path::Path,
    limits: &ExecutionLimits,
    filesystem: &crate::filesystem::FileSystem,
    authorized_sources: Option<&AuthorizedArchiveCollection>,
) -> Result<BuiltinOutput, FlintError> {
    let mut result = BuiltinOutput { stdout: Vec::new(), stderr: Vec::new(), code: 0, cwd: cwd.to_path_buf(), mutations: Vec::new() };
    match plan {
        ArchivePlan::ZipCreate { archive, .. } => {
            let authorized_sources = authorized_sources.ok_or_else(|| {
                FlintError::new(ErrorCode::InternalError, "archive inputs were not authorized")
            })?;
            let entries = read_authorized_archive_entries(authorized_sources, cwd, filesystem)?;
            let bytes = crate::archive::create_zip(entries)?;
            validate_archive_entry_set(authorized_sources, cwd, filesystem)?;
            result.mutations.push(filesystem.write(cwd, std::path::Path::new(archive), &bytes, false)?);
        }
        ArchivePlan::Unzip { source, destination, list } => {
            let bytes = filesystem.read(cwd, std::path::Path::new(source))?;
            if *list {
                result.stdout = crate::archive::list_zip(&bytes, limits.archive_entries)?
                    .iter()
                    .flat_map(|entry| entry.as_bytes().iter().copied().chain(std::iter::once(b'\n')))
                    .collect();
                return Ok(result);
            }
            let entries = crate::archive::extract_zip(&bytes, limits.archive_entries, limits.archive_expanded_bytes)?;
            result.mutations = filesystem.commit_entries(cwd, std::path::Path::new(destination), &entries)?;
        }
        ArchivePlan::TarList { source, gzip } => {
            let bytes = filesystem.read(cwd, std::path::Path::new(source))?;
            let names = crate::archive::list_tar(
                &bytes,
                *gzip || (bytes.len() >= 2 && bytes[..2] == [0x1f, 0x8b]),
                limits.archive_entries,
            )?;
            result.stdout = names
                .iter()
                .flat_map(|entry| entry.as_bytes().iter().copied().chain(std::iter::once(b'\n')))
                .collect();
        }
        ArchivePlan::TarCreate { archive, gzip, .. } => {
            let authorized_sources = authorized_sources.ok_or_else(|| {
                FlintError::new(ErrorCode::InternalError, "archive inputs were not authorized")
            })?;
            let entries = read_authorized_archive_entries(authorized_sources, cwd, filesystem)?;
            let bytes = crate::archive::create_tar(entries, *gzip)?;
            validate_archive_entry_set(authorized_sources, cwd, filesystem)?;
            result.mutations.push(filesystem.write(cwd, std::path::Path::new(archive), &bytes, false)?);
        }
        ArchivePlan::TarExtract { source, destination, gzip } => {
            let bytes = filesystem.read(cwd, std::path::Path::new(source))?;
            let entries = crate::archive::extract_tar(&bytes, *gzip, limits.archive_entries, limits.archive_expanded_bytes)?;
            result.mutations = filesystem.commit_entries(cwd, std::path::Path::new(destination), &entries)?;
        }
    }
    Ok(result)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the capability boundary keeps cancellation and process-budget inputs explicit"
)]
/// One builtin child command dispatched with full authorization: interpret
/// its effects, evaluate policy, record decisions, permit granted effects,
/// collect recursive-read snapshots, then execute. `env` and `timeout`
/// children dispatch through here so a child can never bypass the
/// authorization its own effects require. (The xargs child loop keeps its
/// own inline copy of this shape; converging the two is deliberately not
/// part of this batch.)
struct ChildRefusal {
    error: FlintError,
    outcome: ExecutionOutcome,
}

#[allow(clippy::too_many_arguments)]
async fn run_builtin_child(
    id: &str,
    command: &str,
    invocation: &[String],
    pipeline_cwd: &Path,
    home: Option<&str>,
    filesystem: &crate::filesystem::FileSystem,
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    evidence: &mut Vec<EvidenceEvent>,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
    input: &[u8],
) -> Result<BuiltinOutput, ChildRefusal> {
    let failed = |error: FlintError| ChildRefusal { error, outcome: ExecutionOutcome::Failed };
    let mut child_effects = match interpret_builtin_effects_with_home(command, invocation, home) {
        Ok(effects) => effects,
        Err(error) => return Err(failed(error)),
    };
    if let Err(error) = prepare_recursive_remove_effects(&mut child_effects, pipeline_cwd, filesystem) {
        return Err(failed(error));
    }
    let authorizations = builtin_authorizations(id, command, &child_effects, pipeline_cwd, filesystem)
        .map_err(failed)?;
    for authorization in authorizations {
        let permitted = permitted_effect(&authorization);
        let decision = services
            .policy
            .evaluate(authorization)
            .await
            .map_err(host_error)
            .map_err(failed)?;
        record_evidence(
            services,
            events,
            evidence,
            budget,
            operation,
            EvidenceEvent {
                execution_id: id.to_string(),
                sequence: 0,
                kind: "authorization_decision".into(),
                fields: BTreeMap::from([
                    ("command".into(), serde_json::Value::String(command.to_string())),
                    ("decision".into(), serde_json::Value::String(policy_decision_name(&decision).into())),
                ]),
            },
        )
        .await
        .map_err(failed)?;
        if let PolicyDecision::Deny { code, reason, steer } = decision {
            let mut error = FlintError::new(code, reason).construct("builtin");
            if let Some(steer) = steer {
                error = error.with_steer(steer);
            }
            return Err(ChildRefusal { error, outcome: ExecutionOutcome::Denied });
        }
        if let Some((kind, path)) = permitted {
            filesystem.permit_effect(kind, &path);
        }
    }
    if let Some(du_plan) = &child_effects.du_plan {
        match collect_authorized_du_traversal(
            id,
            command,
            du_plan,
            pipeline_cwd,
            filesystem,
            services,
            events,
            evidence,
            budget,
            operation,
        )
        .await
        {
            Ok(snapshot) => child_effects.du_snapshot = Some(snapshot),
            Err(error) => {
                let outcome = if matches!(error.code, ErrorCode::PolicyDenied) {
                    ExecutionOutcome::Denied
                } else {
                    ExecutionOutcome::Failed
                };
                return Err(ChildRefusal { error, outcome });
            }
        }
    }
    run_builtin_with_effects(command, invocation, input, pipeline_cwd, filesystem, &child_effects)
        .map_err(failed)
}

#[allow(clippy::too_many_arguments)]
async fn run_xargs_capability(
    execution_id: &str,
    command: &str,
    args: &[String],
    cwd: &std::path::Path,
    shell_environment: &BTreeMap<String, String>,
    request: &ExecutionRequest,
    services: &RuntimeServices,
    events: &broadcast::Sender<RuntimeEvent>,
    evidence: &mut Vec<EvidenceEvent>,
    cancel: &mut oneshot::Receiver<()>,
    cancel_reason: &AtomicU8,
    budget: &ExecutionBudget,
    operation: &OperationIdentity,
) -> Result<BuiltinOutput, FlintError> {
    if let Some(error) = head_refusal(command) {
        return Err(error);
    }
    if let Some(error) = unsupported_command_error(command) {
        return Err(error);
    }
    let resolution = services
        .capabilities
        .resolve(CapabilityRequest {
            execution_id: execution_id.to_string(),
            command: command.to_string(),
        })
        .await
        .map_err(host_error)?;
    record_evidence(
        services,
        events,
        evidence,
        budget,
        operation,
        EvidenceEvent {
            execution_id: execution_id.to_string(),
            sequence: 0,
            kind: "capability_resolution".into(),
            fields: BTreeMap::from([
                ("command".into(), serde_json::Value::String(command.to_string())),
                (
                    "resolution".into(),
                    serde_json::Value::String(capability_resolution_name(&resolution).into()),
                ),
            ]),
        },
    )
    .await?;
    let grant = match resolution {
        CapabilityResolution::Granted(grant) => grant,
        CapabilityResolution::KnownUnavailable(_) => {
            // Same ordering as the top-level dispatcher. A compatibility form
            // outranks the acquisition path; a preference is decided before the
            // grant, because a grant is not project intent.
            if let Some(error) = preference_redirect_error(
                command,
                &services.preference,
                cwd,
                &*services.capabilities,
            )
            .or_else(|| alias_redirect_error(command))
            {
                return Err(error);
            }
            return Err(FlintError::new(
                ErrorCode::CapabilityRequired,
                format!("{command} requires a capability grant"),
            )
            .construct("command")
            .with_steer(Steer::new("request_capability").detail("command", command)))
        }
        CapabilityResolution::Denied { reason } => {
            return Err(FlintError::new(ErrorCode::PolicyDenied, reason).construct("command"))
        }
        CapabilityResolution::Unknown => {
            if let Some(error) = preference_redirect_error(
                command,
                &services.preference,
                cwd,
                &*services.capabilities,
            )
            .or_else(|| alias_redirect_error(command))
            {
                return Err(error);
            }
            return Err(unknown_capability_error(command))
        }
    };
    let decision = services
        .policy
        .evaluate(AuthorizationRequest::ExternalProcess {
            execution_id: execution_id.to_string(),
            command: command.to_string(),
            executable: grant.executable.clone(),
            cwd: cwd.to_path_buf(),
        })
        .await
        .map_err(host_error)?;
    record_evidence(
        services,
        events,
        evidence,
        budget,
        operation,
        EvidenceEvent {
            execution_id: execution_id.to_string(),
            sequence: 0,
            kind: "authorization_decision".into(),
            fields: BTreeMap::from([
                ("command".into(), serde_json::Value::String(command.to_string())),
                (
                    "decision".into(),
                    serde_json::Value::String(policy_decision_name(&decision).into()),
                ),
            ]),
        },
    )
    .await?;
    match decision {
        PolicyDecision::Allow => {}
        PolicyDecision::Deny { code, reason, steer } => {
            let mut error = FlintError::new(code, reason).construct("command");
            if let Some(steer) = steer { error = error.with_steer(steer); }
            return Err(error);
        }
    }
    verify_capability_digest(&grant)?;
    if budget.processes.load(Ordering::Relaxed) >= request.limits.process_count {
        return Err(FlintError::new(
            ErrorCode::CapabilitySpawnFailed,
            format!("process count limit exceeded: {}", request.limits.process_count),
        )
        .construct("process_count"));
    }
    budget.processes.fetch_add(1, Ordering::Relaxed);
    let environment = external_process_environment(shell_environment, &grant.environment);
    let process = crate::process::run(
        crate::process::ProcessSpec {
            executable: grant.executable,
            args: args.iter().map(OsString::from).collect(),
            cwd: crate::process::host_execution_form(cwd),
            environment,
            stdin: crate::process::ProcessStdin::Closed,
        },
        cancel,
        request.limits.combined_observed_bytes,
    )
    .await?;
    if process.cancelled {
        return Err(if cancel_reason.load(Ordering::Acquire) == 2 {
            FlintError::new(ErrorCode::TimedOut, "execution timed out").cleanup(true)
        } else {
            FlintError::new(ErrorCode::Cancelled, "execution cancelled").cleanup(true)
        });
    }
    if process.output_limit_exceeded {
        return Err(FlintError::new(ErrorCode::OutputLimitExceeded, "combined output limit exceeded"));
    }
    Ok(BuiltinOutput {
        stdout: process.stdout,
        stderr: process.stderr,
        code: process.exit_code,
        cwd: cwd.to_path_buf(),
        mutations: Vec::new(),
    })
}

/// C42. The `env --policy` notice, byte-identical to the executed CD
/// reference (receipt ref-c42-14, observed 2026-10-15). The allowlist it
/// documents is host-layer environment policy: the runtime passes the
/// shell environment it is given through to children, and the host that
/// builds `request.environment` owns the filtering the notice describes.
const ENV_POLICY_NOTICE: &str = r#"Flint runs commands in a sanitized environment: the host environment is
cleared and repopulated from a fixed allowlist. A variable absent here may
still be defined on the host. This is a filter, not a missing tool.

Allowed through to child processes:
  SystemRoot
  WINDIR
  TEMP
  TMP
  USERPROFILE
  HOME
  APPDATA
  LOCALAPPDATA
  LANG
  LC_ALL
  TERM
  ProgramFiles
  ProgramFiles(x86)
  ProgramW6432
  ProgramData
  CommonProgramFiles
  CommonProgramFiles(x86)
  CommonProgramW6432
  SystemDrive
  COMSPEC
  PATHEXT
  PROCESSOR_ARCHITECTURE
  NUMBER_OF_PROCESSORS
  CARGO_HOME
  RUSTUP_HOME
  VSINSTALLDIR
  VCINSTALLDIR
  VCToolsInstallDir
  WindowsSdkDir
  WindowsSDKVersion
  WindowsSdkVerBinPath
  LIB
  INCLUDE
  LIBPATH
  LIBCLANG_PATH
  CC
  CXX
  AR
  CMAKE
  CMAKE_GENERATOR
  CMAKE_TOOLCHAIN_FILE
  CMAKE_BUILD_PARALLEL_LEVEL
  SHERPA_ONNX_ARCHIVE_DIR
  SHERPA_ONNX_LIB_DIR

PATH contains Flint command aliases, healthy approved program directories,
and Windows system directories for native child-tool discovery. Flint
command heads still require their own manifest grants. The host PATH is
not inherited; native descendants retain the root process restrictions.
FLINT_ENV_FILTERED=1 marks any environment Flint has filtered.
"#;

fn external_process_environment(
    shell_environment: &BTreeMap<String, String>,
    capability_environment: &BTreeMap<String, String>,
) -> BTreeMap<OsString, OsString> {
    let mut environment: BTreeMap<OsString, OsString> = shell_environment
        .iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    environment.extend(
        capability_environment
            .iter()
            .map(|(key, value)| (key.into(), value.into())),
    );
    environment
}

#[derive(Clone)]
struct PreparedRedirection { fd: u32, kind: RedirectionKind, target: String, path: Option<PathBuf> }

#[derive(Clone)]
enum OutputSink { Stdout, Stderr, File { path: PathBuf, append: bool }, Closed }

struct OutputRoutes { stdout: OutputSink, stderr: OutputSink }

fn prepare_redirections(
    command: &flint_core::SimpleCommand,
    context: &mut ExpansionContext<'_>,
    cwd: &std::path::Path,
    filesystem: &crate::filesystem::FileSystem,
    status: &ExpansionStatus,
) -> Result<Vec<PreparedRedirection>, FlintError> {
    command.redirections.iter().map(|redirection| {
        // Redirection targets never run substitutions — matching embedded
        // Flint, they are refused rather than half-expanded.
        if !command_substitutions(&redirection.target.raw)?.is_empty() {
            return Err(FlintError::new(
                ErrorCode::UnsupportedConstruct,
                "command substitution in redirection targets",
            )
            .at(redirection.target.span.clone()));
        }
        let expanded = expand_word(
            &redirection.target,
            context,
            &[],
            &mut ExpansionStatus {
                current: status.current,
                last_substitution: None,
            },
        )?;
        if expanded.fields.len() != 1 { return Err(FlintError::new(ErrorCode::InvalidExpansion, "redirection target must expand to one field").construct("redirection")); }
        let target = expanded.fields[0].clone();
        let fd = redirection.fd.unwrap_or(match redirection.kind { RedirectionKind::Read | RedirectionKind::DuplicateInput => 0, _ => 1 });
        let path = match redirection.kind {
            RedirectionKind::Read
            | RedirectionKind::Write
            | RedirectionKind::Append
            | RedirectionKind::WriteBoth => Some(filesystem.lexical(cwd, std::path::Path::new(&target))),
            _ => None,
        };
        Ok(PreparedRedirection { fd, kind: redirection.kind.clone(), target, path })
    }).collect()
}

fn redirection_authorizations(execution_id: &str, redirections: &[PreparedRedirection]) -> Vec<AuthorizationRequest> {
    redirections.iter().filter_map(|redirection| match (&redirection.kind, &redirection.path) {
        (RedirectionKind::Read, Some(path)) => Some(AuthorizationRequest::FileRead { execution_id: execution_id.to_string(), path: path.clone() }),
        (RedirectionKind::Write | RedirectionKind::Append | RedirectionKind::WriteBoth, Some(path)) => Some(AuthorizationRequest::FileWrite { execution_id: execution_id.to_string(), path: path.clone() }),
        _ => None,
    }).collect()
}

fn apply_input_redirections(input: &[u8], redirections: &[PreparedRedirection], filesystem: &crate::filesystem::FileSystem, cwd: &std::path::Path) -> Result<(Vec<u8>, OutputRoutes), FlintError> {
    let mut input = input.to_vec();
    let mut routes = OutputRoutes { stdout: OutputSink::Stdout, stderr: OutputSink::Stderr };
    for redirection in redirections {
        match redirection.kind {
            RedirectionKind::Read if redirection.fd == 0 => input = filesystem.read(cwd, redirection.path.as_ref().unwrap())?,
            RedirectionKind::DuplicateInput if redirection.fd == 0 && redirection.target == "-" => input.clear(),
            RedirectionKind::DuplicateInput if redirection.fd == 0 && redirection.target == "0" => {}
            RedirectionKind::Write | RedirectionKind::Append => {
                let sink = OutputSink::File { path: redirection.path.clone().unwrap(), append: matches!(redirection.kind, RedirectionKind::Append) };
                match redirection.fd { 1 => routes.stdout = sink, 2 => routes.stderr = sink, _ => return Err(FlintError::new(ErrorCode::UnsupportedConstruct, "only descriptors 0, 1, and 2 are supported")) }
            }
            RedirectionKind::WriteBoth => {
                let sink = OutputSink::File { path: redirection.path.clone().unwrap(), append: false };
                routes.stdout = sink.clone();
                routes.stderr = sink;
            }
            RedirectionKind::DuplicateOutput => {
                let sink = match redirection.target.as_str() { "-" => OutputSink::Closed, "1" => routes.stdout.clone(), "2" => routes.stderr.clone(), _ => return Err(FlintError::new(ErrorCode::ParseError, "invalid output descriptor")) };
                match redirection.fd { 1 => routes.stdout = sink, 2 => routes.stderr = sink, _ => return Err(FlintError::new(ErrorCode::UnsupportedConstruct, "only descriptors 1 and 2 are supported")) }
            }
            RedirectionKind::Read | RedirectionKind::DuplicateInput => return Err(FlintError::new(ErrorCode::UnsupportedConstruct, "unsupported input descriptor")),
        }
    }
    Ok((input, routes))
}

type RoutedOutput = (Vec<u8>, Vec<u8>, Vec<PathBuf>);

fn route_outputs(stdout: Vec<u8>, stderr: Vec<u8>, routes: OutputRoutes, filesystem: &crate::filesystem::FileSystem, cwd: &std::path::Path) -> Result<RoutedOutput, FlintError> {
    let mut captured_stdout = Vec::new(); let mut captured_stderr = Vec::new(); let mut mutations = Vec::new();
    route_stream(stdout, routes.stdout, filesystem, cwd, &mut captured_stdout, &mut captured_stderr, &mut mutations)?;
    route_stream(stderr, routes.stderr, filesystem, cwd, &mut captured_stdout, &mut captured_stderr, &mut mutations)?;
    Ok((captured_stdout, captured_stderr, mutations))
}

fn route_stream(bytes: Vec<u8>, sink: OutputSink, filesystem: &crate::filesystem::FileSystem, cwd: &std::path::Path, stdout: &mut Vec<u8>, stderr: &mut Vec<u8>, mutations: &mut Vec<PathBuf>) -> Result<(), FlintError> {
    match sink {
        OutputSink::Stdout => stdout.extend(bytes), OutputSink::Stderr => stderr.extend(bytes), OutputSink::Closed => {}
        OutputSink::File { path, append } => mutations.push(filesystem.write(cwd, &path, &bytes, append)?),
    }
    Ok(())
}

fn verify_capability_digest(grant: &crate::host::CapabilityGrant) -> Result<(), FlintError> {
    crate::capability::verify_digest(&grant.executable, &grant.sha256, &grant.command)
}

fn execution_id(request: &ExecutionRequest) -> String {
    static PROCESS_START: OnceLock<u128> = OnceLock::new();
    static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);
    let process_start = PROCESS_START.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    });
    let counter = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let cwd = std::fs::canonicalize(&request.cwd).unwrap_or_else(|_| request.cwd.clone());
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(process_start.to_le_bytes());
    hasher.update(counter.to_le_bytes());
    hasher.update(cwd.to_string_lossy().as_bytes());
    hasher.update(request.script.as_bytes());
    let digest = hasher.finalize();
    let identity = u128::from_be_bytes(digest[..16].try_into().expect("SHA-256 contains 16 leading bytes"));
    format!("flint-{identity:032x}")
}

#[async_trait]
impl PolicyEngine for () {
    async fn evaluate(
        &self,
        _request: crate::host::AuthorizationRequest,
    ) -> Result<crate::host::PolicyDecision, crate::host::HostError> {
        Ok(crate::host::PolicyDecision::Allow)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_archive_plan, run_archive_builtin, AuthorizedArchiveCollection,
        AuthorizedArchiveEntry, BuiltinEffects, ExecutionLimits,
    };
    use crate::filesystem::FileSystem;

    #[test]
    fn c10_archive_execution_consumes_the_authorized_interpretation() {
        let workspace = tempfile::tempdir().unwrap();
        let filesystem = FileSystem::new(workspace.path()).unwrap();
        filesystem
            .write(
                workspace.path(),
                std::path::Path::new("allowed.txt"),
                b"allowed\n",
                false,
            )
            .unwrap();
        filesystem
            .write(
                workspace.path(),
                std::path::Path::new("denied.txt"),
                b"denied\n",
                false,
            )
            .unwrap();
        let mut authorized = vec!["bundle.zip".into(), "allowed.txt".into()];
        let plan = parse_archive_plan("zip", &authorized).unwrap().unwrap();
        let mut effects = BuiltinEffects::default();
        plan.add_effects(&mut effects);

        authorized[0] = "other.tar".into();
        authorized[1] = "denied.txt".into();
        assert_eq!(authorized, vec!["other.tar", "denied.txt"]);
        let authorized_sources = AuthorizedArchiveCollection {
            entries: vec![AuthorizedArchiveEntry::File {
                source: workspace.path().join("allowed.txt"),
                name: std::path::PathBuf::from("allowed.txt"),
            }],
            directories: Default::default(),
        };
        let result = run_archive_builtin(
            &plan,
            workspace.path(),
            &ExecutionLimits::default(),
            &filesystem,
            Some(&authorized_sources),
        )
        .unwrap();

        assert!(!result.mutations.is_empty());
        assert!(workspace.path().join("bundle.zip").exists());
        assert!(!workspace.path().join("other.tar").exists());
        let bytes = std::fs::read(workspace.path().join("bundle.zip")).unwrap();
        assert!(bytes.starts_with(b"PK"), "the authorized zip mode must remain in force");
    }
}
