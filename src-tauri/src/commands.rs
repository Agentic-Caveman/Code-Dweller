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
    /// Unified extension registry failures: install/update/uninstall, plugin
    /// validation, skill invocation, always-on toggles. Messages carry the
    /// typed failure layer (download/validation/activation/…) so a partial
    /// install can never read as success.
    ExtensionFailed(String),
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
    /// Provider explicitly says an account/plan allowance is exhausted. A
    /// different model binding is required; ordinary 429 backoff is invalid.
    ProviderQuotaExhausted,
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
    /// Stable provider response codes indicating that waiting/retrying cannot
    /// make this account/model eligible. Never infer exhaustion from HTTP 429.
    pub fn terminal_provider_code(body: &str) -> Option<String> {
        let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
        let error = parsed.get("error").unwrap_or(&parsed);
        for field in ["code", "type"] {
            let Some(code) = error.get(field).and_then(serde_json::Value::as_str) else { continue };
            if matches!(code.to_ascii_lowercase().as_str(),
                "inference_cap_error" | "usage_limit_reached" | "insufficient_quota"
                    | "billing_hard_limit_reached" | "credit_balance_exhausted"
                    | "subscription_exhausted" | "account_disabled"
            ) {
                return Some(code.to_string());
            }
        }
        None
    }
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
            // HTTP 402 is a billing/credit refusal, not a malformed request.
            // Providers need not supply a recognized JSON quota code for a
            // terminal Payment Required response to be classified correctly.
            402 => InferenceFailureCode::ProviderQuotaExhausted,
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

    pub fn provider_quota_exhausted(
        status: u16,
        provider_code: &str,
        detail: impl Into<String>,
    ) -> CommandError {
        Self::provider_quota_exhausted_at(status, provider_code, None, detail)
    }

    pub fn quota_reset_at(body: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
        let details = parsed.get("error").unwrap_or(&parsed);
        let reset = details.get("resets_at").or_else(|| details.get("reset_at"))
            .or_else(|| parsed.get("resets_at")).or_else(|| parsed.get("reset_at"));
        if let Some(timestamp) = reset {
            let raw = timestamp.as_i64().or_else(|| timestamp.as_str()?.parse::<i64>().ok());
            if let Some(raw) = raw {
                let seconds = if raw > 100_000_000_000 { raw / 1000 } else { raw };
                return chrono::DateTime::from_timestamp(seconds, 0);
            }
            if let Some(raw) = timestamp.as_str() {
                return chrono::DateTime::parse_from_rfc3339(raw).ok().map(|time| time.with_timezone(&chrono::Utc));
            }
        }
        let delay = details.get("resets_in_seconds")
            .or_else(|| parsed.get("resets_in_seconds"))
            .and_then(serde_json::Value::as_i64)
            .or_else(|| {
                // Cline Pass reports its weekly reset as "limit resets in 1d 9h".
                let message = details.get("message")?.as_str()?.to_ascii_lowercase();
                let (_, remainder) = message.split_once("limit resets in ")?;
                let mut seconds = 0_i64;
                for part in remainder.split_whitespace().take(4) {
                    let split = part.len().checked_sub(1)?;
                    let (number, unit) = (part.get(..split)?, part.get(split..)?);
                    let amount = number.parse::<i64>().ok()?;
                    seconds = seconds.checked_add(amount.checked_mul(match unit {
                        "d" => 86400, "h" => 3600, "m" => 60, "s" => 1, _ => return None,
                    })?)?;
                }
                Some(seconds)
            })?;
        if !(1..=60 * 60 * 24 * 30).contains(&delay) { return None; }
        Some(chrono::Utc::now() + chrono::Duration::seconds(delay))
    }

    pub fn provider_quota_exhausted_at(
        status: u16,
        provider_code: &str,
        reset_at: Option<chrono::DateTime<chrono::Utc>>,
        detail: impl Into<String>,
    ) -> CommandError {
        Self::with_provenance_state(
            InferenceFailureCode::ProviderQuotaExhausted,
            Some(status),
            reset_at,
            detail,
            "provider_http",
            "response_status",
            Some(provider_code),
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
            Self::ProviderQuotaExhausted => "provider_quota_exhausted",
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

#[cfg(test)]
mod provider_terminal_lane_tests {
    use super::{CommandError, InferenceCallFailure, InferenceFailureCode};

    #[test]
    fn weekly_cline_cap_is_terminal_but_ordinary_429_is_transient() {
        let body = r#"{"error":{"code":"INFERENCE_CAP_ERROR","message":"Error 429: You have reached your weekly Clinepass limit. The limit resets in 1d 9h"}}"#;
        assert_eq!(InferenceCallFailure::terminal_provider_code(body).as_deref(), Some("INFERENCE_CAP_ERROR"));
        assert_eq!(InferenceCallFailure::terminal_provider_code(r#"{"error":{"type":"usage_limit_reached"}}"#).as_deref(), Some("usage_limit_reached"));
        assert!(InferenceCallFailure::terminal_provider_code(r#"{"error":{"type":"rate_limit_exceeded"}}"#).is_none());
        let hard = InferenceCallFailure::provider_quota_exhausted(429, "INFERENCE_CAP_ERROR", "weekly cap");
        assert!(matches!(hard, CommandError::InferenceCallFailed(f) if f.code == InferenceFailureCode::ProviderQuotaExhausted));
        let transient = InferenceCallFailure::provider(429, None, "try again soon");
        assert!(matches!(transient, CommandError::InferenceCallFailed(f) if f.code == InferenceFailureCode::ProviderRateLimited));
    }

    #[test]
    fn http_402_payment_required_is_quota_exhaustion_but_http_400_is_validation() {
        // Grok and other providers can report depleted credits with a plain
        // HTTP 402 even when their JSON code is not in terminal_provider_code.
        let payment = InferenceCallFailure::provider(402, None, "Payment Required: credits exhausted");
        let CommandError::InferenceCallFailed(failure) = payment else { panic!("typed provider error expected") };
        assert_eq!(failure.code, InferenceFailureCode::ProviderQuotaExhausted);
        assert_eq!(failure.http_status, Some(402));
        assert_eq!(failure.provenance.as_ref().map(|p| p.source.as_str()), Some("provider_http"));

        for status in [400, 422] {
            let invalid = InferenceCallFailure::provider(status, None, "invalid request body");
            assert!(matches!(invalid, CommandError::InferenceCallFailed(f)
                if f.code == InferenceFailureCode::ProviderRequestRejected && f.http_status == Some(status)));
        }
        let transient = InferenceCallFailure::provider(429, None, "slow down");
        assert!(matches!(transient, CommandError::InferenceCallFailed(f)
            if f.code == InferenceFailureCode::ProviderRateLimited));
    }

    #[test]
    fn quota_reset_is_parsed_only_from_explicit_provider_reset_metadata() {
        let body = r#"{"error":{"type":"usage_limit_reached","resets_at":1793065054,"resets_in_seconds":9217}}"#;
        assert_eq!(InferenceCallFailure::quota_reset_at(body).unwrap().timestamp(), 1793065054);
        assert_eq!(InferenceCallFailure::quota_reset_at(r#"{"error":{"resets_at":"1793065054000"}}"#).unwrap().timestamp(), 1793065054);
        assert!(InferenceCallFailure::quota_reset_at(r#"{"error":{"type":"rate_limit_exceeded"}}"#).is_none());
        let now = chrono::Utc::now();
        let relative = InferenceCallFailure::quota_reset_at(r#"{"error":{"resets_in_seconds":30}}"#).unwrap();
        assert!(relative >= now + chrono::Duration::seconds(29));
        assert!(relative <= chrono::Utc::now() + chrono::Duration::seconds(31));
        let now = chrono::Utc::now();
        let cline = InferenceCallFailure::quota_reset_at(
            r#"{"error":{"code":"INFERENCE_CAP_ERROR","message":"Error 429: You have reached your weekly Clinepass limit. The limit resets in 1d 9h"}}"#,
        ).unwrap();
        assert!(cline >= now + chrono::Duration::hours(33) - chrono::Duration::seconds(1));
        assert!(cline <= chrono::Utc::now() + chrono::Duration::hours(33) + chrono::Duration::seconds(1));
    }
}

// ---- Additional writable locations (backend-owned) ----
//
// User-selected filesystem capabilities for a Main session. Deliberately NOT
// workspace composition: these never become project roots, never affect
// R/M/Wi, Git integration edges, or workspace ownership. The only writer of
// the store is this backend-owned API — generic renderer saves cannot forge
// an additional writable root. A different session selecting the same project
// does not inherit the grants.

pub(crate) fn verify_writable_locations_owner(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Result<(), String> {
    let state = crate::sessions::read_session_workspace_state(paths, session_id)
        .map_err(|_| "Could not read this session's project settings. Reopen the session and try again.".to_string())?
        .ok_or("Select a project in an existing session before adding write folders.")?;
    if state.session_id != session_id || state.run.is_some() {
        return Err("Only the Main session can manage its write folders.".to_string());
    }
    let Some(root) = state.workspace_root.as_deref() else {
        return Err("Select a project before adding write folders.".to_string());
    };

    // Project selection precedes the first inference turn. A verified, unbound
    // Main may set up its own folder grants without binding the workspace,
    // freezing its policy, or creating an isolated checkout. The authoritative
    // status resolver also recognizes unbound Main isolation as `pre_bind`.
    // Never treat another failure (corrupt policy, custody, stale assignment,
    // or a previously bound owner) as permission to bypass resolution.
    if state.workspace_assignment.is_none() && state.active_takeover_run_id.is_none() {
        if !matches!(state.workspace_selection, Some(crate::sessions::WorkspaceSelection::Project) | None) {
            return Err("Select a project before adding write folders.".to_string());
        }
        if !std::path::Path::new(root).is_dir() {
            return Err("The selected project folder is unavailable. Check the project path before adding write folders.".to_string());
        }
        let status = crate::workspace_assignment::workspace_status_for_session(paths, session_id)
            .map_err(|_| "Could not verify this session's project settings. Check its workspace status before changing write folders.".to_string())?;
        if status.owner_kind == "main_session"
            && status.resolution == "unassigned"
            && status.reason.as_deref() == Some("pre_bind")
            && status.policy.as_ref().is_some_and(|policy| !policy.bound)
        {
            return Ok(());
        }
    }
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|_| "This session's workspace could not be verified. Check its workspace status or recovery details before changing write folders.".to_string())?;
    if assignment.owner_kind != crate::workspace_assignment::AssignmentOwnerKind::MainSession {
        return Err("Only the Main session can manage its write folders.".to_string());
    }
    Ok(())
}

#[tauri::command]
pub fn additional_writable_locations_list(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> Result<Vec<crate::path_authority::AdditionalWritableRoot>, String> {
    verify_writable_locations_owner(&paths, &session_id)?;
    Ok(crate::path_authority::list_additional_roots(&session_id))
}

#[tauri::command]
pub fn additional_writable_locations_add(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    path: String,
) -> Result<crate::path_authority::AdditionalWritableRoot, String> {
    verify_writable_locations_owner(&paths, &session_id)?;
    crate::path_authority::add_additional_root_for_session(&paths, &session_id, &path)
}

#[tauri::command]
pub fn additional_writable_locations_remove(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    path: String,
) -> Result<bool, String> {
    verify_writable_locations_owner(&paths, &session_id)?;
    crate::path_authority::remove_additional_root_for_session(&paths, &session_id, &path)
}

#[cfg(test)]
mod writable_location_owner_tests {
    use super::*;
    use crate::sessions;
    use crate::workspace_assignment::{self, ProjectOperation};
    use serde_json::{json, Value};
    use tempfile::TempDir;

    fn paths(temp: &TempDir) -> CodeDwellerPaths {
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        std::fs::create_dir_all(&paths.source_root).unwrap();
        paths.ensure_directories().unwrap();
        paths
    }

    fn main_with_project(paths: &CodeDwellerPaths, session_id: &str, root: &std::path::Path) {
        std::fs::create_dir_all(root).unwrap();
        sessions::ensure_session(paths, session_id, "Main").unwrap();
        let root = root.to_string_lossy().to_string();
        sessions::set_session_workspace_root_raw(paths, session_id, Some(root.clone())).unwrap();
        sessions::apply_session_root_command(paths, session_id, Some(&root)).unwrap();
    }

    #[test]
    fn selected_project_can_grant_before_first_turn_without_binding_workspace() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        let root = temp.path().join("project");
        let extra = temp.path().join("extra");
        std::fs::create_dir_all(&extra).unwrap();
        let id = "sess-prebind-write-folder";
        main_with_project(&paths, id, &root);
        let before = workspace_assignment::workspace_status_for_session(&paths, id).unwrap();
        assert_eq!(before.resolution, "unassigned");
        assert_eq!(before.reason.as_deref(), Some("pre_bind"));
        assert!(!before.policy.unwrap().bound);

        verify_writable_locations_owner(&paths, id).unwrap();
        crate::path_authority::add_additional_root_for_session(&paths, id, &extra.to_string_lossy()).unwrap();
        let after = workspace_assignment::workspace_status_for_session(&paths, id).unwrap();
        assert!(after.assignment.is_none(), "granting write access must not bind the workspace");
        assert!(!after.policy.unwrap().bound, "policy must remain adjustable before inference");

        workspace_assignment::bind_session_for_project_operation(
            &paths, id, Some(&root.to_string_lossy()), ProjectOperation::MainTurn,
        ).unwrap();
        verify_writable_locations_owner(&paths, id).unwrap();
        let resolved = workspace_assignment::resolve_execution_assignment(&paths, id).unwrap();
        assert_eq!(resolved.owner_session_id, id);
        assert!(crate::path_authority::additional_root_identities_for_session(id).contains(
            &crate::path_authority::canonicalize_user_root(&extra.to_string_lossy()).unwrap(),
        ), "explicitly authorized location remains attached to the Main session after first bind");
    }

    #[test]
    fn isolated_main_can_configure_write_folders_without_preparing_a_checkout() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        let root = temp.path().join("project");
        let id = "sess-prebind-isolated-write-folder";
        main_with_project(&paths, id, &root);
        workspace_assignment::update_session_workspace_policy(&paths, id, 1, true, false).unwrap();
        verify_writable_locations_owner(&paths, id).unwrap();
        let state = sessions::read_session_workspace_state(&paths, id).unwrap().unwrap();
        assert!(state.workspace_assignment.is_none());
        let status = workspace_assignment::workspace_status_for_session(&paths, id).unwrap();
        assert_eq!(status.reason.as_deref(), Some("pre_bind"));
        assert!(!status.policy.unwrap().bound);
    }

    #[test]
    fn rootless_nonexistent_and_delegated_sessions_cannot_manage_write_folders() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        let rootless = "sess-prebind-rootless-write-folder";
        sessions::ensure_session(&paths, rootless, "Main").unwrap();
        assert!(verify_writable_locations_owner(&paths, rootless).is_err());
        assert!(verify_writable_locations_owner(&paths, "sess-does-not-exist").is_err());

        let parent = "sess-prebind-parent-write-folder";
        main_with_project(&paths, parent, &temp.path().join("project"));
        let worker = sessions::create_legacy_run_session_fixture(&paths, parent, "CODING", "test").unwrap();
        let error = verify_writable_locations_owner(&paths, worker.session_id())
            .expect_err("delegated runs never own writable-folder grant controls");
        assert!(error.contains("Main session"), "{error}");
    }

    #[test]
    fn bound_without_assignment_and_corrupt_policy_do_not_gain_prebind_access() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        let id = "sess-prebind-invalid-write-folder";
        main_with_project(&paths, id, &temp.path().join("project"));
        let file = sessions::session_path_for_test(&paths, id);
        let mut session: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        session["workspacePolicy"]["bound"] = json!(true);
        std::fs::write(&file, serde_json::to_vec_pretty(&session).unwrap()).unwrap();
        assert!(verify_writable_locations_owner(&paths, id).is_err(), "bound epoch must not fall back to prebind");

        session["workspacePolicy"]["bound"] = json!(false);
        session["workspacePolicy"]["schema"] = json!(9999);
        std::fs::write(&file, serde_json::to_vec_pretty(&session).unwrap()).unwrap();
        assert!(verify_writable_locations_owner(&paths, id).is_err(), "future policy must fail closed");
    }
}
