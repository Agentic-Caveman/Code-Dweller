//! Live backend-owned project symbol service.
//!
//! This is the consumer the picker slice and the backend foundation were built
//! for. It binds the three things the foundation deliberately left open:
//!
//! * the **project root** comes from the session's own trusted workspace
//!   record (`sessions::session_workspace_root`), never from tool arguments;
//! * the **launch context** is the trusted proof the permission pipeline
//!   minted for this exact call (`tools::semantic_launch_authority`), handed in
//!   by value and consumed once by the supervisor. This module never derives a
//!   synthetic authority: a fingerprint it invented would authorize a process
//!   no current decision covers;
//! * the **component state root** is backend configuration shared by projects,
//!   not a model-visible choice.
//!
//! # Ownership model
//!
//! One owned runtime is one `(session, canonical project root, language)`
//! triple. That shape is forced by two facts about the runtime underneath:
//!
//! * `ProjectSymbols::activate` retires every session it already holds before
//!   starting the requested set, so a single runtime can only ever serve one
//!   activation set. Rust and TypeScript therefore need one runtime each, or
//!   every language switch would tear the other language's server down.
//! * the supervisor is constructed with one session's launch authority and
//!   process ownership, so a runtime built for session A must never serve
//!   session B. Keying by root alone silently captured the first session's
//!   authority for every later session on that project.
//!
//! # Coordinator generations
//!
//! [`crate::project_lsp_lifecycle`] tracks one session per `(project,
//! language)`, but several sessions may own a runtime for the same pair. The
//! coordinator's generation is therefore tracked **once per `(project,
//! language)`** in `coordinator`, not per runtime:
//!
//! * the request that receives a wake token records it there;
//! * a runtime that activates without a wake token (the coordinator already
//!   had a live session) inherits that recorded generation;
//! * the generation is reported stopped only when the **last** runtime for the
//!   pair retires, so retiring one session never zeroes another session's
//!   in-flight count and never leaves the coordinator stuck `Running`.
//!
//! Every retirement is fenced on that generation: a shutdown token whose
//! generation is not the one currently recorded retires nothing, so a stale
//! token can never tear down a newer server.
//!
//! # Concurrency
//!
//! The runtime map is a `tokio::sync::Mutex` and is only ever held for short,
//! non-`await` map operations. Building a runtime (opening the project) and
//! activating or retiring a language server happen outside the map lock, under
//! a per-runtime gate, so one language's slow startup cannot block another
//! language or another session. First builds are additionally serialized per
//! key, because two concurrent first requests would otherwise open the same
//! per-runtime state directory twice.
//!
//! # Read authority
//!
//! The symbol plane reads project sources through the runtime's own workspace
//! reader, which the runtime's deny-all policy engine does not guard (that
//! engine exists because the symbol plane never runs scripts). The boundary
//! that keeps a rebound, closed, or narrowed session from reading through a
//! server it no longer owns is therefore here: every request re-checks the
//! session's *current* assignment and read scope through
//! `flint_host::authorize_session_runtime_read` before any server is woken.
//! [`crate::flint_lsp_workspace`] applies the same check to each individual
//! source read once the provider hook that installs it exists.
//!
//! # Component maintenance
//!
//! Semantic work holds a shared read lease on `components` for the whole
//! request; an install/repair/uninstall flow takes the exclusive guard through
//! [`ProjectLspService::begin_component_maintenance`]. Replacing component
//! bytes therefore cannot race a live request, and a request cannot start a
//! server against components that are being replaced.

use crate::flint_lsp_host::CodeDwellerSymbolSupervisor;
use crate::project_lsp_lifecycle::{
    Language, LifecycleError, OperationLease, ProjectLspLifecycle, SessionState, SessionToken,
};
use crate::project_lsp_paths::{relativize_request, request_paths, target_path};
use crate::project_lsp_tools::{self, SemanticRequest};
use async_trait::async_trait;
use flint_symbols::mutation::MutationBroker;
use flint_symbols::project::{identity_for, ActivationRecord, ProjectSymbols, SemanticProjectHost};
use flint_symbols::watcher::SymbolWorkspaceWatcher;
use flint_symbols::{
    LanguageKey, LanguageSessionState, SymbolCancellation, SymbolError, SymbolErrorCode,
    SymbolMutationCommit, SymbolMutationTransaction, SymbolProcessSupervisor,
    SymbolWorkspaceMutator, SymbolWorkspaceReader, SymbolWorkspaceTreeReader,
    SymbolApprovalRequester, SymbolApprovalRequest, SymbolEventSink, SymbolEvidenceSink,
    SymbolOperationEvidence, SymbolRuntimeEvent, SessionServices,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{Mutex as AsyncMutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// Upper bound for the LSP evidence journal, mirroring the preferences file's
/// bounded-store rule. Once full, further evidence is refused (never
/// truncated) until an operator clears it.
const MAX_EVIDENCE_BYTES: u64 = 32 * 1024 * 1024;

/// Upper bound on owned runtimes. Each runtime is one language server for one
/// session's project, so this bounds processes, project leases and per-runtime
/// state directories. A request that would exceed it is refused rather than
/// growing the map without bound.
const MAX_OWNED_RUNTIMES: usize = 32;

/// Upper bound on backend-held prepared rename routes. A route is consumed by
/// the automatic tool mediation path, never exposed as an operator token.
const MAX_RENAME_ROUTES: usize = 64;


fn denied(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ToolsDisabled, message)
}

fn internal(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::InternalError, message)
}

fn component_setup_error(mut error: SymbolError) -> SymbolError {
    if matches!(error.code, SymbolErrorCode::ComponentMissing | SymbolErrorCode::ComponentDrift) {
        error.message = format!("Code intelligence needs component repair in Settings: {}", error.message);
    }
    error
}

/// `LanguageKey` for a source path, by extension only.
fn language_for_path(path: &Path) -> Option<LanguageKey> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "rs" => Some(LanguageKey::Rust),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            Some(LanguageKey::TypeScript)
        }
        "py" | "pyi" => Some(LanguageKey::Python),
        "go" => Some(LanguageKey::Go),
        _ => None,
    }
}

fn lifecycle_language(language: LanguageKey) -> Language {
    match language {
        LanguageKey::Rust => Language::Rust,
        LanguageKey::TypeScript => Language::TypeScript,
        LanguageKey::Python => Language::Python,
        LanguageKey::Go => Language::Go,
    }
}

/// Every query in one batch must address one language; a mixed batch is
/// refused instead of silently splitting across servers.
fn batch_language(paths: impl Iterator<Item = Option<PathBuf>>) -> Option<LanguageKey> {
    let mut selected: Option<LanguageKey> = None;
    for path in paths {
        let language = language_for_path(&path?)?;
        if let Some(previous) = selected {
            if previous != language {
                return None;
            }
        } else {
            selected = Some(language);
        }
    }
    selected
}

/// Which language one decoded request addresses. `find_symbol` may carry an
/// explicit language; every other request derives it from its paths/targets.
fn request_language(request: &SemanticRequest) -> Option<LanguageKey> {
    match request {
        SemanticRequest::Overview(request) => {
            batch_language(request.queries.iter().map(|query| Some(query.path.clone())))
        }
        SemanticRequest::Find(Some(language), _) => Some(*language),
        SemanticRequest::Find(None, request) => {
            batch_language(request.queries.iter().map(|query| query.path.clone()))
        }
        SemanticRequest::References(request) => {
            batch_language(request.queries.iter().map(|query| target_path(&query.target)))
        }
        SemanticRequest::Rename(request) => {
            target_path(&request.target).and_then(|path| language_for_path(&path))
        }
    }
}

async fn request_language_for_project(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    root: &str,
    request: &SemanticRequest,
) -> Result<LanguageKey, SymbolError> {
    if let Some(language) = request_language(request) { return Ok(language); }
    if !matches!(request, SemanticRequest::Find(None, find) if find.queries.iter().all(|query| query.path.is_none())) {
        return Err(internal("semantic request has no single language; pass a path or language"));
    }
    let detected = detect_languages_at_root(paths, session_id, root).await?;
    match detected.candidates.as_slice() {
        [candidate] if detected.complete => Ok(candidate.language),
        _ => Err(internal("project language is ambiguous or detection is incomplete; pass a path or language")),
    }
}

/// Bounded project inspection. No server starts and no components are installed.
async fn detect_languages_at_root(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    root: &str,
) -> Result<flint_symbols::DetectionResult, SymbolError> {
    let reader = crate::flint_lsp_workspace::CodeDwellerWorkspaceReader::new(
        paths.clone(), session_id, PathBuf::from(root),
    )?;
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| internal(format!("resolve project for language detection: {error}")))?;
    let identity = flint_core::CanonicalProjectIdentity {
        schema_version: 1,
        project_id: sha256_label(root),
        canonical_root,
    };
    flint_symbols::detect(&reader, &identity).await
}

/// Used by the UI after a project is selected; uses only the session's current
/// backend-assigned workspace and the same scoped reader as semantic requests.
pub(crate) async fn detect_session_languages(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Result<flint_symbols::DetectionResult, SymbolError> {
    let scope = resolve_session_scope(paths, session_id)?;
    let detected = detect_languages_at_root(paths, session_id, &scope.served_root).await?;
    let current = resolve_session_scope(paths, session_id)?;
    if current.project != scope.project
        || crate::path_safety::normalize(&current.served_root) != crate::path_safety::normalize(&scope.served_root)
    {
        return Err(denied("project assignment changed during language detection"));
    }
    Ok(detected)
}

fn lifecycle_error(error: LifecycleError) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ToolsDisabled, error.to_string())
}

/// Re-check the session's current read authority for the project root and for
/// every source path this request names.
///
/// The symbol plane reads sources through its own workspace reader, so the
/// runtime's deny-all policy engine is not the read boundary. This is: it
/// resolves the session's *current* assignment and read scope, so a session
/// that was closed, rebound to another workspace, or narrowed since the
/// runtime was built cannot keep reading through it.
fn authorize_request_reads(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    root: &str,
    request: &SemanticRequest,
) -> Result<(), SymbolError> {
    let root_path = Path::new(root);
    authorize_read(paths, session_id, root_path)?;
    for path in request_paths(request) {
        let logical = if path.is_absolute() {
            path
        } else {
            root_path.join(path)
        };
        if !crate::path_safety::contains(root_path, &logical) {
            return Err(SymbolError::new(
                SymbolErrorCode::PathOutsideProject,
                format!("semantic path is outside the project workspace: {}", logical.display()),
            ));
        }
        authorize_read(paths, session_id, &logical)?;
    }
    Ok(())
}

fn authorize_read(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    logical: &Path,
) -> Result<(), SymbolError> {
    let identity = crate::path_safety::resolve_for_containment(logical);
    crate::flint_host::authorize_session_runtime_read(paths, session_id, None, &identity, logical)
        .map_err(|error| {
            denied(format!(
                "read_authority_denied(boundary=project_lsp): {error}"
            ))
        })
}

/// A cancelled request says nothing about the server's health. Every other
/// failure is verified against the runtime's own status before the session is
/// stopped, so a bad query never tears down a healthy server.
fn should_verify_after(error: &SymbolError) -> bool {
    error.code != SymbolErrorCode::RequestCancelled
}

/// The trusted scope of one session: the project it is opted in under and the
/// workspace it actually executes in.
///
/// These are deliberately two different things. `project` is the user-owned
/// project root (R) that the operator's checkbox is keyed by. `served_root` is
/// the workspace the assignment routes execution into (M): R itself for an
/// ordinary Main session, the private checkout for an isolated Main session or
/// a worker. Serving R when the assignment says M would read the user's
/// original tree from a session that was deliberately isolated from it, and
/// gating on `preference(M)` would silently disable LSP for every isolated
/// session because M has no checkbox.
#[derive(Debug, Clone)]
struct SessionScope {
    /// Canonical project identity (R): opt-in key and coordinator project key.
    project: String,
    /// Workspace root actually served (M).
    served_root: String,
    /// Stored idle preference for the project.
    idle_minutes: u32,
}

/// Resolve one session's trusted scope, enforcing the operator opt-in.
///
/// Every value comes from backend-owned state: the durable assignment for the
/// project identity and the execution resolver for the served root. No tool
/// argument, model input, or guessed fallback participates.
fn resolve_session_scope(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Result<SessionScope, SymbolError> {
    let status = crate::workspace_assignment::workspace_status_for_session(paths, session_id)
        .map_err(|error| internal(format!("read session workspace status: {error:?}")))?;
    // R comes from the durable base assignment, so it survives a takeover that
    // routes execution elsewhere.
    let Some(project_root) = status.project_root.filter(|root| !root.is_empty()) else {
        return Err(denied("session has no project bound"));
    };
    let preference = crate::project_lsp::preference(paths, &project_root)
        .map_err(|error| denied(format!("project LSP preference: {error}")))?;
    if !preference.enabled {
        return Err(denied("project LSP is not enabled for this project"));
    }
    // M comes from the execution resolver, which honors the selected scope for
    // private Main sessions, workers and takeover custody.
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| {
            denied(format!(
                "session has no executable workspace assignment: {error:?}"
            ))
        })?;
    if assignment.effective_root.is_empty() {
        return Err(denied("session has no executable workspace assignment"));
    }
    Ok(SessionScope {
        project: preference.root,
        served_root: assignment.effective_root,
        idle_minutes: preference.idle_minutes,
    })
}

/// The trusted workspace root a session's semantic requests are served from.
///
/// Narrow accessor for callers that need only the served root (M) — for
/// example the tool path, which must bind a launch context to the workspace the
/// server will actually serve rather than re-deriving it from the persisted
/// project root.
///
/// It deliberately returns only the root string. The project identity (R), the
/// idle preference and the scope struct itself stay private, so a caller cannot
/// reconstruct execution authority from this call. The opt-in gate still
/// applies: an unopted project is refused here exactly as it is for a request.
pub(crate) fn trusted_served_root(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Result<String, SymbolError> {
    resolve_session_scope(paths, session_id).map(|scope| scope.served_root)
}

/// The same resolution without the opt-in gate, for revocation checks.
///
/// Returns `None` when the session has no project association or no currently
/// executable workspace, which callers treat as revoked authority.
fn current_session_scope(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Option<(String, String)> {
    let status = crate::workspace_assignment::workspace_status_for_session(paths, session_id).ok()?;
    let project_root = status.project_root.filter(|root| !root.is_empty())?;
    let preference = crate::project_lsp::preference(paths, &project_root).ok()?;
    let assignment =
        crate::workspace_assignment::resolve_execution_assignment(paths, session_id).ok()?;
    if assignment.effective_root.is_empty() {
        return None;
    }
    Some((preference.root, assignment.effective_root))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceStamp {
    workspace: crate::workspace_assignment::WorkspaceRef,
    revision: u64,
}

fn source_stamp(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    expected_root: &str,
) -> Result<SourceStamp, SymbolError> {
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| denied(format!("source assignment unavailable: {error:?}")))?;
    if crate::path_safety::normalize(&assignment.effective_root)
        != crate::path_safety::normalize(expected_root)
    {
        return Err(denied("source assignment changed during semantic work"));
    }
    let revision = crate::workspace_assignment::workspace_source_mutation_revision(paths, &assignment.workspace)
        .map_err(|error| denied(format!("source revision unavailable: {error:?}")))?;
    Ok(SourceStamp { workspace: assignment.workspace, revision })
}

/// Identity of one owned runtime: the session whose launch authority created
/// it, the workspace root it actually serves, and the one language it holds.
///
/// `root` is the **served** workspace (M), not the user's project root (R).
/// For an ordinary Main session the two are the same; for an isolated Main
/// session or a worker, M is the private checkout and R is only the opt-in
/// identity carried separately on [`LanguageRuntime::project`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RuntimeKey {
    root: String,
    session_id: String,
    language: LanguageKey,
}

/// Coordinator-facing state of one runtime, guarded by the runtime's gate.
struct RuntimeSlot {
    /// Whether `symbols` currently holds a live session for this language.
    active: bool,
    /// The coordinator token this runtime activated with, if it was the one
    /// that woke the session. The authoritative generation lives in
    /// `ProjectLspService::coordinator`.
    ready_token: Option<SessionToken>,
}

/// One language server for one session's project.
struct LanguageRuntime {
    key: RuntimeKey,
    /// Canonical user-owned project root (R): the operator's opt-in identity
    /// and the coordinator's project key. Kept separate from `key.root`, which
    /// is the workspace actually served, so an isolated session is enabled by
    /// its project while its server only ever sees the private checkout.
    project: String,
    /// One-shot trusted launch proof for the request currently activating this
    /// runtime, shared with the supervisor. Staged immediately before
    /// activation and cleared when the request ends, so a warm request never
    /// leaves a grant behind for a later unbrokered restart.
    launch: Arc<Mutex<Option<crate::tools::SemanticLaunchAuthority>>>,
    /// Serializes requests for this runtime so exactly one proof is staged at a
    /// time. The library already serializes per session; this keeps the staging
    /// window unambiguous.
    request_gate: AsyncMutex<()>,
    /// Last durable Code Dweller source revision synchronized into this runtime.
    source_stamp: Mutex<Option<SourceStamp>>,
    broker: Arc<MutationBroker>,
    symbols: ProjectSymbols,
    /// Serializes activation and retirement for this one runtime. It is never
    /// held while the runtime map is locked, so languages and sessions never
    /// wait on each other.
    slot: AsyncMutex<RuntimeSlot>,
}

fn synchronize_source_stamp(runtime: &LanguageRuntime, current: &SourceStamp) -> Result<(), SymbolError> {
    let mut previous = runtime.source_stamp.lock()
        .map_err(|_| internal("LSP source revision state poisoned"))?;
    if previous.as_ref() != Some(current) {
        // A durable revision says that source changed, but not which files.
        // Publish incomplete coverage so Flint discards stale documents/caches
        // instead of inventing file-level mutation evidence.
        runtime.broker.publish(
            flint_core::MutationSourceClass::External,
            "code-dweller-source-revision-",
            vec![flint_core::MutationPath {
                path: PathBuf::new(),
                kind: flint_core::MutationKind::CoverageLost,
                before: None,
                after: None,
                renamed_from: None,
            }],
            None,
            false,
        );
        *previous = Some(current.clone());
    }
    Ok(())
}

/// Clears any staged launch proof when the request ends.
///
/// A warm request never spawns, so the supervisor never takes the proof. This
/// guard is what stops it from surviving into a later restart, where it would
/// authorize a process no current decision covers.
struct StagedLaunch {
    cell: Arc<Mutex<Option<crate::tools::SemanticLaunchAuthority>>>,
}

impl Drop for StagedLaunch {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.cell.lock() {
            if let Some(launch) = slot.take() {
                let _ = crate::flint_lsp_host::daemon::DaemonLaunchGrant::revoke(
                    launch.session_id(), launch.authority(),
                );
            }
        }
    }
}

/// Whether this runtime currently holds a live server.
///
/// A busy gate is reported live: the runtime is mid-activation or
/// mid-retirement, so it is not safe to assume it is idle.
fn runtime_holds_server(runtime: &LanguageRuntime) -> bool {
    match runtime.slot.try_lock() {
        Ok(slot) => slot.active,
        Err(_) => true,
    }
}

/// The lifecycle is keyed by the opted-in project, not the session checkout.
fn runtime_coordinator_key(runtime: &LanguageRuntime) -> (String, Language) {
    (runtime.project.clone(), lifecycle_language(runtime.key.language))
}

/// Backend-held route for one prepared rename plan. It binds the plan to the
/// session, project, served root, runtime epoch, and Code Dweller source
/// revision until the automatic write mediation consumes it.
#[derive(Debug)]
struct RenameRoute {
    session_id: String,
    project: String,
    root: String,
    language: LanguageKey,
    plan_id: String,
    plan_hash: String,
    mutation_epoch: u64,
    source_stamp: SourceStamp,
    recorded: Instant,
}

/// Exclusive hold on one prepared rename for the whole validate/export/commit
/// window. It prevents component replacement and lifecycle retirement while
/// the backend is waiting for ordinary write permission or committing bytes.
pub(crate) struct RenameOperationGuard {
    _components: OwnedRwLockReadGuard<()>,
    _lease: OperationLease,
    runtime: Arc<LanguageRuntime>,
    route: RenameRoute,
}

impl RenameOperationGuard {
    pub(crate) fn plan_id(&self) -> &str { &self.route.plan_id }
    pub(crate) fn plan_hash(&self) -> &str { &self.route.plan_hash }
    pub(crate) fn served_root(&self) -> &str { &self.route.root }
    pub(crate) fn mutation_epoch(&self) -> u64 { self.route.mutation_epoch }

    /// Feed the verified physical commit back into the live semantic session.
    /// The caller holds the exclusive source mutation lease until publication.
    pub(crate) fn publish_commit(&self, transaction_id: &str, files: &[PathBuf]) {
        self.runtime.broker.publish(
            flint_core::MutationSourceClass::SemanticRename,
            &format!("rename-{}-", self.route.plan_id),
            flint_symbols::mutation::command_mutation_paths(
                &self.runtime.broker.identity().canonical_root, files,
            ),
            Some(transaction_id.to_owned()),
            true,
        );
    }

    /// Recheck the Code Dweller source revision after the physical mutation
    /// lease is acquired, so a concurrent mediated write cannot slip through.
    pub(crate) fn validate_source_stamp(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
    ) -> Result<(), SymbolError> {
        if source_stamp(paths, &self.route.session_id, &self.route.root)? != self.route.source_stamp {
            return Err(denied("prepared rename plan is stale: Code Dweller source revision changed"));
        }
        Ok(())
    }

    /// Export the exact retained runtime transaction and recheck its epoch.
    pub(crate) async fn export(
        &self,
    ) -> Result<flint_symbols::rename::PreparedRenameExport, SymbolError> {
        let export = self
            .runtime
            .symbols
            .export_prepared_rename(&self.route.plan_id, &self.route.plan_hash)
            .await?;
        if export.transaction.expected_epoch != self.route.mutation_epoch {
            return Err(denied("prepared rename plan is stale: the workspace changed since it was prepared"));
        }
        Ok(export)
    }
}

/// Exclusive guard held by an install/repair/uninstall flow.
///
/// While it is alive no semantic request can start, and no request already
/// running can still be inside a server call, because every request holds the
/// shared side of the same lock for its whole duration.
pub(crate) struct ComponentMaintenanceGuard {
    _guard: OwnedRwLockWriteGuard<()>,
}

impl ComponentMaintenanceGuard {
    fn into_read(self) -> OwnedRwLockReadGuard<()> {
        self._guard.downgrade()
    }
}

/// Backend-owned service. Cloneable; clones share coordinator and runtimes.
#[derive(Clone)]
pub(crate) struct ProjectLspService {
    lifecycle: ProjectLspLifecycle,
    component_state_root: PathBuf,
    pub(crate) setup: crate::project_lsp_setup::SetupRegistry,
    runtimes: Arc<AsyncMutex<BTreeMap<RuntimeKey, Arc<LanguageRuntime>>>>,
    /// The coordinator generation currently believed live, per
    /// `(canonical root, language)`. Shared by every session serving that pair.
    coordinator: Arc<AsyncMutex<BTreeMap<(String, Language), SessionToken>>>,
    /// One build gate per runtime key, so two concurrent first requests cannot
    /// open the same per-runtime state directory twice.
    build_gates: Arc<AsyncMutex<BTreeMap<RuntimeKey, Arc<AsyncMutex<()>>>>>,
    /// Shared read lease for semantic work, exclusive for component
    /// maintenance.
    components: Arc<RwLock<()>>,
    /// Prepared rename routes, bounded and keyed by plan id.
    rename_routes: Arc<AsyncMutex<BTreeMap<String, RenameRoute>>>,
    /// Admission. Set before teardown; no new work may start afterwards.
    closed: Arc<AtomicBool>,
}

impl ProjectLspService {
    /// `component_state_root` is backend configuration: the directory the
    /// installer fills with verified components and their published active
    /// catalog. Per-runtime state
    /// activation records live in a separate `runtime/` subtree so one
    /// language's activation record can never describe another language's
    /// server.
    pub(crate) fn new(component_state_root: PathBuf) -> Self {
        Self {
            lifecycle: ProjectLspLifecycle::with_system_clock(),
            component_state_root,
            setup: crate::project_lsp_setup::SetupRegistry::default(),
            runtimes: Arc::new(AsyncMutex::new(BTreeMap::new())),
            coordinator: Arc::new(AsyncMutex::new(BTreeMap::new())),
            build_gates: Arc::new(AsyncMutex::new(BTreeMap::new())),
            components: Arc::new(RwLock::new(())),
            rename_routes: Arc::new(AsyncMutex::new(BTreeMap::new())),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Refuse new work once teardown has begun.
    fn ensure_open(&self) -> Result<(), SymbolError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(denied("project LSP service is shutting down"));
        }
        Ok(())
    }

    /// Execute one semantic request for a session, using the trusted launch
    /// context the caller already obtained from the permission pipeline.
    ///
    /// `launch` is owned and non-`Clone`: it is staged into this runtime's
    /// launch cell immediately before activation and consumed exactly once by
    /// the supervisor. A warm request stages it too, and any proof the
    /// supervisor did not take is cleared when the request ends, so a grant can
    /// never be reused for a later restart.
    ///
    /// Everything else comes from backend state: the project identity and
    /// served workspace from the session's assignment, the operator preference
    /// as the enable gate, and the coordinator for wake/idle decisions. Tool
    /// arguments cannot name a root, policy, or apply flag.
    pub(crate) async fn run_semantic_request_with_authority(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        name: &str,
        arguments: Value,
        cancellation: SymbolCancellation,
        launch: crate::tools::SemanticLaunchAuthority,
    ) -> Result<Value, SymbolError> {
        self.ensure_open()?;
        let mut components = self.components.clone().read_owned().await;
        // Admission may have closed while this waited for the component lease.
        self.ensure_open()?;
        // Decode first: garbage input must not touch policy or lifecycle state.
        let mut request = project_lsp_tools::decode(name, arguments)?;
        // Trusted scope: the project the operator opted in (R) and the
        // workspace this session actually executes in (M).
        let scope = resolve_session_scope(paths, session_id)?;
        // The proof must describe this session and this served workspace. A
        // context minted for another session or another tree is refused rather
        // than re-targeted.
        if launch.session_id() != session_id {
            return Err(denied("launch context belongs to a different session"));
        }
        if crate::path_safety::normalize(launch.root())
            != crate::path_safety::normalize(&scope.served_root)
        {
            return Err(denied(
                "launch context is for a different project workspace",
            ));
        }
        // The read boundary for the symbol plane: current assignment and read
        // scope for the served workspace, re-resolved per request.
        authorize_request_reads(paths, session_id, &scope.served_root, &request)?;
        relativize_request(&mut request, &scope.served_root)?;
        let language = tokio::select! {
            _ = cancellation.cancelled() => return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "language detection cancelled")),
            result = request_language_for_project(paths, session_id, &scope.served_root, &request) => result?,
        };
        // Managed code intelligence is the default. An existing system server
        // is only an Automatic fallback when the managed copy cannot be used;
        // a custom catalog must never trigger installation of the *default*
        // managed version instead of the explicitly selected version.
        let source_mode = flint_supply::symbol_supply::language_source_mode(
            &self.component_state_root, language,
        ).map_err(component_setup_error)?;
        let auto_source = matches!(source_mode, flint_supply::symbol_supply::LanguageSourceMode::Auto);
        let custom_source = matches!(source_mode, flint_supply::symbol_supply::LanguageSourceMode::Custom { .. });
        let explicit_source = matches!(source_mode, flint_supply::symbol_supply::LanguageSourceMode::Explicit { .. });
        let system_server_available = if matches!(language, LanguageKey::Rust | LanguageKey::Go) {
            let canonical_root = std::fs::canonicalize(&scope.served_root)
                .map_err(|error| internal(format!("resolve project for installed server discovery: {error}")))?;
            let identity = flint_core::CanonicalProjectIdentity {
                schema_version: 1,
                project_id: sha256_label(&scope.served_root),
                canonical_root,
            };
            flint_supply::symbol_supply::system_server_status_for_state(
                &self.component_state_root, &identity, language,
            ).map_err(component_setup_error)?.is_some()
        } else {
            false
        };
        if launch.has_broker()
            && !custom_source
            && !explicit_source
            && !(auto_source && system_server_available)
            && !crate::project_lsp_components::missing_required(&self.component_state_root, language)
                .map_err(internal)?.is_empty()
        {
            drop(components);
            crate::tools::authorize_semantic_download(paths, &launch, language)
                .await.map_err(denied)?;
            if cancellation.is_cancelled() {
                return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "code intelligence setup cancelled"));
            }
            let maintenance = tokio::select! {
                _ = cancellation.cancelled() => return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "code intelligence setup cancelled")),
                guard = self.begin_component_maintenance() => guard,
            };
            self.ensure_open()?;
            let current = resolve_session_scope(paths, session_id)?;
            if current.project != scope.project
                || crate::path_safety::normalize(&current.served_root) != crate::path_safety::normalize(&scope.served_root)
            {
                return Err(denied("session authority changed during code intelligence setup"));
            }
            authorize_request_reads(paths, session_id, &scope.served_root, &request)?;
            if flint_supply::symbol_supply::language_source_mode(&self.component_state_root, language)
                .map_err(component_setup_error)? != source_mode
            {
                return Err(denied("language-server source changed during component permission wait"));
            }
            let live = self.active_languages().await;
            let provision = tokio::select! {
                _ = cancellation.cancelled() => return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "code intelligence setup cancelled")),
                result = crate::project_lsp_components::provision_required(&self.component_state_root, language, &live) => result,
            };
            if let Err(error) = provision {
                return Err(SymbolError::new(SymbolErrorCode::ComponentInstallFailed,
                    format!("Could not set up code intelligence for {language:?}. Retry or open MCC Integrations to manage language servers: {error}")));
            }
            components = maintenance.into_read();
            if cancellation.is_cancelled() {
                return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "code intelligence setup cancelled"));
            }
            self.ensure_open()?;
            let current = resolve_session_scope(paths, session_id)?;
            if current.project != scope.project
                || crate::path_safety::normalize(&current.served_root) != crate::path_safety::normalize(&scope.served_root)
            {
                return Err(denied("session authority changed during code intelligence setup"));
            }
            authorize_request_reads(paths, session_id, &scope.served_root, &request)?;
        }
        let _components = components;
        self.lifecycle
            .set_project_policy(&scope.project, true, scope.idle_minutes)
            .map_err(lifecycle_error)?;
        let start = self
            .lifecycle
            .begin_operation(&scope.project, lifecycle_language(language))
            .map_err(lifecycle_error)?;
        let crate::project_lsp_lifecycle::OperationStart { lease, wake } = start;

        let outcome = self
            .serve_with_authority(
                paths,
                session_id,
                &scope.project,
                &scope.served_root,
                language,
                wake,
                request,
                cancellation,
                Some(launch),
            )
            .await;
        drop(lease);
        self.consume_tick_actions().await;
        outcome
    }

    /// Test-only entry point that runs the **real** request path with no staged
    /// launch proof.
    ///
    /// Production callers must use
    /// [`Self::run_semantic_request_with_authority`]. This helper exists so
    /// tests can exercise everything up to and including activation without
    /// pretending to authorize a process: the supervisor refuses at spawn
    /// because the launch cell is empty, which is exactly the fail-closed
    /// behaviour production relies on when no decision covers a launch.
    ///
    /// That makes it meaningful for gates that fire *before* a spawn — opt-in,
    /// assignment, read scope, decoding, and component resolution (which runs
    /// in `session_config` before any process exists). It cannot stand in for a
    /// real launch.
    #[cfg(test)]
    pub(crate) async fn run_semantic_request(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        name: &str,
        arguments: Value,
        cancellation: SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.ensure_open()?;
        let _components = self.components.clone().read_owned().await;
        self.ensure_open()?;
        let mut request = project_lsp_tools::decode(name, arguments)?;
        let scope = resolve_session_scope(paths, session_id)?;
        authorize_request_reads(paths, session_id, &scope.served_root, &request)?;
        relativize_request(&mut request, &scope.served_root)?;
        let language = request_language_for_project(paths, session_id, &scope.served_root, &request).await?;
        self.lifecycle
            .set_project_policy(&scope.project, true, scope.idle_minutes)
            .map_err(lifecycle_error)?;
        let start = self
            .lifecycle
            .begin_operation(&scope.project, lifecycle_language(language))
            .map_err(lifecycle_error)?;
        let crate::project_lsp_lifecycle::OperationStart { lease, wake } = start;
        let outcome = self
            .serve_with_authority(
                paths,
                session_id,
                &scope.project,
                &scope.served_root,
                language,
                wake,
                request,
                cancellation,
                None,
            )
            .await;
        drop(lease);
        self.consume_tick_actions().await;
        outcome
    }

    /// Reconcile owned runtimes with current trusted state and perform every
    /// shutdown the coordinator reports.
    ///
    /// This is the entry point for the application's periodic timer and for an
    /// operator preference change. It never installs components, never starts
    /// a server, and never enables a project.
    ///
    /// Two different things can make a runtime unauthorized, and they are
    /// handled differently on purpose:
    ///
    /// * **Revoked authority** — the session is gone, rebound to another
    ///   workspace, or its read scope no longer covers the served root. The
    ///   server can no longer legitimately serve anything, so it is retired
    ///   immediately.
    /// * **Disabled project** — the operator unchecked the project. That is
    ///   not a revocation of the running request's authority, so retirement
    ///   goes through the coordinator, which refuses to report a shutdown for
    ///   a session with an in-flight operation. An active request therefore
    ///   finishes before its server is retired.
    pub(crate) async fn maintenance(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
    ) -> Result<(), SymbolError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        // Idle expiry and deferred retirements that became due outside a
        // coordinator call.
        let mut actions = self.lifecycle.tick().map_err(lifecycle_error)?;

        let owned: Vec<Arc<LanguageRuntime>> =
            self.runtimes.lock().await.values().cloned().collect();

        // 1. Revoked authority: retire now.
        let mut revoked: BTreeSet<RuntimeKey> = BTreeSet::new();
        for runtime in &owned {
            if self.session_revoked(paths, runtime).await {
                revoked.insert(runtime.key.clone());
                let _ = self.retire(runtime).await;
            }
        }

        // 2. Disabled projects. A live server is retired only through the
        //    coordinator, which defers while an operation is in flight. A
        //    runtime that holds no server cannot be serving anything, so it is
        //    dropped directly instead of waiting for a token that will never
        //    arrive.
        //
        //    The opt-in is keyed by the project identity (R), never by the
        //    served checkout (M): an isolated session's private workspace has
        //    no checkbox of its own.
        let mut projects: BTreeMap<String, u32> = BTreeMap::new();
        for runtime in &owned {
            let idle = crate::project_lsp::preference(paths, &runtime.project)
                .map(|preference| preference.idle_minutes)
                .unwrap_or(crate::project_lsp_lifecycle::DEFAULT_IDLE_MINUTES);
            projects.insert(runtime.project.clone(), idle);
        }
        for (project, idle) in projects {
            let enabled = crate::project_lsp::preference(paths, &project)
                .map(|preference| preference.enabled)
                .unwrap_or(false);
            if enabled {
                continue;
            }
            if let Ok(tokens) = self.lifecycle.set_project_policy(&project, false, idle) {
                actions.extend(tokens);
            }
            for runtime in owned
                .iter()
                .filter(|runtime| runtime.project == project && !revoked.contains(&runtime.key))
            {
                // A runtime can have no server yet while an admitted request is
                // still building or waiting to activate it. Disabling must not
                // remove it until the coordinator's in-flight lease finishes.
                let inflight = self.lifecycle.session(
                    &runtime.project, lifecycle_language(runtime.key.language),
                ).is_some_and(|session| session.inflight > 0);
                if !inflight && !runtime_holds_server(runtime) {
                    let _ = self.retire(runtime).await;
                }
            }
        }

        // 3. Perform exactly the shutdowns the coordinator permitted.
        for token in actions {
            self.perform_shutdown(token).await;
        }
        self.prune_inactive().await;
        Ok(())
    }

    /// Retire every runtime owned by one session.
    ///
    /// Used when a session is closed. Other sessions sharing the same project
    /// keep their own runtimes and their own launch authority.
    pub(crate) async fn close_session(&self, session_id: &str) -> Result<(), SymbolError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let owned: Vec<Arc<LanguageRuntime>> = self
            .runtimes
            .lock()
            .await
            .values()
            .filter(|runtime| runtime.key.session_id == session_id)
            .cloned()
            .collect();
        let mut first_error = None;
        for runtime in owned {
            if let Err(error) = self.retire(&runtime).await {
                first_error.get_or_insert(error);
            }
        }
        self.rename_routes
            .lock()
            .await
            .retain(|_, route| route.session_id != session_id);
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Stop every owned server for a language after an operator changes its
    /// executable source. The caller must hold the exclusive component guard
    /// so an admitted semantic request cannot outlive the source transition.
    pub(crate) async fn retire_language_for_source_change(
        &self,
        language: LanguageKey,
    ) -> Result<(), SymbolError> {
        let owned: Vec<Arc<LanguageRuntime>> = self.runtimes.lock().await
            .values()
            .filter(|runtime| runtime.key.language == language)
            .cloned()
            .collect();
        let mut first_error = None;
        for runtime in owned {
            if let Err(error) = self.retire(&runtime).await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Retire every owned runtime and close every project the coordinator
    /// tracks. Used on application exit.
    ///
    /// Admission closes first, so no request can start a server while teardown
    /// runs. This deliberately does not wait for the component lease: exit
    /// cleanup is bounded by the caller's timeout, and a request that is
    /// already inside a server call is being torn down by definition.
    pub(crate) async fn shutdown(&self) -> Result<(), SymbolError> {
        self.closed.store(true, Ordering::Release);
        let owned: Vec<Arc<LanguageRuntime>> =
            self.runtimes.lock().await.values().cloned().collect();
        let roots: BTreeSet<String> = owned.iter().map(|runtime| runtime.project.clone()).collect();
        let mut tokens = Vec::new();
        for root in &roots {
            if let Ok(retired) = self.lifecycle.close_project(root) {
                tokens.extend(retired);
            }
        }
        let mut first_error = None;
        for runtime in owned {
            if let Err(error) = self.retire(&runtime).await {
                first_error.get_or_insert(error);
            }
        }
        // Acknowledge any token whose runtime this service did not own, so no
        // coordinator session is left waiting for a stop that cannot arrive.
        for token in tokens {
            let _ = self.lifecycle.session_stopped(&token);
        }
        self.runtimes.lock().await.clear();
        self.coordinator.lock().await.clear();
        self.rename_routes.lock().await.clear();
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Take the exclusive component-maintenance guard.
    ///
    /// An install, repair or uninstall flow holds this for the whole
    /// replacement. It waits for in-flight semantic requests to finish and
    /// blocks new ones from starting, so component bytes are never replaced
    /// underneath a live server call.
    pub(crate) async fn begin_component_maintenance(&self) -> ComponentMaintenanceGuard {
        ComponentMaintenanceGuard {
            _guard: self.components.clone().write_owned().await,
        }
    }

    /// Begin one automatic rename operation. The guard rechecks current
    /// assignment, opt-in, source freshness, and the live runtime before the
    /// caller can export or mutate the retained plan.
    pub(crate) async fn begin_rename_operation(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        plan_id: &str,
        plan_hash: &str,
    ) -> Result<RenameOperationGuard, SymbolError> {
        self.ensure_open()?;
        let components = self.components.clone().read_owned().await;
        self.ensure_open()?;
        let route = self
            .validated_rename_route(paths, session_id, plan_id, plan_hash)
            .await?;
        let start = self
            .lifecycle
            .begin_operation(&route.project, lifecycle_language(route.language))
            .map_err(lifecycle_error)?;
        let crate::project_lsp_lifecycle::OperationStart { lease, wake } = start;
        if let Some(token) = wake {
            let _ = self.lifecycle.session_stopped(&token);
            return Err(denied("prepared rename plan runtime is no longer live"));
        }
        let runtime = self
            .runtimes
            .lock()
            .await
            .get(&RuntimeKey {
                root: route.root.clone(),
                session_id: session_id.to_owned(),
                language: route.language,
            })
            .cloned()
            .ok_or_else(|| denied("prepared rename plan runtime is no longer live"))?;
        let serving = match runtime.slot.try_lock() {
            Ok(slot) => slot.active,
            Err(_) => false,
        };
        if !serving {
            return Err(denied("prepared rename plan runtime is no longer live"));
        }
        Ok(RenameOperationGuard {
            _components: components,
            _lease: lease,
            runtime,
            route,
        })
    }

    /// Forget one automatic plan after its one tool execution ends. There is
    /// no operator-facing token or replay route.
    pub(crate) async fn discard_prepared_rename(&self, plan_id: &str) -> bool {
        self.rename_routes.lock().await.remove(plan_id).is_some()
    }

    async fn validated_rename_route(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        plan_id: &str,
        plan_hash: &str,
    ) -> Result<RenameRoute, SymbolError> {
        let route = {
            let routes = self.rename_routes.lock().await;
            let route = routes
                .get(plan_id)
                .ok_or_else(|| denied("prepared rename plan is unknown or was already consumed"))?;
            if route.session_id != session_id {
                return Err(denied("prepared rename plan belongs to a different session"));
            }
            if route.plan_hash != plan_hash {
                return Err(denied("prepared rename plan hash does not match"));
            }
            RenameRoute {
                session_id: route.session_id.clone(),
                project: route.project.clone(),
                root: route.root.clone(),
                language: route.language,
                plan_id: route.plan_id.clone(),
                plan_hash: route.plan_hash.clone(),
                mutation_epoch: route.mutation_epoch,
                source_stamp: route.source_stamp.clone(),
                recorded: route.recorded,
            }
        };
        if !crate::sessions::session_exists(paths, session_id) {
            return Err(denied("prepared rename plan session no longer exists"));
        }
        let scope = resolve_session_scope(paths, session_id)?;
        if scope.project != route.project {
            return Err(denied("prepared rename plan was prepared for a different project"));
        }
        if scope.served_root != route.root {
            return Err(denied("prepared rename plan was prepared for a different workspace"));
        }
        authorize_read(paths, session_id, Path::new(&route.root))?;
        if source_stamp(paths, session_id, &route.root)? != route.source_stamp {
            return Err(denied("prepared rename plan is stale: Code Dweller source revision changed"));
        }
        let runtime = self
            .runtimes
            .lock()
            .await
            .get(&RuntimeKey {
                root: route.root.clone(),
                session_id: session_id.to_owned(),
                language: route.language,
            })
            .cloned()
            .ok_or_else(|| denied("prepared rename plan runtime is no longer live"))?;
        let serving = match runtime.slot.try_lock() {
            Ok(slot) => slot.active,
            Err(_) => false,
        };
        if !serving {
            return Err(denied("prepared rename plan runtime is no longer live"));
        }
        let status = runtime.symbols.status().await.map_err(|error| {
            internal(format!("read symbol runtime status: {}", error.message))
        })?;
        if !status.enabled {
            return Err(denied("prepared rename plan runtime is no longer live"));
        }
        if status.mutation_epoch != route.mutation_epoch {
            return Err(denied("prepared rename plan is stale: the workspace changed since it was prepared"));
        }
        Ok(route)
    }

    /// Whether any owned runtime currently holds a live server for this
    /// project and language.
    ///
    /// `root` may be either the project identity (R) or a served workspace
    /// root (M); both match, so an installer can ask about the project the
    /// operator sees without knowing which checkout a session was assigned.
    ///
    /// Test the same active-server condition that a component replacement
    /// would need to respect. A runtime whose gate is busy is reported
    /// active: it is mid-activation or mid-retirement, so it is not safe to
    /// assume it is idle.
    #[cfg(test)]
    pub(crate) async fn is_language_active(&self, root: &str, language: LanguageKey) -> bool {
        let runtimes = self.runtimes.lock().await;
        for runtime in runtimes.values() {
            if runtime.key.language != language {
                continue;
            }
            if runtime.key.root != root && runtime.project != root {
                continue;
            }
            match runtime.slot.try_lock() {
                Ok(slot) => {
                    if slot.active {
                        return true;
                    }
                }
                Err(_) => return true,
            }
        }
        false
    }

    /// Every `(project, language)` pair that currently holds a live server.
    ///
    /// The identity reported is the project (R), not the per-session checkout,
    /// so two sessions serving one project report one pair.
    pub(crate) async fn active_languages(&self) -> Vec<(String, LanguageKey)> {
        let runtimes = self.runtimes.lock().await;
        let mut active = Vec::new();
        for runtime in runtimes.values() {
            let live = match runtime.slot.try_lock() {
                Ok(slot) => slot.active,
                Err(_) => true,
            };
            if live {
                active.push((runtime.project.clone(), runtime.key.language));
            }
        }
        active.sort();
        active.dedup();
        active
    }

    async fn serve_with_authority(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        project: &str,
        served_root: &str,
        language: LanguageKey,
        wake: Option<SessionToken>,
        request: SemanticRequest,
        cancellation: SymbolCancellation,
        launch: Option<crate::tools::SemanticLaunchAuthority>,
    ) -> Result<Value, SymbolError> {
        let runtime = match self
            .runtime_for_scoped(paths, session_id, project, served_root, language)
            .await
        {
            Ok(runtime) => runtime,
            Err(error) => {
                // A wake that never produced a server must not leave the
                // coordinator stuck in `Starting`.
                if let Some(token) = &wake {
                    let _ = self.lifecycle.session_stopped(token);
                }
                return Err(error);
            }
        };
        // One request at a time per runtime, so exactly one proof is staged.
        let _gate = runtime.request_gate.lock().await;
        // Stage the proof, then arm the guard that clears it. The supervisor
        // takes it at most once, during activation; anything it did not take is
        // dropped when this request ends. A caller with no proof (the test-only
        // path) stages nothing, so the supervisor refuses at spawn.
        let _staged = match launch {
            Some(launch) => {
                let mut slot = runtime
                    .launch
                    .lock()
                    .map_err(|_| internal("LSP launch context state poisoned"))?;
                *slot = Some(launch);
                Some(StagedLaunch {
                    cell: runtime.launch.clone(),
                })
            }
            None => None,
        };
        self.ensure_active(paths, &runtime, wake.as_ref(), &cancellation).await?;
        // Serialize each actual semantic read with Code Dweller source writes.
        // Do not hold this lease during server startup: that lane needs its own
        // short exclusive launch lease and an interactive approval may wait.
        let domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(paths, session_id)
            .map_err(|error| denied(format!("resolve workspace read domain: {error}")))?
            .ok_or_else(|| denied("session has no workspace read domain"))?;
        let cancel_for_wait = cancellation.clone();
        let check: crate::agent_subprocess::CancelCheck = Arc::new(move || cancel_for_wait.is_cancelled());
        let _read_lease = tokio::task::spawn_blocking(move || {
            crate::worker_workspace::acquire_workspace_read_lease_for_domain_with_cancel(&domain, Some(check))
        }).await.map_err(|error| denied(format!("workspace read wait failed: {error}")))?
            .map_err(|error| denied(format!("workspace read lease refused: {error}")))?;
        let scope = resolve_session_scope(paths, session_id)?;
        if scope.project != project || crate::path_safety::normalize(&scope.served_root) != crate::path_safety::normalize(served_root) {
            return Err(denied("session authority changed while waiting for semantic read"));
        }
        authorize_request_reads(paths, session_id, served_root, &request)?;
        let current_stamp = source_stamp(paths, session_id, served_root)?;
        synchronize_source_stamp(&runtime, &current_stamp)?;
        let is_rename = matches!(&request, SemanticRequest::Rename(_));
        let result = request.execute(&runtime.symbols, cancellation).await;
        match &result {
            Ok(value) if is_rename => {
                self.record_rename_route(
                    session_id,
                    project,
                    served_root,
                    language,
                    &current_stamp,
                    value,
                )
                .await;
            }
            Err(error) if error.code == SymbolErrorCode::ServerCrashed => {
                let _ = self.retire(&runtime).await;
            }
            Err(error) if should_verify_after(error) => {
                self.report_if_unhealthy(&runtime).await;
            }
            _ => {}
        }
        result
    }

    async fn record_rename_route(
        &self,
        session_id: &str,
        project: &str,
        served_root: &str,
        language: LanguageKey,
        source_stamp: &SourceStamp,
        plan: &Value,
    ) {
        let Some(plan_id) = plan.get("planId").and_then(Value::as_str) else { return; };
        let Some(plan_hash) = plan.get("planHash").and_then(Value::as_str) else { return; };
        let Some(mutation_epoch) = plan.get("mutationEpoch").and_then(Value::as_u64) else { return; };
        let route = RenameRoute {
            session_id: session_id.to_owned(),
            project: project.to_owned(),
            root: served_root.to_owned(),
            language,
            plan_id: plan_id.to_owned(),
            plan_hash: plan_hash.to_owned(),
            mutation_epoch,
            source_stamp: source_stamp.clone(),
            recorded: Instant::now(),
        };
        let mut routes = self.rename_routes.lock().await;
        routes.insert(plan_id.to_owned(), route);
        while routes.len() > MAX_RENAME_ROUTES {
            let oldest = routes
                .iter()
                .min_by_key(|(_, route)| route.recorded)
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => { routes.remove(&id); }
                None => break,
            }
        }
    }

    /// The runtime for one `(session, served root, language)`, built on first
    /// use.
    ///
    /// Building a semantic project never starts a language server, so a
    /// runtime that loses a race is dropped without leaving a process behind.
    /// First builds are serialized per key: two concurrent first requests must
    /// not both open the same per-runtime state directory.
    async fn runtime_for_scoped(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        project: &str,
        served_root: &str,
        language: LanguageKey,
    ) -> Result<Arc<LanguageRuntime>, SymbolError> {
        self.ensure_open()?;
        let key = RuntimeKey {
            root: served_root.to_owned(),
            session_id: session_id.to_owned(),
            language,
        };
        if let Some(runtime) = self.runtimes.lock().await.get(&key).cloned() {
            return Ok(runtime);
        }
        let gate = {
            let mut gates = self.build_gates.lock().await;
            gates
                .entry(key.clone())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let _build = gate.lock().await;
        // Another request may have finished the build while this one waited.
        if let Some(runtime) = self.runtimes.lock().await.get(&key).cloned() {
            return Ok(runtime);
        }
        let built = match self
            .build_runtime(paths, session_id, project, served_root, &key)
            .await
        {
            Ok(built) => built,
            Err(error) => {
                self.build_gates.lock().await.remove(&key);
                return Err(error);
            }
        };
        let runtime = Arc::new(built);
        {
            let mut runtimes = self.runtimes.lock().await;
            if let Some(existing) = runtimes.get(&key) {
                return Ok(existing.clone());
            }
            if runtimes.len() >= MAX_OWNED_RUNTIMES {
                return Err(denied(format!(
                    "project LSP already owns {MAX_OWNED_RUNTIMES} language servers; close a session or wait for idle retirement"
                )));
            }
            runtimes.insert(key.clone(), runtime.clone());
        }
        self.build_gates.lock().await.remove(&key);
        Ok(runtime)
    }

    /// Make sure this runtime holds a live server for its language.
    ///
    /// A coordinator wake always means "start a fresh server for this token",
    /// even when the runtime still believes it is active: the coordinator's
    /// generation is the authority, and a restart is how a crashed or
    /// out-of-band-retired server is replaced.
    async fn ensure_active(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        runtime: &Arc<LanguageRuntime>,
        wake: Option<&SessionToken>,
        cancellation: &SymbolCancellation,
    ) -> Result<(), SymbolError> {
        self.ensure_open()?;
        let mut slot = runtime.slot.lock().await;
        if wake.is_some() || !slot.active {
            let mut activation_guard = None;
            // Resolve and authorize before activate(): Flint's process-spawn
            // timeout is only ten seconds and cannot safely contain an
            // interactive permission prompt. The same component lock covers
            // this resolution and the provider's later re-resolution.
            let staged = runtime.launch.lock()
                .map_err(|_| internal("LSP launch context state poisoned"))?.take();
            if let Some(mut launch) = staged {
                let approval: Result<(), SymbolError> = async {
                    let config = flint_supply::symbol_supply::resolve_session(
                        &self.component_state_root, None, runtime.broker.identity(), runtime.key.language,
                    ).await.map_err(component_setup_error)?;
                    let binding = crate::flint_lsp_host::daemon::DaemonLaunchBinding::from_verified_spec(
                        &runtime.broker.identity().canonical_root, &config.process,
                    )?;
                    crate::tools::authorize_semantic_server(
                        paths,
                        &mut launch,
                        &self.component_state_root,
                        &config,
                        &binding,
                        cancellation,
                    )
                        .await.map_err(denied)?;
                    if cancellation.is_cancelled() {
                        return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "semantic request cancelled during server approval"));
                    }
                    let gate = self.setup.effect_gate(&runtime.project).map_err(internal)?;
                    activation_guard = Some(tokio::select! {
                        _ = cancellation.cancelled() => return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "semantic request cancelled before server launch")),
                        guard = gate.lock_owned() => guard,
                    });
                    self.ensure_open()?;
                    let scope = resolve_session_scope(paths, &runtime.key.session_id)?;
                    if scope.project != runtime.project || crate::path_safety::normalize(&scope.served_root) != crate::path_safety::normalize(&runtime.key.root) {
                        return Err(denied("session authority changed during server approval"));
                    }
                    authorize_read(paths, &runtime.key.session_id, Path::new(&scope.served_root))?;
                    crate::flint_lsp_host::daemon::DaemonLaunchGrant::register(
                        launch.session_id(), launch.authority(), &binding,
                    )?;
                    match runtime.launch.lock() {
                        Ok(mut cell) => *cell = Some(launch),
                        Err(_) => {
                            let _ = crate::flint_lsp_host::daemon::DaemonLaunchGrant::revoke(
                                launch.session_id(), launch.authority(),
                            );
                            return Err(internal("LSP launch context state poisoned"));
                        }
                    }
                    Ok(())
                }.await;
                if let Err(error) = approval {
                    if let Some(token) = wake {
                        let _ = self.lifecycle.session_stopped(token);
                    }
                    return Err(error);
                }
            }
            if let Err(error) = runtime.symbols.activate(vec![runtime.key.language]).await {
                slot.active = false;
                slot.ready_token = None;
                if let Some(token) = wake {
                    let _ = self.lifecycle.session_stopped(token);
                }
                return Err(error);
            }
            drop(activation_guard);
            slot.active = true;
            slot.ready_token = wake.cloned();
            if let Some(token) = wake {
                self.coordinator.lock().await.insert(
                    runtime_coordinator_key(runtime),
                    token.clone(),
                );
            }
        }
        if let Some(token) = wake {
            if let Err(error) = self.lifecycle.session_ready(token) {
                // The generation moved on while this server was starting, so
                // the server belongs to nobody. Stop it rather than leaving an
                // orphan process behind.
                slot.active = false;
                slot.ready_token = None;
                let _ = runtime.symbols.deactivate().await;
                // Remove only our own generation. A newer one recorded while
                // this server started belongs to a replacement and must
                // survive.
                let key = runtime_coordinator_key(runtime);
                let mut coordinator = self.coordinator.lock().await;
                if coordinator
                    .get(&key)
                    .is_some_and(|current| current.generation() == token.generation())
                {
                    coordinator.remove(&key);
                }
                return Err(lifecycle_error(error));
            }
        }
        Ok(())
    }

    /// Verify a failed request against the runtime's own status and report the
    /// session stopped when the server is gone or unusable.
    ///
    /// The next request then wakes a fresh generation instead of retrying
    /// against a dead transport. A healthy server is left alone, so a bad
    /// query never costs a restart.
    async fn report_if_unhealthy(&self, runtime: &Arc<LanguageRuntime>) {
        let mut slot = runtime.slot.lock().await;
        if !slot.active {
            return;
        }
        let Ok(status) = runtime.symbols.status().await else {
            // Status itself failed; the state is not trusted enough to retire
            // on. The next request re-checks.
            return;
        };
        let healthy = status.enabled
            && status.languages.iter().any(|entry| {
                entry.language == runtime.key.language
                    && matches!(
                        entry.state,
                        LanguageSessionState::Starting
                            | LanguageSessionState::Initializing
                            | LanguageSessionState::Indexing
                            | LanguageSessionState::Ready
                            | LanguageSessionState::Degraded
                    )
            });
        if healthy {
            return;
        }
        slot.active = false;
        let own_token = slot.ready_token.take();
        drop(slot);
        // Release the shared generation only when no sibling session still
        // serves this project+language, exactly like `retire`. Reporting the
        // stop unconditionally would reset a healthy sibling's generation and
        // in-flight count, and a runtime that activated without a wake token
        // would otherwise never release the shared state at all.
        self.release_shared_generation_if_last(&runtime.key, &runtime.project, own_token)
            .await;
    }

    /// Release the shared coordinator generation for a project+language when
    /// no runtime other than `exclude` still serves it.
    ///
    /// This is the single place that reports a session stopped on behalf of a
    /// runtime that is going away, so `retire` and `report_if_unhealthy` cannot
    /// disagree about when the generation is over.
    ///
    /// The comparison is on the **project identity**, not the served root: two
    /// sessions of one project may serve different checkouts, and the
    /// coordinator tracks one session per project+language.
    async fn release_shared_generation_if_last(
        &self,
        exclude_key: &RuntimeKey,
        project: &str,
        own_token: Option<SessionToken>,
    ) {
        let remaining = self.runtimes.lock().await.values().any(|other| {
            other.key != *exclude_key
                && other.project == project
                && other.key.language == exclude_key.language
                && runtime_holds_server(other)
        });
        if remaining {
            // A sibling session still serves this project; its leases and the
            // shared generation stay untouched.
            return;
        }
        let key = (project.to_owned(), lifecycle_language(exclude_key.language));
        let shared = self.coordinator.lock().await.remove(&key);
        if let Some(token) = shared.or(own_token) {
            let _ = self.lifecycle.session_stopped(&token);
        }
    }

    /// Retire one runtime: stop its server, forget it, and report the stop to
    /// the coordinator when it was the last runtime for that project+language.
    async fn retire(&self, runtime: &Arc<LanguageRuntime>) -> Result<(), SymbolError> {
        let mut slot = runtime.slot.lock().await;
        let own_token = slot.ready_token.take();
        let was_active = std::mem::replace(&mut slot.active, false);
        let result = if was_active {
            runtime.symbols.deactivate().await.map(|_| ())
        } else {
            Ok(())
        };
        drop(slot);
        let removed = {
            let mut runtimes = self.runtimes.lock().await;
            // Only remove the entry when it is still this exact runtime. A
            // stale Arc must never remove a replacement built at the same key,
            // and must not release the shared generation on its behalf.
            let ours = runtimes
                .get(&runtime.key)
                .is_some_and(|current| Arc::ptr_eq(current, runtime));
            if ours {
                runtimes.remove(&runtime.key);
            }
            ours
        };
        if removed {
            self.release_shared_generation_if_last(&runtime.key, &runtime.project, own_token)
                .await;
        }
        result
    }

    /// Perform one coordinator-reported shutdown.
    ///
    /// Fenced on the generation the coordinator currently holds for that
    /// project+language: a stale token retires nothing, so a late shutdown can
    /// never tear down a newer server.
    async fn perform_shutdown(&self, token: SessionToken) {
        let key = (token.project().to_owned(), token.language());
        if !self.generation_matches(&key, token.generation()).await {
            // The coordinator has moved on to a newer generation, so this
            // token owns no live server and must not retire one.
            return;
        }
        let victims: Vec<Arc<LanguageRuntime>> = self
            .runtimes
            .lock()
            .await
            .values()
            .filter(|runtime| {
                runtime.project == token.project()
                    && lifecycle_language(runtime.key.language) == token.language()
            })
            .cloned()
            .collect();
        for runtime in victims {
            // Re-check at the point of retirement: a newer generation may have
            // been recorded while this loop awaited, and retiring then would
            // tear down a server this token does not own.
            if !self.generation_matches(&key, token.generation()).await {
                return;
            }
            let _ = self.retire(&runtime).await;
        }
        // Remove only our own generation. A newer one recorded during the loop
        // belongs to a replacement server and must survive.
        {
            let mut coordinator = self.coordinator.lock().await;
            if coordinator
                .get(&key)
                .is_some_and(|current| current.generation() == token.generation())
            {
                coordinator.remove(&key);
            }
        }
        let _ = self.lifecycle.session_stopped(&token);
    }

    /// Whether `generation` is still the one recorded for this project and
    /// language.
    ///
    /// No recorded generation means no runtime for the pair ever activated a
    /// server, so there is nothing a token could disturb.
    async fn generation_matches(&self, key: &(String, Language), generation: u64) -> bool {
        match self.coordinator.lock().await.get(key) {
            Some(current) => current.generation() == generation,
            None => true,
        }
    }

    /// Perform coordinator-reported shutdowns after a request completes.
    async fn consume_tick_actions(&self) {
        let Ok(actions) = self.lifecycle.tick() else {
            return;
        };
        for token in actions {
            self.perform_shutdown(token).await;
        }
    }

    /// Whether this runtime's session has lost its authority to serve.
    ///
    /// A revoked session is one that no longer exists, whose project
    /// association changed, whose served workspace changed (rebound, takeover,
    /// or a different private checkout), or whose read scope no longer covers
    /// the served root. A merely *disabled* project is not revoked: the
    /// operator turned the feature off, which must not interrupt a request
    /// that is already running.
    async fn session_revoked(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        runtime: &LanguageRuntime,
    ) -> bool {
        if !crate::sessions::session_exists(paths, &runtime.key.session_id) {
            return true;
        }
        let Some((project, served_root)) =
            current_session_scope(paths, &runtime.key.session_id)
        else {
            return true;
        };
        // The project the operator opted in must still be this runtime's
        // project, and the workspace it serves must still be the one the
        // assignment routes to. Serving a stale checkout after a rebind would
        // read a tree the session no longer owns.
        if project != runtime.project || served_root != runtime.key.root {
            return true;
        }
        authorize_read(paths, &runtime.key.session_id, Path::new(&runtime.key.root)).is_err()
    }

    /// Drop runtimes that hold no server and whose coordinator session is
    /// dormant, so a failed activation cannot pin a project lease forever.
    async fn prune_inactive(&self) {
        let owned: Vec<Arc<LanguageRuntime>> =
            self.runtimes.lock().await.values().cloned().collect();
        let mut stale = Vec::new();
        for runtime in owned {
            let inactive = {
                // `try_lock` fails while an activation or retirement is in
                // progress; that runtime is in use and must be left alone.
                let Ok(slot) = runtime.slot.try_lock() else {
                    continue;
                };
                !slot.active
            };
            if !inactive {
                continue;
            }
            let dormant = self
                .lifecycle
                .session(&runtime.project, lifecycle_language(runtime.key.language))
                .is_some_and(|snapshot| snapshot.state == SessionState::Dormant);
            if dormant {
                stale.push(runtime.key.clone());
            }
        }
        if stale.is_empty() {
            return;
        }
        let mut runtimes = self.runtimes.lock().await;
        for key in stale {
            runtimes.remove(&key);
        }
        // A pruned runtime cannot still own a coordinator generation.
        let mut coordinator = self.coordinator.lock().await;
        coordinator.retain(|(project, language), _| {
            runtimes.values().any(|runtime| {
                runtime.project.as_str() == project.as_str()
                    && lifecycle_language(runtime.key.language) == *language
            })
        });
    }

    async fn build_runtime(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        project: &str,
        served_root: &str,
        key: &RuntimeKey,
    ) -> Result<LanguageRuntime, SymbolError> {
        let pins: Arc<Mutex<BTreeMap<PathBuf, String>>> = Arc::new(Mutex::new(BTreeMap::new()));
        // The trusted launch proof is staged per request, never held here: a
        // runtime built without a current proof can open a project but cannot
        // spawn a server.
        let launch: Arc<Mutex<Option<crate::tools::SemanticLaunchAuthority>>> =
            Arc::new(Mutex::new(None));
        let supervisor = Arc::new(CodeDwellerSymbolSupervisor {
            paths: paths.clone(),
            session_id: session_id.to_string(),
            launch: launch.clone(),
            executable_hashes: pins.clone(),
        });
        let reader = Arc::new(crate::flint_lsp_workspace::CodeDwellerWorkspaceReader::new(
            paths.clone(),
            session_id,
            PathBuf::from(served_root),
        )?);
        let sessions = Arc::new(ComponentSessions {
            state_root: self.component_state_root.clone(),
            supervisor,
            pins,
            // A root that cannot be resolved fails construction rather
            // than leaving a source-reader gap. The
            // reader is scoped to the served workspace, so an isolated session
            // can never read the user's original tree through it.
            reader: reader.clone(),
            tree_reader: reader,
            mutator: Arc::new(RefuseSymbolMutations),
        });
        let trust = Arc::new(SessionRootTrust {
            root: PathBuf::from(served_root),
        });
        let canonical_root = std::fs::canonicalize(served_root)
            .map_err(|error| internal(format!("project open failed: {error}")))?;
        let broker = Arc::new(MutationBroker::new(identity_for(&canonical_root)));
        let host = Arc::new(CodeDwellerSemanticHost {
            sessions,
            trust,
            broker: Arc::clone(&broker),
            activation_path: self.runtime_state_root(key)
                .join("symbols").join("projects")
                .join(&broker.identity().project_id).join("activation-v1.json"),
            evidence: Arc::new(CodeDwellerSymbolEvidence {
                journal: Arc::new(BoundedEvidenceJournal::new(&paths.logs)),
                sequence: std::sync::atomic::AtomicU64::new(0),
            }),
        });
        let symbols = ProjectSymbols::new(broker.identity().clone(), host);
        Ok(LanguageRuntime {
            key: key.clone(),
            project: project.to_owned(),
            launch,
            request_gate: AsyncMutex::new(()),
            source_stamp: Mutex::new(None),
            broker,
            symbols,
            slot: AsyncMutex::new(RuntimeSlot {
                active: false,
                ready_token: None,
            }),
        })
    }

    /// Per-runtime state directory. Each `(session, root, language)` gets its
    /// own activation record, so activating one language can never rewrite
    /// another language's record.
    fn runtime_state_root(&self, key: &RuntimeKey) -> PathBuf {
        let scope = sha256_label(&format!("{}\0{}", key.root, key.session_id));
        self.component_state_root
            .join("runtime")
            .join(&scope[..32])
            .join(format!("{:?}", key.language).to_ascii_lowercase())
    }
}

#[cfg(test)]
impl ProjectLspService {
    /// Test convenience for an ordinary Main session. The project identity
    /// and served workspace designate the same tree but can have different
    /// Windows spellings; preserve the assignment's actual served-root value.
    /// Isolation is exercised explicitly through `runtime_for_scoped`.
    async fn runtime_for(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        root: &str,
        language: LanguageKey,
    ) -> Result<Arc<LanguageRuntime>, SymbolError> {
        let (project, served_root) = current_session_scope(paths, session_id)
            .ok_or_else(|| denied("test session has no assigned workspace"))?;
        if crate::path_safety::normalize(&project) != crate::path_safety::normalize(root) {
            return Err(denied("test project does not match the session assignment"));
        }
        self.runtime_for_scoped(paths, session_id, &project, &served_root, language)
            .await
    }
}

/// Launch authority is no longer derived here.
///
/// The trusted launch context is minted by the permission pipeline
/// (`tools::semantic_launch_authority`) from the decision it already made for
/// the exact call, and handed to
/// [`ProjectLspService::run_semantic_request_with_authority`] by value. This
/// module deliberately has no fallback derivation: a synthetic fingerprint
/// would authorize a process no current decision covers.

fn sha256_label(label: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(label.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Resolves language-server sessions from the backend component state root.
/// Every resolution fully re-verifies the installed tree against the active
/// catalog pin; the exact entrypoint bytes are then pinned for the supervisor.
struct ComponentSessions {
    state_root: PathBuf,
    supervisor: Arc<dyn SymbolProcessSupervisor>,
    pins: Arc<Mutex<BTreeMap<PathBuf, String>>>,
    /// Code Dweller's read boundary for this project's sources. Built once per
    /// runtime so a failure to resolve the root fails the runtime instead of
    /// silently falling back to the runtime's own reader.
    reader: Arc<dyn SymbolWorkspaceReader>,
    /// The same scope-bound reader also gates language detection tree walks.
    tree_reader: Arc<dyn SymbolWorkspaceTreeReader>,
    /// Code Dweller never writes through the symbol plane: source edits use the
    /// ordinary file tools and their existing permission/undo path, so this
    /// refuses.
    mutator: Arc<dyn SymbolWorkspaceMutator>,
}

impl ComponentSessions {
    async fn session_config(
        &self,
        project: &flint_core::CanonicalProjectIdentity,
        language: LanguageKey,
    ) -> Result<flint_symbols::LanguageSessionConfig, SymbolError> {
        let config = flint_supply::symbol_supply::resolve_session(
            &self.state_root,
            None,
            project,
            language,
        )
        .await.map_err(component_setup_error)?;
        pin_verified_executable(&self.pins, &config.process.executable)?;
        Ok(config)
    }
}

/// Every semantic effect is supplied explicitly by Code Dweller. The shared
/// engine has no Standalone default reader, writer, launcher, or approval path.
struct CodeDwellerSemanticHost {
    sessions: Arc<ComponentSessions>,
    trust: Arc<SessionRootTrust>,
    broker: Arc<MutationBroker>,
    activation_path: PathBuf,
    evidence: Arc<CodeDwellerSymbolEvidence>,
}

#[async_trait]
impl SemanticProjectHost for CodeDwellerSemanticHost {
    fn session_services(&self) -> SessionServices {
        SessionServices {
            process: Arc::clone(&self.sessions.supervisor),
            workspace: Arc::clone(&self.sessions.reader),
            evidence: self.evidence.clone(),
            events: self.evidence.clone(),
        }
    }

    fn tree_reader(&self) -> Arc<dyn SymbolWorkspaceTreeReader> {
        Arc::clone(&self.sessions.tree_reader)
    }

    fn mutator(&self) -> Arc<dyn SymbolWorkspaceMutator> {
        Arc::clone(&self.sessions.mutator)
    }

    fn approvals(&self) -> Arc<dyn SymbolApprovalRequester> {
        Arc::new(RefuseSymbolApprovals)
    }

    fn mutation_epoch(&self) -> u64 { self.broker.epoch() }

    fn subscribe_mutations(&self) -> tokio::sync::broadcast::Receiver<Arc<flint_core::WorkspaceMutationEventV2>> {
        self.broker.subscribe()
    }

    async fn session_config(&self, project: &flint_core::CanonicalProjectIdentity,
        language: LanguageKey) -> Result<flint_symbols::LanguageSessionConfig, SymbolError> {
        self.sessions.session_config(project, language).await
    }

    async fn is_trusted(&self, project: &flint_core::CanonicalProjectIdentity) -> bool {
        std::fs::canonicalize(&self.trust.root)
            .is_ok_and(|canonical| canonical == project.canonical_root)
    }

    async fn read_activation(&self) -> Result<Option<ActivationRecord>, SymbolError> {
        let bytes = match std::fs::read(&self.activation_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(internal(format!("read LSP activation: {error}"))),
        };
        serde_json::from_slice(&bytes).map(Some)
            .map_err(|error| internal(format!("invalid LSP activation record: {error}")))
    }

    async fn write_activation(&self, record: ActivationRecord) -> Result<(), SymbolError> {
        let bytes = serde_json::to_vec(&record)
            .map_err(|error| internal(format!("encode LSP activation: {error}")))?;
        crate::soul_defaults::atomic_write(&self.activation_path, &bytes)
            .map_err(|error| internal(format!("persist LSP activation: {error:?}")))
    }

    fn start_watcher(&self) -> Result<Option<tokio::task::JoinHandle<()>>, SymbolError> {
        let mut watcher = SymbolWorkspaceWatcher::start(&self.broker.identity().canonical_root,
            Arc::clone(&self.broker))
            .map_err(|error| internal(format!("watch LSP workspace: {error}")))?;
        let mut mutations = self.broker.subscribe();
        let evidence = Arc::clone(&self.evidence);
        Ok(Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    event = watcher.next_event() => {
                        if event.is_none() { break; }
                    }
                    event = mutations.recv() => match event {
                        Ok(event) => {
                            if let Err(error) = evidence.append("symbol_workspace_mutation",
                                event.operation_id.clone(), event.as_ref()).await {
                                eprintln!("LSP mutation evidence write failed: {}", error.message);
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                            eprintln!("LSP mutation evidence subscriber missed {missed} events");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        })))
    }
}

struct RefuseSymbolApprovals;

#[async_trait]
impl SymbolApprovalRequester for RefuseSymbolApprovals {
    async fn request_approval(&self, _request: SymbolApprovalRequest) -> Result<bool, SymbolError> {
        Err(SymbolError::new(SymbolErrorCode::RenameDenied,
            "semantic writes require Code Dweller's ordinary Write broker"))
    }
}

struct CodeDwellerSymbolEvidence {
    journal: Arc<BoundedEvidenceJournal>,
    sequence: std::sync::atomic::AtomicU64,
}

impl CodeDwellerSymbolEvidence {
    async fn append(&self, kind: &str, operation_id: String, record: &impl serde::Serialize) -> Result<(), SymbolError> {
        let fields = serde_json::to_value(record)
            .map_err(|error| internal(format!("encode symbol evidence: {error}")))?
            .as_object().cloned()
            .ok_or_else(|| internal("symbol evidence must be an object"))?;
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        self.journal.append(&serde_json::json!({
            "executionId": operation_id,
            "sequence": sequence,
            "kind": kind,
            "fields": fields,
        }))
    }
}

#[async_trait]
impl SymbolEvidenceSink for CodeDwellerSymbolEvidence {
    async fn record(&self, evidence: SymbolOperationEvidence) -> Result<(), SymbolError> {
        self.append("symbol_operation", evidence.operation_id.clone(), &evidence).await
    }
}

#[async_trait]
impl SymbolEventSink for CodeDwellerSymbolEvidence {
    async fn emit(&self, event: SymbolRuntimeEvent) -> Result<(), SymbolError> {
        self.append("symbol_runtime_event", event.operation_id.clone(), &event).await
    }
}

/// Refuses every symbol-plane commit; source edits use the ordinary file tools.
struct RefuseSymbolMutations;

#[async_trait]
impl SymbolWorkspaceMutator for RefuseSymbolMutations {
    async fn commit(
        &self,
        _transaction: SymbolMutationTransaction,
    ) -> Result<SymbolMutationCommit, SymbolError> {
        Err(SymbolError::new(
            SymbolErrorCode::RenameDenied,
            "symbol-plane commits are refused; use ordinary source editing tools",
        ))
    }
}

/// Pin the exact bytes about to be executed: the hash is computed from the
/// resolved executable right after `resolve_session` verified it against the
/// pinned manifest, so the supervisor's launch check catches any change
/// between resolution and process creation. Both the resolved host spelling
/// and its canonical form are pinned, because the supervisor re-canonicalizes
/// the spec path before its lookup.
fn pin_verified_executable(
    pins: &Mutex<BTreeMap<PathBuf, String>>,
    executable: &Path,
) -> Result<(), SymbolError> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(executable)
        .map_err(|error| internal(format!("read verified server executable: {error}")))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = format!("{:x}", hasher.finalize());
    let mut pins = pins
        .lock()
        .map_err(|_| internal("LSP executable pin state poisoned"))?;
    pins.insert(executable.to_path_buf(), digest.clone());
    if let Ok(canonical) = executable.canonicalize() {
        pins.insert(canonical, digest);
    }
    Ok(())
}

/// Only the session's own canonical workspace may activate symbol tools.
struct SessionRootTrust {
    root: PathBuf,
}

/// Evidence journal under the backend logs directory: one JSON object per
/// line, bounded by a hard size cap. A full journal refuses further writes.
struct BoundedEvidenceJournal {
    path: PathBuf,
}

impl BoundedEvidenceJournal {
    fn new(logs: &Path) -> Self {
        Self {
            path: logs.join("flint-lsp-evidence.jsonl"),
        }
    }
    fn append(&self, event: &Value) -> Result<(), SymbolError> {
        let line = serde_json::to_string(event)
            .map_err(|error| internal(format!("symbol evidence serialize failed: {error}")))?;
        let oversized = std::fs::metadata(&self.path)
            .map(|metadata| metadata.len() >= MAX_EVIDENCE_BYTES)
            .unwrap_or(false);
        if oversized {
            return Err(internal("LSP evidence journal is full"));
        }
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| internal(format!("symbol evidence open failed: {error}")))?;
        writeln!(file, "{line}")
            .map_err(|error| internal(format!("symbol evidence write failed: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn semantic_lifecycle_events_reach_existing_evidence_journal() {
        let dir = tempfile::tempdir().unwrap();
        let sink = CodeDwellerSymbolEvidence {
            journal: Arc::new(BoundedEvidenceJournal::new(dir.path())),
            sequence: std::sync::atomic::AtomicU64::new(0),
        };
        sink.emit(SymbolRuntimeEvent {
            schema_version: 1,
            project: flint_core::CanonicalProjectIdentity {
                schema_version: 1,
                project_id: "test-project".into(),
                canonical_root: dir.path().to_path_buf(),
            },
            language: LanguageKey::Rust,
            generation: 1,
            sequence: 1,
            previous_state: LanguageSessionState::Starting,
            state: LanguageSessionState::Ready,
            reason: "initialized".into(),
            operation_id: "test-lsp-lifecycle".into(),
        }).await.unwrap();
        let contents = std::fs::read_to_string(dir.path().join("flint-lsp-evidence.jsonl")).unwrap();
        let event: serde_json::Value = serde_json::from_str(contents.trim()).unwrap();
        assert_eq!(event["kind"], "symbol_runtime_event");
        assert_eq!(event["executionId"], "test-lsp-lifecycle");
        assert_eq!(event["fields"]["project"]["projectId"], "test-project");
        assert_eq!(event["fields"]["reason"], "initialized");
    }

    #[tokio::test]
    async fn semantic_mutations_record_specific_paths_and_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let sink = CodeDwellerSymbolEvidence {
            journal: Arc::new(BoundedEvidenceJournal::new(dir.path())),
            sequence: std::sync::atomic::AtomicU64::new(0),
        };
        let project = flint_core::CanonicalProjectIdentity {
            schema_version: 1, project_id: "test-project".into(),
            canonical_root: dir.path().to_path_buf(),
        };
        let event = flint_symbols::mutation::MutationBroker::new(project).publish(
            flint_core::MutationSourceClass::Watcher,
            "test-external-",
            vec![flint_core::MutationPath {
                path: PathBuf::from("src/main.ts"),
                kind: flint_core::MutationKind::Modified,
                before: None, after: None, renamed_from: None,
            }],
            None, true,
        );
        sink.append("symbol_workspace_mutation", event.operation_id.clone(), &event)
            .await.unwrap();
        let contents = std::fs::read_to_string(dir.path().join("flint-lsp-evidence.jsonl")).unwrap();
        let record: serde_json::Value = serde_json::from_str(contents.trim()).unwrap();
        assert_eq!(record["kind"], "symbol_workspace_mutation");
        assert_eq!(record["fields"]["paths"][0]["path"], "src/main.ts");
        assert_eq!(record["fields"]["paths"][0]["kind"], "modified");
        assert_eq!(record["fields"]["complete"], true);
        assert_eq!(record["fields"]["epoch"], 1);
    }

    #[test]
    fn paths_map_to_their_language() {
        assert_eq!(language_for_path(Path::new("src/lib.rs")), Some(LanguageKey::Rust));
        assert_eq!(language_for_path(Path::new("src/App.tsx")), Some(LanguageKey::TypeScript));
        assert_eq!(language_for_path(Path::new("main.py")), Some(LanguageKey::Python));
        assert_eq!(language_for_path(Path::new("cmd/main.go")), Some(LanguageKey::Go));
        assert_eq!(language_for_path(Path::new("README.md")), None);
    }

    #[test]
    fn mixed_language_batches_are_refused() {
        let decoded = project_lsp_tools::decode(
            "get_symbols_overview",
            serde_json::json!({ "queries": [{ "path": "src/App.tsx" }, { "path": "src-tauri/src/lib.rs" }] }),
        )
        .unwrap();
        assert_eq!(request_language(&decoded), None, "mixed batch must not pick a side");
    }

    #[test]
    fn explicit_language_decides_pathless_find() {
        let decoded = project_lsp_tools::decode(
            "find_symbol",
            serde_json::json!({ "language": "rust", "queries": [{ "namePath": "main" }] }),
        )
        .unwrap();
        assert_eq!(request_language(&decoded), Some(LanguageKey::Rust));
        let pathless = project_lsp_tools::decode(
            "find_symbol",
            serde_json::json!({ "queries": [{ "namePath": "main" }] }),
        )
        .unwrap();
        assert_eq!(request_language(&pathless), None);
    }

    #[tokio::test]
    async fn pathless_find_detects_one_project_language_and_refuses_ambiguity() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let selected = detect_session_languages(&fixture.paths, &fixture.session).await.unwrap();
        assert!(selected.complete);
        assert_eq!(selected.candidates.len(), 1);
        assert_eq!(selected.candidates[0].language, LanguageKey::TypeScript);
        let request = project_lsp_tools::decode(
            "find_symbol", serde_json::json!({ "queries": [{ "namePath": "add" }] }),
        ).unwrap();
        assert_eq!(request_language_for_project(&fixture.paths, &fixture.session, &fixture.root, &request).await.unwrap(), LanguageKey::TypeScript);
        std::fs::write(project.join("src/lib.rs"), "pub fn add() {}\n").unwrap();
        let error = request_language_for_project(&fixture.paths, &fixture.session, &fixture.root, &request).await.unwrap_err();
        assert!(error.message.contains("ambiguous"), "{}", error.message);
    }

    #[test]
    fn reference_targets_carry_language() {
        let decoded = project_lsp_tools::decode(
            "find_references",
            serde_json::json!({
                "queries": [{ "target": { "path": "src/App.tsx", "line": 3, "column": 10 } }]
            }),
        )
        .unwrap();
        assert_eq!(request_language(&decoded), Some(LanguageKey::TypeScript));
        let rename = project_lsp_tools::decode(
            "rename_symbol",
            serde_json::json!({
                "target": { "path": "src-tauri/src/lib.rs", "line": 1, "column": 8 },
                "newName": "renamed"
            }),
        )
        .unwrap();
        assert_eq!(request_language(&rename), Some(LanguageKey::Rust));
    }

    #[test]
    fn cancellation_is_not_treated_as_session_loss() {
        assert!(!should_verify_after(&SymbolError::new(
            SymbolErrorCode::RequestCancelled,
            "cancelled"
        )));
        assert!(should_verify_after(&SymbolError::new(
            SymbolErrorCode::ServerCrashed,
            "crashed"
        )));
        assert!(should_verify_after(&SymbolError::new(
            SymbolErrorCode::RequestTimedOut,
            "timed out"
        )));
    }

    #[test]
    fn read_authority_recheck_denies_an_unknown_session() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("app"));
        paths.ensure_directories().unwrap();
        let request = project_lsp_tools::decode(
            "get_symbols_overview",
            serde_json::json!({ "queries": [{ "path": "src/calculator.ts" }] }),
        )
        .unwrap();
        let error = authorize_request_reads(
            &paths,
            "sess-never-registered",
            project.to_str().unwrap(),
            &request,
        )
        .expect_err("a session with no assignment has no read authority");
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(
            error.message.contains("read_authority_denied"),
            "the refusal must name the boundary: {}",
            error.message
        );
    }

    #[test]
    fn semantic_read_refuses_parent_traversal_with_path_error_even_on_direct_host() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        let request = project_lsp_tools::decode(
            "get_symbols_overview",
            serde_json::json!({"queries": [{"path": "../outside.ts"}]}),
        )
        .unwrap();
        let error = authorize_request_reads(&fixture.paths, &fixture.session, &fixture.root, &request)
            .expect_err("a semantic read must stay inside its served root");
        assert_eq!(error.code, SymbolErrorCode::PathOutsideProject);
        assert!(error.message.contains("outside the project workspace"));
    }

    /// A real session registered through the real assignment machinery, bound
    /// to a disposable project. Mirrors the release-smoke fixture in
    /// `flint_host` because the controlled launch lane requires an assigned
    /// owner with a workspace mutation domain.
    struct LiveFixture {
        _temp: tempfile::TempDir,
        paths: crate::paths::CodeDwellerPaths,
        session: String,
        root: String,
        root_canonical: String,
    }

    fn live_fixture(project: &Path) -> LiveFixture {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        paths.ensure_directories().unwrap();
        let session = live_session(&paths, project, "Project LSP smoke");
        LiveFixture {
            root_canonical: crate::project_lsp::preference(&paths, &project.to_string_lossy())
                .unwrap()
                .root,
            root: project.to_string_lossy().into_owned(),
            session,
            paths,
            _temp: temp,
        }
    }

    /// Register one more real session in an existing data root, so tests can
    /// exercise two sessions sharing one project.
    fn live_session(paths: &crate::paths::CodeDwellerPaths, project: &Path, title: &str) -> String {
        let session = format!("sess-project-lsp-{}", uuid::Uuid::new_v4().simple());
        crate::sessions::ensure_session(paths, &session, title).unwrap();
        crate::sessions::set_session_permission_mode(paths, &session, "fafo").unwrap();
        let root = project.to_string_lossy().into_owned();
        crate::sessions::set_session_workspace_root_raw(paths, &session, Some(root)).unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            paths, &session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            &session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("project LSP smoke requires a real Main assignment");
        session
    }

    /// The verified component installation used for real launches. Tests skip
    /// when no verified installation exists; they never install or download.
    fn component_state_root() -> Option<PathBuf> {
        let root = std::env::var_os("FLINT_SYMBOL_COMPONENTS_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("E:/flint_LSP/target/f04-production-acceptance"));
        flint_supply::symbol_supply::active_catalog_path(&root).is_file().then_some(root)
    }

    fn typescript_project(root: &Path) {
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{ "name": "lsp-smoke", "version": "1.0.0", "private": true }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "target": "es2020", "module": "commonjs", "strict": true }, "include": ["src/**/*.ts"] }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("src/calculator.ts"),
            "export function add(left: number, right: number): number {\n    return left + right;\n}\n\nexport function subtract(left: number, right: number): number {\n    return left - right;\n}\n",
        )
        .unwrap();
    }

    /// The same project with a nested Rust crate, so one root carries both
    /// languages the way Code Dweller's own checkout does.
    fn mixed_project(root: &Path) {
        typescript_project(root);
        std::fs::create_dir_all(root.join("src-tauri/src")).unwrap();
        std::fs::write(
            root.join("src-tauri/Cargo.toml"),
            "[package]\nname = \"lsp-smoke-core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src-tauri/src/lib.rs"),
            "pub fn greeting() -> &'static str {\n    \"hello\"\n}\n\npub fn farewell() -> &'static str {\n    \"bye\"\n}\n",
        )
        .unwrap();
    }

    /// Ownership is per session and per language, not per root: two languages
    /// in one project and two sessions on one project each get their own
    /// runtime, and a warm runtime is reused. Building a runtime opens a
    /// project lease only; no language server is started here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runtimes_are_scoped_by_session_and_language() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        mixed_project(&project);
        let fixture = live_fixture(&project);
        let second = live_session(&fixture.paths, &project, "Project LSP second");
        let service = ProjectLspService::new(temp.path().join("components"));

        let typescript = service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        let rust = service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::Rust,
            )
            .await
            .unwrap();
        let other_session = service
            .runtime_for(
                &fixture.paths,
                &second,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&typescript, &rust), "one runtime per language");
        assert!(
            !Arc::ptr_eq(&typescript, &other_session),
            "one runtime per session launch authority"
        );
        let warm = service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&typescript, &warm), "a warm runtime is reused");
        assert_eq!(service.runtimes.lock().await.len(), 3);
        assert_ne!(
            service.runtime_state_root(&typescript.key),
            service.runtime_state_root(&rust.key),
            "each runtime owns its activation record"
        );
        assert!(
            service.build_gates.lock().await.is_empty(),
            "build gates are released once a runtime exists"
        );
    }

    /// Concurrent first requests for the same key must produce exactly one
    /// runtime, so the per-runtime state directory is opened once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_first_requests_build_one_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        let service = ProjectLspService::new(temp.path().join("components"));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let service = service.clone();
            let paths = fixture.paths.clone();
            let session = fixture.session.clone();
            let root = fixture.root_canonical.clone();
            handles.push(tokio::spawn(async move {
                service
                    .runtime_for(&paths, &session, &root, LanguageKey::TypeScript)
                    .await
                    .map(|runtime| Arc::as_ptr(&runtime) as usize)
            }));
        }
        let mut pointers = Vec::new();
        for handle in handles {
            pointers.push(handle.await.unwrap().unwrap());
        }
        pointers.dedup();
        assert_eq!(pointers.len(), 1, "every caller shares one runtime");
        assert_eq!(service.runtimes.lock().await.len(), 1);
    }

    /// The timer/disable cleanup path removes inactive runtimes. A raw session
    /// root change cannot rebind an already-authoritative workspace assignment.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn maintenance_retires_disabled_and_preserves_bound_assignment() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        mixed_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        for language in [LanguageKey::TypeScript, LanguageKey::Rust] {
            service
                .runtime_for(
                    &fixture.paths,
                    &fixture.session,
                    &fixture.root_canonical,
                    language,
                )
                .await
                .unwrap();
        }
        assert_eq!(service.runtimes.lock().await.len(), 2);

        let saved = crate::project_lsp::save_global_settings_with_runtime_reconciliation(
            &fixture.paths, &service, false, None,
        ).await.unwrap();
        assert!(!saved.installed && saved.mode.is_none());
        assert!(
            service.runtimes.lock().await.is_empty(),
            "a disabled project owns no runtimes"
        );
        assert!(
            service
                .lifecycle
                .begin_operation(&fixture.root_canonical, Language::TypeScript)
                .is_err(),
            "a disabled project refuses new operations"
        );

        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let original_scope = current_session_scope(&fixture.paths, &fixture.session).unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &fixture.paths,
            &fixture.session,
            Some(elsewhere.to_string_lossy().into_owned()),
        )
        .unwrap();
        assert_eq!(current_session_scope(&fixture.paths, &fixture.session).unwrap(), original_scope,
            "a stale raw root must not replace a durable bound assignment");
        assert!(crate::sessions::apply_session_root_command(
            &fixture.paths, &fixture.session, Some(&elsewhere.to_string_lossy()),
        ).is_err(), "the real picker command refuses changing a bound session");
        service.maintenance(&fixture.paths).await.unwrap();
        assert_eq!(service.runtimes.lock().await.len(), 1,
            "an unchanged bound assignment keeps its runtime");
        service.close_session(&fixture.session).await.unwrap();
        assert!(service.runtimes.lock().await.is_empty());
    }

    /// Disabling a project must not interrupt an operation that is already
    /// running: the coordinator defers the shutdown until the lease drops.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disable_defers_retirement_while_an_operation_is_in_flight() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        service
            .lifecycle
            .set_project_policy(&fixture.root_canonical, true, 10)
            .unwrap();
        let lease = service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .unwrap()
            .lease;

        let saved = crate::project_lsp::save_global_settings_with_runtime_reconciliation(
            &fixture.paths, &service, false, None,
        ).await.unwrap();
        assert!(!saved.installed && saved.mode.is_none());
        assert_eq!(
            service.runtimes.lock().await.len(),
            1,
            "an in-flight operation keeps its runtime through a disable"
        );
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Retiring
        );

        drop(lease);
        service.maintenance(&fixture.paths).await.unwrap();
        assert!(
            service.runtimes.lock().await.is_empty(),
            "the deferred retirement completes once the operation ends"
        );
    }

    /// Closing one session retires only that session's runtimes; another
    /// session on the same project keeps its own authority and server.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_session_retires_only_that_sessions_runtimes() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        mixed_project(&project);
        let fixture = live_fixture(&project);
        let second = live_session(&fixture.paths, &project, "Project LSP second");
        let service = ProjectLspService::new(temp.path().join("components"));
        for session in [&fixture.session, &second] {
            service
                .runtime_for(
                    &fixture.paths,
                    session,
                    &fixture.root_canonical,
                    LanguageKey::TypeScript,
                )
                .await
                .unwrap();
        }
        service.close_session(&fixture.session).await.unwrap();
        let runtimes = service.runtimes.lock().await;
        assert_eq!(runtimes.len(), 1);
        assert!(
            runtimes.values().all(|runtime| runtime.key.session_id == second),
            "the other session keeps its runtime"
        );
    }

    /// The coordinator generation is shared by every session serving one
    /// project+language. Retiring the session that woke it must not release
    /// the generation while another session still serves it, and the last
    /// session must release it even though it never received a wake token.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_coordinator_generation_is_released_by_the_last_session() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        let second = live_session(&fixture.paths, &project, "Project LSP second");
        let service = ProjectLspService::new(temp.path().join("components"));
        for session in [&fixture.session, &second] {
            service
                .runtime_for(
                    &fixture.paths,
                    session,
                    &fixture.root_canonical,
                    LanguageKey::TypeScript,
                )
                .await
                .unwrap();
        }
        service
            .lifecycle
            .set_project_policy(&fixture.root_canonical, true, 10)
            .unwrap();
        // Session A wakes the coordinator session; session B joins it without
        // a wake token, exactly as a second concurrent request would.
        let wake = service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .unwrap()
            .wake
            .expect("the first operation wakes the session");
        service
            .coordinator
            .lock()
            .await
            .insert(
                (fixture.root_canonical.clone(), Language::TypeScript),
                wake.clone(),
            );
        service.lifecycle.session_ready(&wake).unwrap();
        // Model a serving sibling rather than merely a constructed, inactive
        // runtime. No server is started by this state-only fixture.
        let sibling = service.runtimes.lock().await.values()
            .find(|runtime| runtime.key.session_id == second).unwrap().clone();
        sibling.slot.lock().await.active = true;

        service.close_session(&fixture.session).await.unwrap();
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Running,
            "the remaining session keeps the coordinator session live"
        );
        assert!(
            service
                .coordinator
                .lock()
                .await
                .contains_key(&(fixture.root_canonical.clone(), Language::TypeScript)),
            "the shared generation survives while a session still serves it"
        );

        service.close_session(&second).await.unwrap();
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Dormant,
            "the last session releases the generation it never woke"
        );
        assert!(
            service.coordinator.lock().await.is_empty(),
            "no generation outlives its runtimes"
        );
    }

    /// A runtime serving a different checkout still uses the opted-in project
    /// identity for coordinator generation bookkeeping.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coordinator_key_uses_project_not_served_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        let checkout = temp.path().join("checkout");
        typescript_project(&project);
        typescript_project(&checkout);
        let fixture = live_fixture(&project);
        let service = ProjectLspService::new(temp.path().join("components"));
        let checkout_root = checkout.to_string_lossy().into_owned();
        let runtime = service.runtime_for_scoped(
            &fixture.paths, &fixture.session, &fixture.root_canonical,
            &checkout_root, LanguageKey::TypeScript,
        ).await.unwrap();
        assert_ne!(runtime.project, runtime.key.root);
        assert_eq!(runtime_coordinator_key(&runtime),
            (fixture.root_canonical.clone(), Language::TypeScript));
    }

    /// A failing runtime must not reset the shared generation while a sibling
    /// session still serves the same project+language, and the last failing
    /// runtime must release it even though it never received a wake token.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sibling_session_survives_a_failing_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        let second = live_session(&fixture.paths, &project, "Project LSP second");
        let service = ProjectLspService::new(temp.path().join("components"));
        let first_runtime = service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        let second_runtime = service
            .runtime_for(
                &fixture.paths,
                &second,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        service
            .lifecycle
            .set_project_policy(&fixture.root_canonical, true, 10)
            .unwrap();
        // Session A wakes the coordinator session; session B joins it.
        let wake = service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .unwrap()
            .wake
            .expect("the first operation wakes the session");
        service.coordinator.lock().await.insert(
            (fixture.root_canonical.clone(), Language::TypeScript),
            wake.clone(),
        );
        service.lifecycle.session_ready(&wake).unwrap();
        // Both runtimes believe they hold a server, so the failure path runs.
        for runtime in [&first_runtime, &second_runtime] {
            runtime.slot.lock().await.active = true;
        }

        // Session A's runtime fails while B still serves the pair.
        service.report_if_unhealthy(&first_runtime).await;
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Running,
            "a sibling session keeps the coordinator session live"
        );
        assert!(
            service
                .coordinator
                .lock()
                .await
                .contains_key(&(fixture.root_canonical.clone(), Language::TypeScript)),
            "the shared generation survives a sibling's failure"
        );

        // The last runtime fails. It never received a wake token, so it must
        // release the shared generation rather than leaving it stuck.
        service.report_if_unhealthy(&second_runtime).await;
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Dormant,
            "the last failing runtime releases the shared generation"
        );
        assert!(
            service.coordinator.lock().await.is_empty(),
            "no generation outlives its runtimes"
        );
    }

    /// A shutdown token from an older generation must never retire a newer
    /// server.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_shutdown_token_does_not_retire_a_newer_generation() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        let service = ProjectLspService::new(temp.path().join("components"));
        service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        service
            .lifecycle
            .set_project_policy(&fixture.root_canonical, true, 10)
            .unwrap();
        let first = service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .unwrap()
            .wake
            .expect("first wake");
        service.lifecycle.session_stopped(&first).unwrap();
        let second = service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .unwrap()
            .wake
            .expect("second wake");
        assert!(second.generation() > first.generation());
        service
            .coordinator
            .lock()
            .await
            .insert(
                (fixture.root_canonical.clone(), Language::TypeScript),
                second.clone(),
            );

        service.perform_shutdown(first).await;
        assert_eq!(
            service.runtimes.lock().await.len(),
            1,
            "a stale token retires nothing"
        );
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Starting,
            "the newer generation is untouched"
        );

        service.perform_shutdown(second).await;
        assert!(
            service.runtimes.lock().await.is_empty(),
            "the current generation retires its runtime"
        );
    }

    /// Application exit retires every owned runtime and closes the coordinator
    /// project, so a later service instance starts from a clean policy state.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_retires_every_owned_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        mixed_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        for language in [LanguageKey::TypeScript, LanguageKey::Rust] {
            service
                .runtime_for(
                    &fixture.paths,
                    &fixture.session,
                    &fixture.root_canonical,
                    language,
                )
                .await
                .unwrap();
        }
        service
            .lifecycle
            .set_project_policy(&fixture.root_canonical, true, 10)
            .unwrap();
        service.shutdown().await.unwrap();
        assert!(service.runtimes.lock().await.is_empty());
        assert!(!service.lifecycle.is_enabled(&fixture.root_canonical));
    }

    /// Teardown closes admission: no new request may start a server afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_closes_admission() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        service.shutdown().await.unwrap();
        let error = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                serde_json::json!({
                    "queries": [{ "path": project.join("src").join("calculator.ts").to_string_lossy() }]
                }),
                SymbolCancellation::new(),
            )
            .await
            .expect_err("a closed service refuses new work");
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(error.message.contains("shutting down"), "{}", error.message);
        assert!(service.runtimes.lock().await.is_empty());
    }

    /// Component maintenance is exclusive: while the guard is held, semantic
    /// work cannot proceed, and it resumes once the guard is dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn component_maintenance_excludes_semantic_work() {
        let service = ProjectLspService::new(std::env::temp_dir().join("lsp-components"));
        let guard = service.begin_component_maintenance().await;
        let components = service.components.clone();
        let reader = tokio::spawn(async move {
            let _lease = components.read_owned().await;
        });
        // The reader must not acquire the shared lease while the exclusive
        // guard is held.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!reader.is_finished(), "semantic work waits for maintenance");
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), reader)
            .await
            .expect("the lease is released when maintenance ends")
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn launch_rechecks_opt_in_after_waiting_for_project_gate() {
        let project = tempfile::tempdir().unwrap();
        let fixture = live_fixture(project.path());
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(fixture.paths.data_root.join("components"));
        let gate = service.setup.effect_gate(&fixture.root_canonical).unwrap();
        let disabling = gate.clone().lock_owned().await;
        let paths = fixture.paths.clone();
        let session = fixture.session.clone();
        let launch = tokio::spawn(async move {
            let _guard = gate.lock_owned().await;
            resolve_session_scope(&paths, &session)
        });
        tokio::task::yield_now().await;
        crate::project_lsp::set_test_enabled(&fixture.paths, false).unwrap();
        drop(disabling);
        let error = launch.await.unwrap().unwrap_err();
        assert!(error.message.contains("not enabled"), "{}", error.message);
    }

    #[tokio::test]
    async fn component_setup_keeps_a_read_lease_when_maintenance_is_waiting() {
        let service = ProjectLspService::new(std::env::temp_dir().join("lsp-components"));
        let setup = service.begin_component_maintenance().await;
        let other = service.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        let writer = tokio::spawn(async move {
            let _ = started.send(());
            let _guard = other.begin_component_maintenance().await;
        });
        ready.await.unwrap();
        tokio::task::yield_now().await;
        let read = setup.into_read();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!writer.is_finished(), "maintenance must wait until the request releases its lease");
        drop(read);
        tokio::time::timeout(std::time::Duration::from_secs(5), writer).await.unwrap().unwrap();
    }

    /// `is_language_active` reports only live servers, and a runtime that was
    /// never activated is not reported.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn is_language_active_reports_only_live_servers() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        mixed_project(&project);
        let fixture = live_fixture(&project);
        let service = ProjectLspService::new(temp.path().join("components"));
        assert!(!service
            .is_language_active(&fixture.root_canonical, LanguageKey::TypeScript)
            .await);
        service
            .runtime_for(
                &fixture.paths,
                &fixture.session,
                &fixture.root_canonical,
                LanguageKey::TypeScript,
            )
            .await
            .unwrap();
        assert!(
            !service
                .is_language_active(&fixture.root_canonical, LanguageKey::TypeScript)
                .await,
            "a built but never activated runtime holds no server"
        );
        assert!(service.active_languages().await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn managed_source_revision_invalidates_runtime_cache() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let scope = resolve_session_scope(&fixture.paths, &fixture.session).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        let runtime = service.runtime_for_scoped(
            &fixture.paths, &fixture.session, &scope.project, &scope.served_root, LanguageKey::TypeScript,
        ).await.unwrap();
        let mut events = runtime.broker.subscribe();
        let before = source_stamp(&fixture.paths, &fixture.session, &scope.served_root).unwrap();
        synchronize_source_stamp(&runtime, &before).unwrap();
        let first = events.try_recv().unwrap();
        assert!(!first.complete);
        assert_eq!(first.paths[0].kind, flint_core::MutationKind::CoverageLost);
        synchronize_source_stamp(&runtime, &before).unwrap();
        assert!(events.try_recv().is_err(), "unchanged revision must not generate duplicate invalidation");

        let domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
            &fixture.paths, &fixture.session,
        ).unwrap().unwrap();
        let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(&domain, None).unwrap();
        let mut epoch = crate::workspace_assignment::begin_source_mutation_epoch_for_owner(&fixture.paths, &fixture.session).unwrap();
        std::fs::write(project.join("src/calculator.ts"), "export const changed = 1;\n").unwrap();
        epoch.close().unwrap();
        drop(lease);
        let after = source_stamp(&fixture.paths, &fixture.session, &scope.served_root).unwrap();
        assert_ne!(before, after);
        synchronize_source_stamp(&runtime, &after).unwrap();
        let changed = events.try_recv().unwrap();
        assert!(!changed.complete);
        assert_eq!(changed.paths[0].kind, flint_core::MutationKind::CoverageLost);
        assert!(changed.epoch > first.epoch);
    }

    /// REAL controlled duplex launch through Code Dweller's bridge: operator
    /// opt-in, session-derived root and authority, verified component
    /// resolution, executable pinning, spawn through
    /// `spawn_assigned_external_program_with_lifecycle`, LSP initialize,
    /// overview request/response, clean shutdown through the service's own
    /// cleanup API, and a fresh-generation relaunch. Expected around 30s cold
    /// on Windows; never runs without an existing verified component
    /// installation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires a real trusted launch context from the agent tool path; the in-module test helper stages no proof"]
    async fn controlled_launch_serves_real_typescript_requests() {
        let Some(state_root) = component_state_root() else {
            eprintln!("skipping: no verified symbol component installation is present");
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();

        let service = ProjectLspService::new(state_root);
        let cancellation = SymbolCancellation::new();
        let overview = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                serde_json::json!({
                    "queries": [{ "path": project.join("src").join("calculator.ts").to_string_lossy() }]
                }),
                cancellation.clone(),
            )
            .await
            .expect("real TypeScript launch must serve an overview request");
        let rendered = serde_json::to_string(&overview).unwrap();
        assert!(rendered.contains("add"), "overview must see the real symbol: {rendered}");
        assert!(rendered.contains("subtract"), "overview must see the real symbol: {rendered}");

        // A second request rides the warm session (no new wake).
        let found = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "find_symbol",
                serde_json::json!({ "language": "typescript", "queries": [{ "namePath": "add" }] }),
                cancellation,
            )
            .await
            .expect("warm TypeScript session must serve a find request");
        let rendered = serde_json::to_string(&found).unwrap();
        assert!(rendered.contains("add"), "find must return the real symbol: {rendered}");

        // Clean shutdown through the service's own cleanup API, which is what
        // the application calls when the operator unchecks the project.
        let first_generation = service
            .lifecycle
            .session(&fixture.root_canonical, Language::TypeScript)
            .expect("the live session stays tracked")
            .generation;
        crate::project_lsp::set_test_enabled(&fixture.paths, false).unwrap();
        service.maintenance(&fixture.paths).await.unwrap();
        assert!(
            service.runtimes.lock().await.is_empty(),
            "disable retires the live server"
        );
        assert!(service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .is_err(), "a disabled project refuses new operations");
        let snapshot = service
            .lifecycle
            .session(&fixture.root_canonical, Language::TypeScript)
            .expect("the retired session stays tracked");
        assert_eq!(snapshot.state, SessionState::Dormant);

        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        service
            .lifecycle
            .set_project_policy(&fixture.root_canonical, true, 10)
            .unwrap();
        let restarted = service
            .lifecycle
            .begin_operation(&fixture.root_canonical, Language::TypeScript)
            .unwrap();
        let wake = restarted.wake.expect("a stopped session must wake fresh");
        assert!(wake.generation() > first_generation, "relaunch gets a fresh generation");
        service.lifecycle.session_stopped(&wake).unwrap();
    }

    /// A project without opt-in must not reach component resolution, launch
    /// authority, or any process creation.
    ///
    /// This asserts the gate itself rather than a downstream refusal, so it
    /// needs no launch context and cannot pass for the wrong reason.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabled_project_refuses_before_any_launch_effect() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, false).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        let error = resolve_session_scope(&fixture.paths, &fixture.session)
            .expect_err("an unopted project must refuse");
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(
            error.message.contains("not enabled"),
            "the refusal must name the opt-in gate: {}",
            error.message
        );
        assert!(
            service.runtimes.lock().await.is_empty(),
            "no runtime may exist"
        );
    }

    /// A request that stages no proof must leave the runtime's launch cell
    /// empty.
    ///
    /// This is the invariant that stops a warm request from leaving a grant
    /// behind for a later restart: `StagedLaunch` clears the cell on drop, and
    /// the supervisor's one-shot `take()` is the only other consumer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_without_a_proof_leaves_no_staged_launch_context() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(temp.path().join("components"));
        // No components are installed, so activation fails at component
        // resolution before any spawn. The assertion here is the staging
        // invariant, not the failure reason.
        let _ = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                serde_json::json!({
                    "queries": [{ "path": project.join("src").join("calculator.ts").to_string_lossy() }]
                }),
                SymbolCancellation::new(),
            )
            .await;
        let runtimes = service.runtimes.lock().await;
        for runtime in runtimes.values() {
            assert!(
                runtime
                    .launch
                    .lock()
                    .map(|slot| slot.is_none())
                    .unwrap_or(false),
                "no launch proof may survive a request"
            );
        }
    }

    /// Missing components refuse the launch and leave the coordinator
    /// consistent: the failed wake is acknowledged, never left Starting, and
    /// there is no text-search fallback masquerading as a semantic result.
    ///
    /// Component resolution runs in `session_config`, before any process
    /// exists, so this needs no launch proof and is not an ignored regression.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_components_refuse_without_fallback_or_stuck_state() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let empty_state = tempfile::tempdir().unwrap();
        let service = ProjectLspService::new(empty_state.path().to_path_buf());
        let error = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                serde_json::json!({
                    "queries": [{ "path": project.join("src").join("calculator.ts").to_string_lossy() }]
                }),
                SymbolCancellation::new(),
            )
            .await
            .expect_err("missing components must refuse");
        assert_ne!(error.code, flint_symbols::SymbolErrorCode::RequestCancelled);
        assert!(
            error.message.contains("not installed"),
            "the refusal must name the real cause: {}",
            error.message
        );
        assert!(error.message.contains("Settings"), "{}", error.message);
        let snapshot = service
            .lifecycle
            .session(&fixture.root_canonical, Language::TypeScript)
            .expect("the attempted language stays tracked");
        assert_eq!(snapshot.state, SessionState::Dormant);
        assert_eq!(snapshot.inflight, 0);
    }

    /// Rust and TypeScript in one project keep independent servers: serving one
    /// language never retires the other, and disabling the project retires
    /// both. Skips the Rust half when no verified Rust component is installed;
    /// it never installs one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires a real trusted launch context from the agent tool path; the in-module test helper stages no proof"]
    async fn mixed_language_runtimes_coexist_and_retire_independently() {
        let Some(state_root) = component_state_root() else {
            eprintln!("skipping: no verified symbol component installation is present");
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        mixed_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(state_root);

        let typescript = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                serde_json::json!({
                    "queries": [{ "path": project.join("src").join("calculator.ts").to_string_lossy() }]
                }),
                SymbolCancellation::new(),
            )
            .await
            .expect("the TypeScript half must serve");
        let rendered = serde_json::to_string(&typescript).unwrap();
        assert!(rendered.contains("add"), "TypeScript overview: {rendered}");

        let rust = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                serde_json::json!({
                    "queries": [{ "path": project.join("src-tauri").join("src").join("lib.rs").to_string_lossy() }]
                }),
                SymbolCancellation::new(),
            )
            .await;
        match rust {
            Ok(rust) => {
                let rendered = serde_json::to_string(&rust).unwrap();
                assert!(rendered.contains("greeting"), "Rust overview: {rendered}");
                let runtimes = service.runtimes.lock().await;
                assert_eq!(runtimes.len(), 2, "both languages own a runtime");
                assert!(
                    runtimes.values().all(|runtime| runtime
                        .slot
                        .try_lock()
                        .map(|slot| slot.active)
                        .unwrap_or(false)),
                    "both servers stay active together"
                );
                drop(runtimes);
                // The TypeScript server survived the Rust request: a second
                // TypeScript request is served by the same warm runtime.
                let again = service
                    .run_semantic_request(
                        &fixture.paths,
                        &fixture.session,
                        "find_symbol",
                        serde_json::json!({ "language": "typescript", "queries": [{ "namePath": "subtract" }] }),
                        SymbolCancellation::new(),
                    )
                    .await
                    .expect("TypeScript must still serve after a Rust request");
                let rendered = serde_json::to_string(&again).unwrap();
                assert!(rendered.contains("subtract"), "warm TypeScript find: {rendered}");
            }
            Err(error) => {
                // No verified Rust component in this installation. The
                // coexistence claim is then not exercised; record it and still
                // prove the failed Rust attempt did not retire TypeScript.
                eprintln!(
                    "mixed-language Rust half skipped: {} ({:?})",
                    error.message, error.code
                );
                assert!(
                    matches!(
                        error.code,
                        SymbolErrorCode::ComponentMissing
                            | SymbolErrorCode::ProjectToolchainRequired
                            | SymbolErrorCode::ServerInitializationFailed
                            | SymbolErrorCode::ServerStartFailed
                    ),
                    "an unavailable Rust component must refuse, not fall back: {:?}",
                    error.code
                );
                let runtimes = service.runtimes.lock().await;
                assert_eq!(runtimes.len(), 2, "the Rust attempt owns its own runtime");
                assert!(
                    runtimes.values().any(|runtime| {
                        runtime.key.language == LanguageKey::TypeScript
                            && runtime.slot.try_lock().map(|slot| slot.active).unwrap_or(false)
                    }),
                    "the TypeScript server must survive a failed Rust activation"
                );
            }
        }

        // Disabling the project retires every language through the cleanup API.
        crate::project_lsp::set_test_enabled(&fixture.paths, false).unwrap();
        service.maintenance(&fixture.paths).await.unwrap();
        assert!(service.runtimes.lock().await.is_empty(), "disable retires both languages");
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::TypeScript)
                .expect("tracked")
                .state,
            SessionState::Dormant
        );
        assert_eq!(
            service
                .lifecycle
                .session(&fixture.root_canonical, Language::Rust)
                .expect("tracked")
                .state,
            SessionState::Dormant
        );
    }

    /// A server that dies out of band is reported stopped and replaced on the
    /// next request instead of being retried against a dead transport.
    ///
    /// The loss is produced by deactivating the runtime behind the service's
    /// back, which is exactly the state a crashed server leaves behind: the
    /// coordinator still believes the session is Running, and the runtime's own
    /// status says it is not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires a real trusted launch context from the agent tool path; the in-module test helper stages no proof"]
    async fn out_of_band_session_loss_is_reported_and_restarted() {
        let Some(state_root) = component_state_root() else {
            eprintln!("skipping: no verified symbol component installation is present");
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        typescript_project(&project);
        let fixture = live_fixture(&project);
        crate::project_lsp::set_test_enabled(&fixture.paths, true).unwrap();
        let service = ProjectLspService::new(state_root);
        let overview = serde_json::json!({
            "queries": [{ "path": project.join("src").join("calculator.ts").to_string_lossy() }]
        });
        service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                overview.clone(),
                SymbolCancellation::new(),
            )
            .await
            .expect("the first request must launch a real server");
        let first_generation = service
            .lifecycle
            .session(&fixture.root_canonical, Language::TypeScript)
            .expect("tracked")
            .generation;

        // Kill the server behind the service's back.
        let runtime = service
            .runtimes
            .lock()
            .await
            .values()
            .next()
            .cloned()
            .expect("a runtime exists");
        runtime.symbols.deactivate().await.unwrap();

        let error = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                overview.clone(),
                SymbolCancellation::new(),
            )
            .await
            .expect_err("a dead server must fail the request, not silently fall back");
        assert_ne!(error.code, SymbolErrorCode::RequestCancelled);
        let snapshot = service
            .lifecycle
            .session(&fixture.root_canonical, Language::TypeScript)
            .expect("tracked");
        assert_eq!(
            snapshot.state,
            SessionState::Dormant,
            "the loss is reported to the coordinator"
        );

        // The next request wakes a fresh generation and serves again.
        let recovered = service
            .run_semantic_request(
                &fixture.paths,
                &fixture.session,
                "get_symbols_overview",
                overview,
                SymbolCancellation::new(),
            )
            .await
            .expect("the next request must restart the server");
        let rendered = serde_json::to_string(&recovered).unwrap();
        assert!(rendered.contains("add"), "restarted server serves: {rendered}");
        let restarted = service
            .lifecycle
            .session(&fixture.root_canonical, Language::TypeScript)
            .expect("tracked");
        assert_eq!(restarted.state, SessionState::Running);
        assert!(
            restarted.generation > first_generation,
            "the restart uses a fresh generation"
        );
    }
}
