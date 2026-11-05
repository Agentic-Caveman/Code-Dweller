use crate::paths::CodeDwellerPaths;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::{fs, io};
use tauri::State;

pub type CommandResult<T> = Result<T, CommandError>;

#[derive(Debug, Serialize)]
#[serde(tag = "code", content = "message", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CommandError {
    VerificationWriteFailed(String),
    EventEmitFailed(String),
    ExecutionLogWriteFailed(String),
    SerializationFailed(String),
    SnapshotFailed(String),
    ModelLoadFailed(String),
    ModelControlFailed(String),
    FrontierProviderFailed(String),
    SubscriptionFailed(String),
    PermissionFailed(String),
    AutonomousFailed(String),
    ToolFailed(String),
    GitFailed(String),
    InferenceFailed(String),
    /// An inference call the provider answered with a status code, or that died
    /// in transport. Separate from `InferenceFailed` so retry policy reads the
    /// status as a number instead of re-parsing the formatted message — where a
    /// reworded error silently turned a deterministic 400 into three retries.
    /// It serializes as its display text, so the wire shape is unchanged.
    InferenceCallFailed(InferenceCallFailure),
    ModelProfileFailed(String),
    EmbeddingFailed(String),
    CompactFailed(String),
    /// The backend reached a safe context boundary and could not reclaim
    /// enough room before the provider hard limit. This is intentionally a
    /// distinct wire code so the UI can suggest `/compact` or a new session
    /// without parsing an inference prose error.
    ContextCapacityExhausted(String),
    /// §14 — a local server failed to start for a memory/resource reason.
    /// Distinct from a generic load failure so the user is told the machine ran
    /// out rather than that something unspecified went wrong.
    LocalModelStartResourceFailure(String),
    /// §14 — a second foreground request was attempted in the same session.
    /// §4.3 allows one at a time per session and many concurrently across
    /// sessions, so this names the session rather than reading as "busy".
    SessionRequestConflict(String),
    /// §14 — an event or command identity does not match its owner. Never
    /// recovered by reassigning it to the visible session (§4.1).
    SessionOwnerMismatch(String),
    /// §14 — a persisted binding's provider is unavailable. §12 preserves the
    /// binding and reports it unavailable rather than silently replacing it.
    ModelProviderDisconnected(String),
    /// §14 — terminal or authoring state could not be saved.
    SessionPersistenceFailed(String),
    /// A local request could not acquire a parallel slot and measured VRAM did
    /// not allow starting another llama-server. This is fail-fast: callers
    /// must not wait behind an unrelated session.
    LocalModelCapacityExhausted(String),
    SessionFailed(String),
    InvalidInput(String),
    /// A session save was rejected because the on-disk revision moved after the
    /// caller read it. Distinct from `SessionFailed` so the frontend can treat a
    /// lost race as a recoverable conflict rather than a write error. Wire code:
    /// SESSION_REVISION_CONFLICT.
    SessionRevisionConflict(String),
    SlashCommandFailed(String),
    BootFailed(String),
    BootstrapFailed(String),
    PreferencesFailed(String),
    KnowledgeFailed(String),
    PulseFailed(String),
    SubAgentFailed(String),
    /// The model-authored delegation request is malformed or names a profile /
    /// semantic requirement the host does not define.
    DelegationContractFailed(String),
    /// The requested soul/profile cannot satisfy the stated semantic
    /// requirements beneath the product matrix and current user manifest.
    DelegationCapabilityMismatch(String),
    /// Delegation could not establish a safe bound target/authority state
    /// before creating a live child run.
    DelegationPreflightFailed(String),
    /// An explicit `isolation: required` delegation could not receive its
    /// private child workspace (four-mode plan §4.5, F2). The message starts
    /// with the stable snake_case code `required_isolation_unavailable: `
    /// followed by the underlying preparation reason. Never a fallback signal:
    /// the delegation fails instead of starting the child in shared mode.
    RequiredIsolationUnavailable(String),
    BrowserFailed(String),
    ConsoleFailed(String),
    MessagingFailed(String),
    DataPortabilityFailed(String),
    SecretVaultFailed(String),
    SecretSessionFailed(String),
    LogsFailed(String),
    ParserProfileFailed(String),
    SoulRegistryFailed(String),
    SkillFailed(String),
    McpFailed(String),
    /// Four-mode workspace policy/assignment refusal (plan §11, F1). The
    /// message starts with a stable snake_case reason code followed by `: `
    /// (e.g. `policy_already_bound: ...`, `future_schema: ...`) so callers can
    /// tell an already-bound or stale-revision refusal from an unresolved
    /// assignment without parsing prose. Never a silent fallback signal.
    WorkspaceAssignmentRefused(String),
}

/// Where an inference call died.
///
/// `Provider` means the request reached the model and was answered with
/// `http_status`. `Transport` means it never got a usable answer. `LocalRequest`
/// means this process refused to send it — a message-ordering violation, a
/// template that cannot be built, a binding that will not assemble. That third
/// case is deterministic by construction: the identical inputs produce the
/// identical refusal, so it must never be classified by reading prose that a
/// copy edit can change.
/// How an inference call failed, as a code rather than as prose. Named for
/// workflow milestones until the workflow was removed; what it classifies is
/// the call, and always was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceFailureCode {
    // Provider and network
    ProviderAuthenticationRejected,
    ProviderRateLimited,
    ProviderRequestRejected,
    ProviderUnavailable,
    ProviderTimeout,
    TransportDisconnected,

    // Local request and runtime
    LocalRequestBuilderFailed,
    BindingContentInvalid,
    RouteUnavailable,
    LocalRuntimeUnavailable,
    LocalRuntimeFault,
    WorkflowContextBudgetExceeded,

    // Model protocol
    ModelProtocolMalformed,
    ModelProtocolEventMismatch,
    ModelProtocolUnauthorizedAction,
    ModelProtocolRevisionMismatch,
    /// A provider pass reused a TERMINAL tool-call identity with different
    /// semantics. Typed so coordinators/UI distinguish it without parsing
    /// prose and recovery policy can never mistake it for transport.
    ModelProtocolToolIdentityConflict,

    // Control & Fallback
    UserCancelled,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferenceCallFailure {
    pub code: InferenceFailureCode,
    pub http_status: Option<u16>,
    pub retry_not_before: Option<chrono::DateTime<chrono::Utc>>,
    pub detail: String,
    pub provenance: Option<InferenceFailureProvenance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceFailureProvenance {
    pub source: String,
    pub stage: String,
    pub provider_code: Option<String>,
    pub response_started: bool,
    pub last_received_event: Option<String>,
    pub locally_cancelled: bool,
}

#[allow(dead_code)]
impl InferenceCallFailure {
    pub fn new(
        code: InferenceFailureCode,
        http_status: Option<u16>,
        retry_not_before: Option<chrono::DateTime<chrono::Utc>>,
        detail: impl Into<String>,
    ) -> CommandError {
        CommandError::InferenceCallFailed(Self {
            code,
            http_status,
            retry_not_before,
            detail: detail.into(),
            provenance: None,
        })
    }

    fn with_provenance(
        code: InferenceFailureCode,
        http_status: Option<u16>,
        retry_not_before: Option<chrono::DateTime<chrono::Utc>>,
        detail: impl Into<String>,
        source: &str,
        stage: &str,
        provider_code: Option<&str>,
    ) -> CommandError {
        Self::with_provenance_state(
            code,
            http_status,
            retry_not_before,
            detail,
            source,
            stage,
            provider_code,
            false,
            None,
            false,
        )
    }

    fn with_provenance_state(
        code: InferenceFailureCode,
        http_status: Option<u16>,
        retry_not_before: Option<chrono::DateTime<chrono::Utc>>,
        detail: impl Into<String>,
        source: &str,
        stage: &str,
        provider_code: Option<&str>,
        response_started: bool,
        last_received_event: Option<&str>,
        locally_cancelled: bool,
    ) -> CommandError {
        CommandError::InferenceCallFailed(Self {
            code,
            http_status,
            retry_not_before,
            detail: detail.into(),
            provenance: Some(InferenceFailureProvenance {
                source: source.to_string(),
                stage: stage.to_string(),
                provider_code: provider_code.map(str::to_string),
                response_started,
                last_received_event: last_received_event.map(str::to_string),
                locally_cancelled,
            }),
        })
    }

    fn with_transport_state(
        stage: &str,
        response_started: bool,
        last_received_event: Option<&str>,
        locally_cancelled: bool,
        detail: impl Into<String>,
    ) -> CommandError {
        CommandError::InferenceCallFailed(Self {
            code: InferenceFailureCode::TransportDisconnected,
            http_status: None,
            retry_not_before: None,
            detail: detail.into(),
            provenance: Some(InferenceFailureProvenance {
                source: "transport".to_string(),
                stage: stage.to_string(),
                provider_code: None,
                response_started,
                last_received_event: last_received_event.map(str::to_string),
                locally_cancelled,
            }),
        })
    }

    pub fn provider(
        status: u16,
        retry_not_before: Option<chrono::DateTime<chrono::Utc>>,
        detail: impl Into<String>,
    ) -> CommandError {
        let code = match status {
            401 | 403 => InferenceFailureCode::ProviderAuthenticationRejected,
            429 => InferenceFailureCode::ProviderRateLimited,
            408 | 504 => InferenceFailureCode::ProviderTimeout,
            500..=599 => InferenceFailureCode::ProviderUnavailable,
            404 => InferenceFailureCode::RouteUnavailable,
            400..=499 => InferenceFailureCode::ProviderRequestRejected,
            _ => InferenceFailureCode::ProviderUnavailable,
        };
        Self::with_provenance_state(
            code,
            Some(status),
            retry_not_before,
            detail,
            "provider_http",
            "response_status",
            None,
            true,
            None,
            false,
        )
    }

    pub fn provider_request(detail: impl Into<String>) -> CommandError {
        Self::new(InferenceFailureCode::ProviderRequestRejected, None, None, detail)
    }

    pub fn transport(detail: impl Into<String>) -> CommandError {
        Self::with_transport_state("unspecified", false, None, false, detail)
    }

    pub fn transport_at(stage: &str, detail: impl Into<String>) -> CommandError {
        Self::with_transport_state(stage, false, None, false, detail)
    }

    pub fn transport_at_with_state(
        stage: &str,
        response_started: bool,
        last_received_event: Option<&str>,
        locally_cancelled: bool,
        detail: impl Into<String>,
    ) -> CommandError {
        Self::with_transport_state(
            stage,
            response_started,
            last_received_event,
            locally_cancelled,
            detail,
        )
    }

    /// Typed, provenance-carrying failure for a provider pass that reused a
    /// TERMINAL tool-call identity with different semantics. The containing
    /// pass is refused; its streamed (uncommitted) output stays evidence-only.
    pub fn tool_identity_conflict(detail: impl Into<String>) -> CommandError {
        Self::with_provenance_state(
            InferenceFailureCode::ModelProtocolToolIdentityConflict,
            None,
            None,
            detail,
            "tool_identity_gate",
            "post_pass_identity_check",
            None,
            true,
            None,
            false,
        )
    }

    pub fn provider_stream_event(
        code: InferenceFailureCode,
        event: &str,
        provider_code: Option<&str>,
        detail: impl Into<String>,
    ) -> CommandError {
        Self::with_provenance_state(
            code,
            None,
            None,
            detail,
            "provider_stream_event",
            event,
            provider_code,
            true,
            Some(event),
            false,
        )
    }

    pub fn authentication(detail: impl Into<String>) -> CommandError {
        Self::new(InferenceFailureCode::ProviderAuthenticationRejected, None, None, detail)
    }

    pub fn local_request(detail: impl Into<String>) -> CommandError {
        Self::new(InferenceFailureCode::LocalRequestBuilderFailed, None, None, detail)
    }

    pub fn binding(detail: impl Into<String>) -> CommandError {
        Self::new(InferenceFailureCode::BindingContentInvalid, None, None, detail)
    }

    pub fn route_unavailable(detail: impl Into<String>) -> CommandError {
        Self::new(InferenceFailureCode::RouteUnavailable, None, None, detail)
    }

    pub fn local_runtime(detail: impl Into<String>) -> CommandError {
        Self::new(InferenceFailureCode::LocalRuntimeFault, None, None, detail)
    }
}

/// Serializes as the display text alone. The typed status is for in-process
/// policy; the renderer has always received a string here and still does.
impl Serialize for InferenceCallFailure {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.detail)
    }
}

impl CommandError {
    /// Whether this error means "the conversation failed to reach disk".
    ///
    /// A revision conflict is deliberately NOT one of these: nothing was lost,
    /// the caller simply raced someone else and needs to re-read. Routing it
    /// through the write-failure notification would tell the user their data
    /// was in danger when the guard had just protected it.
    pub fn is_session_write_failure(&self) -> bool {
        matches!(
            self,
            CommandError::SessionFailed(_) | CommandError::SessionPersistenceFailed(_)
        )
    }

    /// The failure stage recorded in this error's provenance, when it carries
    /// one. Retry policy classifies on this instead of re-parsing prose.
    pub fn provenance_stage(&self) -> Option<&str> {
        match self {
            CommandError::InferenceCallFailed(failure) => {
                failure.provenance.as_ref().map(|provenance| provenance.stage.as_str())
            }
            _ => None,
        }
    }

    /// The last stream event name the provider sent before this error, when
    /// known. Diagnostic only — an event type name, never a resume cursor.
    pub fn provenance_last_received_event(&self) -> Option<&str> {
        match self {
            CommandError::InferenceCallFailed(failure) => failure
                .provenance
                .as_ref()
                .and_then(|provenance| provenance.last_received_event.as_deref()),
            _ => None,
        }
    }
}

impl From<io::Error> for CommandError {
    fn from(error: io::Error) -> Self {
        Self::VerificationWriteFailed(error.to_string())
    }
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Pong(&'static str);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VerificationState<'a> {
    chunk: &'a str,
    command: &'a str,
    result: &'a str,
    typed_error_code: Option<&'a str>,
    invoked_via: &'a str,
    data_root: String,
    timestamp: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelRuntimePaths {
    data_root: String,
    panel_store_path: String,
}

/// Tauri invoke template for V3 commands:
/// 1. Renderer calls a typed wrapper around `invoke()` from @tauri-apps/api/core.
/// 2. Rust command accepts typed inputs and returns `CommandResult<T>`.
/// 3. `CommandError` is serializable and stable; callers branch on `code`.
/// 4. Privileged work stays inside narrow command handlers, never string IPC channels.
#[tauri::command]
pub fn ping(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Pong> {
    write_verification_state(&paths, "pong", None)?;
    Ok(Pong("pong"))
}

#[tauri::command]
pub fn panel_get_runtime_paths(paths: State<'_, CodeDwellerPaths>) -> PanelRuntimePaths {
    PanelRuntimePaths {
        data_root: paths.data_root.to_string_lossy().to_string(),
        panel_store_path: paths
            .config
            .join("panel-state.json")
            .to_string_lossy()
            .to_string(),
    }
}

fn write_verification_state(
    paths: &CodeDwellerPaths,
    result: &'static str,
    typed_error_code: Option<&'static str>,
) -> CommandResult<()> {
    let state = VerificationState {
        chunk: "T-01b",
        command: "ping",
        result,
        typed_error_code,
        invoked_via: "tauri:invoke",
        data_root: paths.data_root.to_string_lossy().to_string(),
        timestamp: Local::now().to_rfc3339(),
    };
    let target = paths.cache.join("verification-state.json");
    fs::write(target, serde_json::to_vec_pretty(&state)?)?;
    Ok(())
}

impl From<serde_json::Error> for CommandError {
    fn from(error: serde_json::Error) -> Self {
        Self::VerificationWriteFailed(error.to_string())
    }
}

impl InferenceFailureCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderAuthenticationRejected => "provider_authentication_rejected",
            Self::ProviderRateLimited => "provider_rate_limited",
            Self::ProviderRequestRejected => "provider_request_rejected",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::ProviderTimeout => "provider_timeout",
            Self::TransportDisconnected => "transport_disconnected",
            Self::LocalRequestBuilderFailed => "local_request_builder_failed",
            Self::BindingContentInvalid => "binding_content_invalid",
            Self::RouteUnavailable => "route_unavailable",
            Self::LocalRuntimeUnavailable => "local_runtime_unavailable",
            Self::LocalRuntimeFault => "local_runtime_fault",
            Self::WorkflowContextBudgetExceeded => "workflow_context_budget_exceeded",
            Self::ModelProtocolMalformed => "model_protocol_malformed",
            Self::ModelProtocolEventMismatch => "model_protocol_event_mismatch",
            Self::ModelProtocolUnauthorizedAction => "model_protocol_unauthorized_action",
            Self::ModelProtocolRevisionMismatch => "model_protocol_revision_mismatch",
            Self::ModelProtocolToolIdentityConflict => "model_protocol_tool_identity_conflict",
            Self::UserCancelled => "user_cancelled",
            Self::Unknown => "unknown",
        }
    }
}

// ---- Additional writable locations (backend-owned) ----
//
// User-selected filesystem capabilities for a workspace. Deliberately NOT
// workspace composition: these never become project roots, never affect
// R/M/Wi, Git integration edges, or workspace ownership. The only writer of
// the store is this backend-owned API — generic renderer saves cannot forge
// an additional writable root.

#[tauri::command]
pub fn additional_writable_locations_list(
    workspace_root: String,
) -> Vec<crate::path_authority::AdditionalWritableRoot> {
    crate::path_authority::list_additional_roots(&workspace_root_id(&workspace_root))
}

#[tauri::command]
pub fn additional_writable_locations_add(
    paths: State<'_, CodeDwellerPaths>,
    workspace_root: String,
    path: String,
) -> Result<crate::path_authority::AdditionalWritableRoot, String> {
    crate::path_authority::add_additional_root(&paths, &workspace_root_id(&workspace_root), &path)
}

#[tauri::command]
pub fn additional_writable_locations_remove(
    paths: State<'_, CodeDwellerPaths>,
    workspace_root: String,
    path: String,
) -> Result<bool, String> {
    crate::path_authority::remove_additional_root(&paths, &workspace_root_id(&workspace_root), &path)
}

/// The workspace binding for an additional-writable-location grant: the same
/// backend-derived id the path gate uses, computed from the workspace root
/// the UI passes. The renderer never sends or forges the id itself.
fn workspace_root_id(workspace_root: &str) -> String {
    crate::tool_loop::project_root_id(std::path::Path::new(workspace_root))
}
