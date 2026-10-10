//! SEC-PERSIST-001 (Phase 4): typed host-persistence broker.
//!
//! Host persistence — a scheduled task, a Windows service, a Startup-folder
//! entry, or a Run/RunOnce registry value — is a reboot-surviving change to how
//! the machine starts or runs programs. Phase 3 (`protected_policy.rs`) already
//! keeps an agent-originated raw persistence command from being *silently* let
//! through a standing `host_persistence` allow. Phase 4 replaces the raw-shell
//! approval path entirely with a *typed* broker:
//!
//!   * Persistence is requested as a typed [`PersistenceRequest`] (one of exactly
//!     four [`PersistenceKind`]s) rather than as arbitrary shell text.
//!   * The broker decides ([`decide`]) from the Phase-3 origin model plus the
//!     configured `host_persistence` policy whether to execute, route to explicit
//!     user review, or deny.
//!   * Approved persistence runs through a *broker-owned* executor
//!     ([`plan_execution`] + [`execute_plan`]) that builds the native command from
//!     the typed fields — it never re-enters generic `run_command`, so ordinary
//!     shell approval is never the authority for a persistence change.
//!   * A raw persistence command that arrives through generic shell execution is
//!     converted to a typed review when that conversion is safe and unambiguous
//!     ([`convert_raw_command`]); otherwise it is blocked with a message that
//!     directs the caller to the typed broker. Either way the raw command does
//!     not execute.
//!
//! Forgery hardening mirrors SEC-ORIGIN-001: a [`PersistenceRequest`] carries no
//! origin field, so a renderer/model payload cannot label itself
//! `UserApprovedBroker`. The user-approved origin is established only by the
//! backend when a pending review is actually approved through the trusted resolve
//! command.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, State};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::commands::{CommandError, CommandResult};
use crate::execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType};
use crate::paths::CodeDwellerPaths;
use crate::protected_boundary::ClassifiedAction;
use crate::protected_policy::{self, ActionOrigin, ProtectedPolicy};
use crate::secret_egress::EgressProxyState;
use crate::session_attention::{self, AttentionKind, AttentionRecord};
use crate::session_identity::OwnerIdentity;

/// The classifier `matched_boundary` that means "host persistence". The raw-shell
/// interception in `tools.rs` keys on this so any command the classifier already
/// flags as persistence is taken off the ordinary shell path.
pub const HOST_PERSISTENCE_BOUNDARY: &str = "host-persistence";

/// The four — and only four — supported typed persistence kinds. No kind beyond
/// these is accepted (Phase 4 scope); `serde` renders them in the kebab-case form
/// used on the wire and in audit records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PersistenceKind {
    ScheduledTask,
    Service,
    StartupEntry,
    RegistryRun,
}

impl PersistenceKind {
    /// Stable audit/wire string, identical to the `serde` representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScheduledTask => "scheduled-task",
            Self::Service => "service",
            Self::StartupEntry => "startup-entry",
            Self::RegistryRun => "registry-run",
        }
    }

    /// Plain-language label shown to a human in the review prompt.
    pub fn label(self) -> &'static str {
        match self {
            Self::ScheduledTask => "Scheduled task",
            Self::Service => "Windows service",
            Self::StartupEntry => "Startup-folder entry",
            Self::RegistryRun => "Run/RunOnce registry entry",
        }
    }
}

/// A typed persistence request. Deliberately carries no `origin` field: provenance
/// is resolved by trusted backend code, never taken from the wire (SEC-ORIGIN-001
/// forgery hardening). Unknown wire fields are ignored by `serde`, so a payload
/// that tries to smuggle an `"origin"` value is silently dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceRequest {
    pub kind: PersistenceKind,
    /// Identifier for the task/service/startup file/registry value.
    #[serde(default)]
    pub name: String,
    /// The executable or command line the persistence will run at start/logon.
    #[serde(default)]
    pub command: String,
    /// Optional schedule trigger for a scheduled task (e.g. `onlogon`, `onstart`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// Kind-specific location: the registry hive\key for `registry-run`, or the
    /// startup file name for `startup-entry`. Optional; a sensible default is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Why the persistence is requested (user/model rationale, or the raw command
    /// text when this request was converted from a shell attempt).
    #[serde(default)]
    pub justification: String,
}

/// Default user-scope Run key used when a `registry-run` request omits a location.
const DEFAULT_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// The broker's disposition for a typed request, mirroring the Phase-3 policy
/// vocabulary: execute through the broker-owned path, route to explicit user
/// review, or deny outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerDisposition {
    /// Run through the broker-owned executor now (no further prompt).
    Execute,
    /// Hold for explicit user review; never auto-executed.
    PendingUserReview,
    /// Denied by the configured `always_deny` policy.
    Denied,
}

impl BrokerDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Execute => "execute",
            Self::PendingUserReview => "pending_user_review",
            Self::Denied => "denied",
        }
    }

    /// Action-log decision verb, aligned with the existing action-log vocabulary.
    pub fn log_decision(self) -> &'static str {
        match self {
            Self::Execute => "allowed",
            Self::PendingUserReview => "escalated",
            Self::Denied => "blocked",
        }
    }
}

/// Decide the broker disposition for a typed request from its provenance and the
/// configured `host_persistence` policy. This is the single Phase-4 policy point.
///
/// Rules (origin first, then policy):
///   * `UserApprovedBroker` — a completed explicit approval — always executes.
///     Re-checking policy here would be the "hidden second authorization layer"
///     the plan forbids, so an approved request is never rejected again.
///   * `always_deny` denies every other origin (a configured user choice).
///   * A direct user gesture (`UserUi`) follows the configured policy:
///     `always_allow` executes; `prompt`/`read_only` route to review.
///   * Any agent origin always routes to explicit review and is never silently
///     allowed, regardless of a standing `always_allow`.
pub fn decide(origin: ActionOrigin, policy: ProtectedPolicy) -> BrokerDisposition {
    if origin == ActionOrigin::UserApprovedBroker {
        return BrokerDisposition::Execute;
    }
    if policy == ProtectedPolicy::AlwaysDeny {
        return BrokerDisposition::Denied;
    }
    if origin.is_user_originated() {
        // UserUi: a direct gesture follows the configured policy.
        match policy {
            ProtectedPolicy::AlwaysAllow => BrokerDisposition::Execute,
            _ => BrokerDisposition::PendingUserReview,
        }
    } else {
        // Agent / autonomous: explicit review, never a silent allow.
        BrokerDisposition::PendingUserReview
    }
}

/// True when a classified action is a host-persistence boundary (and not the hard
/// deny). The `tools.rs` interception uses this to pull a `run_command` off the
/// ordinary shell path.
pub fn is_host_persistence(classified: &ClassifiedAction) -> bool {
    !classified.hard_deny
        && classified.matched_boundary.as_deref() == Some(HOST_PERSISTENCE_BOUNDARY)
}

/// Outcome of trying to convert a raw shell command into a typed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawPersistenceOutcome {
    /// The command maps unambiguously to a typed request (still subject to review).
    Convert(PersistenceRequest),
    /// The command is persistence but cannot be safely typed; block it and direct
    /// the caller to the typed broker. Carries a plain-language reason.
    Block(String),
}

/// Message returned to the model when a raw persistence command is blocked.
pub const RAW_BLOCK_INSTRUCTION: &str =
    "Raw host-persistence commands do not execute through ordinary shell approval. \
Submit this as a typed persistence request (scheduled-task, service, startup-entry, \
or registry-run) through the host-persistence broker so the user can review the \
exact kind and details before approval.";

/// Convert a raw shell command (already classified as host-persistence) into a
/// typed request when the kind is unambiguous, otherwise block. Conservative by
/// design: it recognises the four supported surfaces and leaves obfuscated /
/// ambiguous forms to be blocked (deeper shell-variant handling is Phase 5).
pub fn convert_raw_command(command: &str) -> RawPersistenceOutcome {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return RawPersistenceOutcome::Block("empty command".to_string());
    }
    match infer_kind(trimmed) {
        Some(kind) => RawPersistenceOutcome::Convert(extract_request(kind, trimmed)),
        None => RawPersistenceOutcome::Block(
            "persistence command did not map to a supported typed kind".to_string(),
        ),
    }
}

/// Infer the typed kind from a raw command. Returns `None` for persistence that
/// does not map cleanly to one of the four kinds (e.g. a non-Run registry write,
/// or a service *mutation* rather than creation).
fn infer_kind(command: &str) -> Option<PersistenceKind> {
    let c = command.to_ascii_lowercase();
    if c.contains("schtasks")
        || c.contains("register-scheduledtask")
        || c.contains("new-scheduledtask")
    {
        return Some(PersistenceKind::ScheduledTask);
    }
    if c.contains("sc create") || c.contains("sc.exe create") || c.contains("new-service") {
        return Some(PersistenceKind::Service);
    }
    let touches_registry = c.contains("reg add")
        || c.contains("reg.exe add")
        || c.contains("set-itemproperty")
        || c.contains("new-itemproperty");
    let is_run_key = c.contains("currentversion\\run") || c.contains("runonce");
    if touches_registry && is_run_key {
        return Some(PersistenceKind::RegistryRun);
    }
    if c.contains("shell:startup") || c.contains("\\startup") {
        return Some(PersistenceKind::StartupEntry);
    }
    None
}

/// Best-effort extraction of typed fields from a raw command. The kind is the
/// unambiguous part; field extraction is heuristic and the raw command is always
/// preserved in `justification` so the review shows the full original intent.
fn extract_request(kind: PersistenceKind, command: &str) -> PersistenceRequest {
    let tokens = tokenize(command);
    let (name, run, trigger, location) = match kind {
        PersistenceKind::ScheduledTask => (
            flag_value(&tokens, "/tn"),
            flag_value(&tokens, "/tr"),
            flag_value(&tokens, "/sc"),
            None,
        ),
        PersistenceKind::Service => (
            token_after(&tokens, "create"),
            flag_value_with_eq(&tokens, "binpath"),
            None,
            None,
        ),
        PersistenceKind::RegistryRun => (
            flag_value(&tokens, "/v"),
            flag_value(&tokens, "/d"),
            None,
            registry_key_token(&tokens),
        ),
        PersistenceKind::StartupEntry => (None, None, None, startup_path_token(&tokens)),
    };
    PersistenceRequest {
        kind,
        name: name.unwrap_or_default(),
        command: run.unwrap_or_default(),
        trigger,
        location,
        justification: command.to_string(),
    }
}

/// Quote-aware tokenizer for a raw persistence command. A naive
/// `split_whitespace` shatters a quoted `/TN "Task Name With Spaces"` or a
/// `/TR "cmd.exe /c echo hello >> E:\path with spaces\out.txt"` into useless
/// fragments — which is exactly what made an approved scheduled task carry a
/// truncated name/action. This splits on whitespace *outside* quotes, supports
/// double, single, and backtick quoting (mirroring the Electron reference
/// tokenizer), fuses adjacent quoted/unquoted segments into one shell-like
/// token, and strips the wrapping quote characters from the result.
///
/// Backslash is treated as an ORDINARY, LITERAL character — never an escape —
/// in every state (quoted, unquoted, inside or outside spaces). This is
/// deliberate and load-bearing on Windows: a value like
/// `E:\.codedweller\logs\out.txt` must round-trip byte-for-byte. Introducing
/// `\`-escape handling here would silently corrupt Windows paths (the C2
/// regression: `E:\.codedweller` becoming `E:.codedweller`). Only the quote
/// characters above are special.
fn tokenize(command: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    for ch in command.chars() {
        match quote {
            Some(active) => {
                if ch == active {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' || ch == '`' {
                    // Open a quoted segment; the quote char itself is dropped and
                    // the (possibly empty) segment still counts as a token.
                    quote = Some(ch);
                    in_token = true;
                } else if ch.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

/// Value following a `--flag value` style argument (case-insensitive flag).
fn flag_value(tokens: &[String], flag: &str) -> Option<String> {
    tokens
        .iter()
        .position(|token| token.eq_ignore_ascii_case(flag))
        .and_then(|index| tokens.get(index + 1))
        .map(|value| unquote(value))
        .filter(|value| !value.is_empty())
}

/// The first token after a literal token (e.g. the service name after `create`).
fn token_after(tokens: &[String], anchor: &str) -> Option<String> {
    tokens
        .iter()
        .position(|token| token.eq_ignore_ascii_case(anchor))
        .and_then(|index| tokens.get(index + 1))
        .map(|value| unquote(value))
        .filter(|value| !value.is_empty())
}

/// Value of a `key= value` or `key=value` argument (e.g. `binPath=`), tolerating
/// the space Windows `sc` allows after the `=`.
fn flag_value_with_eq(tokens: &[String], key: &str) -> Option<String> {
    for (index, token) in tokens.iter().enumerate() {
        let lower = token.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix(key) {
            if rest == "=" || rest.is_empty() {
                // `binPath=` or `binPath` followed by the value in the next token.
                if let Some(next) = tokens.get(index + 1) {
                    let value = unquote(next);
                    if !value.is_empty() {
                        return Some(value);
                    }
                }
            } else if let Some(value) = rest.strip_prefix('=') {
                // `binPath=value` glued together.
                let value = unquote(value);
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }
    None
}

/// The registry hive\key token in a `reg add`/`*-ItemProperty` command.
fn registry_key_token(tokens: &[String]) -> Option<String> {
    tokens.iter().map(|token| unquote(token)).find(|token| {
        let lower = token.to_ascii_lowercase();
        lower.contains("currentversion\\run") || lower.contains("runonce")
    })
}

/// The startup path/token in a startup-folder command.
fn startup_path_token(tokens: &[String]) -> Option<String> {
    tokens.iter().map(|token| unquote(token)).find(|token| {
        let lower = token.to_ascii_lowercase();
        lower.contains("\\startup") || lower.contains("shell:startup")
    })
}

/// Strip surrounding quotes and trailing punctuation from a token.
fn unquote(value: &str) -> String {
    value
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\''))
        .trim_end_matches(|c| matches!(c, ';' | ','))
        .to_string()
}

/// A concrete, broker-owned execution plan derived from a typed request. Built
/// from typed fields only — never from arbitrary shell text — so the broker, not
/// ordinary shell approval, is the authority for what runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistencePlan {
    /// Spawn a native persistence tool directly (`schtasks`, `sc`, `reg`).
    Process { program: String, args: Vec<String> },
    /// Write a small launcher into the user's Startup folder.
    StartupFile { file_name: String, command: String },
}

/// Build the broker-owned execution plan for an approved request. Returns `Err`
/// when required typed fields are missing, so an empty/unparsed request never
/// silently produces a malformed OS change.
pub fn plan_execution(req: &PersistenceRequest) -> Result<PersistencePlan, String> {
    let name = req.name.trim();
    let command = req.command.trim();
    match req.kind {
        PersistenceKind::ScheduledTask => {
            require(name, "scheduled task name")?;
            require(command, "scheduled task command (/tr)")?;
            let trigger = req.trigger.as_deref().unwrap_or("onlogon").to_string();
            Ok(PersistencePlan::Process {
                program: "schtasks".to_string(),
                args: vec![
                    "/create".to_string(),
                    "/tn".to_string(),
                    name.to_string(),
                    "/tr".to_string(),
                    command.to_string(),
                    "/sc".to_string(),
                    trigger,
                    "/f".to_string(),
                ],
            })
        }
        PersistenceKind::Service => {
            require(name, "service name")?;
            require(command, "service binary path")?;
            Ok(PersistencePlan::Process {
                program: "sc".to_string(),
                args: vec![
                    "create".to_string(),
                    name.to_string(),
                    "binPath=".to_string(),
                    command.to_string(),
                ],
            })
        }
        PersistenceKind::RegistryRun => {
            require(name, "registry value name")?;
            require(command, "registry value data")?;
            let key = req
                .location
                .as_deref()
                .unwrap_or(DEFAULT_RUN_KEY)
                .to_string();
            Ok(PersistencePlan::Process {
                program: "reg".to_string(),
                args: vec![
                    "add".to_string(),
                    key,
                    "/v".to_string(),
                    name.to_string(),
                    "/t".to_string(),
                    "REG_SZ".to_string(),
                    "/d".to_string(),
                    command.to_string(),
                    "/f".to_string(),
                ],
            })
        }
        PersistenceKind::StartupEntry => {
            require(command, "startup command")?;
            let file_name = req
                .location
                .as_deref()
                .map(str::to_string)
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| {
                    let stem = if name.is_empty() {
                        "code-dweller"
                    } else {
                        name
                    };
                    format!("{stem}.cmd")
                });
            Ok(PersistencePlan::StartupFile {
                file_name: sanitize_file_name(&file_name),
                command: command.to_string(),
            })
        }
    }
}

fn require(value: &str, what: &str) -> Result<(), String> {
    if value.is_empty() {
        Err(format!("missing {what}"))
    } else {
        Ok(())
    }
}

/// Reduce a startup file name to a bare, single-segment file name so a request
/// cannot redirect the write outside the Startup folder.
fn sanitize_file_name(name: &str) -> String {
    name.rsplit(|c| matches!(c, '/' | '\\'))
        .next()
        .unwrap_or(name)
        .trim()
        .to_string()
}

/// Result of running a broker-owned execution plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistenceExecResult {
    pub ok: bool,
    pub detail: String,
    pub exit_code: Option<i32>,
}

/// Execute an approved plan through the broker-owned path. This deliberately does
/// NOT go through `run_command`: it spawns the native tool / writes the startup
/// file directly, so the broker approval — not generic shell permission — is the
/// authority. The egress proxy env is injected just like ordinary subprocesses.
pub async fn execute_plan(
    plan: &PersistencePlan,
    proxy_env: Vec<(String, String)>,
) -> PersistenceExecResult {
    match plan {
        PersistencePlan::Process { program, args } => {
            let mut command = tokio::process::Command::new(program);
            crate::windows_spawn::mark_tokio_no_window(&mut command);
            match command
                .args(args)
                .envs(proxy_env)
                .output()
                .await
            {
                Ok(output) => {
                    let code = output.status.code();
                    if output.status.success() {
                        PersistenceExecResult {
                            ok: true,
                            detail: format!("{program} succeeded"),
                            exit_code: code,
                        }
                    } else {
                        PersistenceExecResult {
                            ok: false,
                            detail: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                            exit_code: code,
                        }
                    }
                }
                Err(error) => PersistenceExecResult {
                    ok: false,
                    detail: format!("failed to spawn {program}: {error}"),
                    exit_code: None,
                },
            }
        }
        PersistencePlan::StartupFile { file_name, command } => match startup_dir() {
            Some(dir) => {
                if let Err(error) = std::fs::create_dir_all(&dir) {
                    return PersistenceExecResult {
                        ok: false,
                        detail: format!("create startup dir: {error}"),
                        exit_code: None,
                    };
                }
                let path = dir.join(file_name);
                match std::fs::write(&path, format!("@echo off\r\n{command}\r\n")) {
                    Ok(()) => PersistenceExecResult {
                        ok: true,
                        detail: format!("wrote {}", path.display()),
                        exit_code: Some(0),
                    },
                    Err(error) => PersistenceExecResult {
                        ok: false,
                        detail: format!("write startup file: {error}"),
                        exit_code: None,
                    },
                }
            }
            None => PersistenceExecResult {
                ok: false,
                detail: "could not resolve the user Startup folder".to_string(),
                exit_code: None,
            },
        },
    }
}

/// Resolve the current user's Startup folder from the environment.
fn startup_dir() -> Option<std::path::PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        std::path::PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup"),
    )
}

// --- audit payloads ---------------------------------------------------------

/// Pure builder for the `persistenceRequested` audit/event payload so the record
/// contract (kind, origin, decision, target) is unit-testable without an
/// AppHandle. Records the typed request, its provenance, the broker disposition,
/// and a reason — everything a reviewer/audit reader needs.
pub fn requested_event_payload(
    request_id: &str,
    req: &PersistenceRequest,
    origin: ActionOrigin,
    disposition: BrokerDisposition,
    reason: &str,
) -> Value {
    json!({
        "requestId": request_id,
        "persistenceType": req.kind.as_str(),
        "kind": req.kind.as_str(),
        "kindLabel": req.kind.label(),
        // SEC-ORIGIN-001: provenance on every broker record.
        "origin": origin.as_str(),
        "decision": disposition.log_decision(),
        "disposition": disposition.as_str(),
        "name": req.name,
        "target": req.command,
        "trigger": req.trigger,
        "location": req.location,
        "justification": req.justification,
        "reason": reason,
        "timestamp": chrono::Local::now().to_rfc3339(),
    })
}

/// Pure builder for the `persistenceResolved` audit/event payload: the approval
/// decision plus the broker-owned execution result and any failure reason.
pub fn resolved_event_payload(
    request_id: &str,
    req: &PersistenceRequest,
    origin: ActionOrigin,
    approved: bool,
    exec: Option<&PersistenceExecResult>,
) -> Value {
    json!({
        "requestId": request_id,
        "persistenceType": req.kind.as_str(),
        "kind": req.kind.as_str(),
        "origin": origin.as_str(),
        "decision": if approved { "allowed" } else { "denied" },
        "approved": approved,
        "executed": exec.is_some(),
        "result": exec.map(|result| if result.ok { "success" } else { "failed" }),
        "exitCode": exec.and_then(|result| result.exit_code),
        "failureReason": exec.and_then(|result| {
            if result.ok { None } else { Some(result.detail.clone()) }
        }),
        "timestamp": chrono::Local::now().to_rfc3339(),
    })
}

// --- pending-review registry ------------------------------------------------

/// A persistence request held for explicit user review.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPersistence {
    pub request_id: String,
    pub session_id: Option<String>,
    #[serde(flatten)]
    pub request: PersistenceRequest,
    pub origin: String,
    pub created_at: String,
}

/// Backend-owned registry of persistence requests awaiting user review. Kept free
/// of any wire-settable origin so a pending entry's provenance is always the one
/// the backend recorded.
/// Terminal outcome of a persistence review, delivered to a blocked interception
/// so it reports the real approve/deny decision to the agent instead of a stale
/// `pending_user_review` disposition.
#[derive(Debug, Clone)]
pub struct PersistenceOutcome {
    pub approved: bool,
    pub ok: bool,
    pub detail: String,
}

/// A parked interception: the responder that wakes it, plus the generation
/// `request_id` it belongs to so a stopped generation can release it
/// ([`HostPersistenceState::cancel_request`]), mirroring the tool-permission gate.
struct PersistenceWaiter {
    generation_id: Option<String>,
    responder: oneshot::Sender<PersistenceOutcome>,
}

#[derive(Default)]
pub struct HostPersistenceState {
    pending: Mutex<Vec<PendingPersistence>>,
    /// Blocking waiters keyed by persistence request id. A raw-shell interception
    /// that routes to review parks here until [`HostPersistenceState::signal`]
    /// delivers the resolved outcome (or the await times out). The typed-entry
    /// path ([`host_persistence_request`]) registers no waiter and is unaffected.
    waiters: Mutex<HashMap<String, PersistenceWaiter>>,
}

impl HostPersistenceState {
    /// Record a request for review and return its registry id.
    pub fn register(
        &self,
        request_id: String,
        request: PersistenceRequest,
        origin: ActionOrigin,
        session_id: Option<String>,
    ) {
        let mut pending = self.pending.lock().unwrap();
        pending.push(PendingPersistence {
            request_id,
            session_id,
            request,
            origin: origin.as_str().to_string(),
            created_at: chrono::Local::now().to_rfc3339(),
        });
    }

    pub fn list_for_session(&self, session_id: Option<&str>) -> Vec<PendingPersistence> {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| same_session(entry.session_id.as_deref(), session_id))
            .cloned()
            .collect()
    }

    /// Snapshot a pending request by id *without* consuming it. The resolve path
    /// peeks before executing so a plan/execution failure can leave the request
    /// pending and retryable instead of vanishing on the first failed approval.
    pub fn get(&self, request_id: &str) -> Option<PendingPersistence> {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.request_id == request_id)
            .cloned()
    }

    pub fn owner_matches(&self, request_id: &str, session_id: Option<&str>) -> Option<bool> {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.request_id == request_id)
            .map(|entry| same_session(entry.session_id.as_deref(), session_id))
    }

    /// Remove and return a pending request by id (consumed on resolution).
    pub fn take(&self, request_id: &str) -> Option<PendingPersistence> {
        let mut pending = self.pending.lock().unwrap();
        pending
            .iter()
            .position(|entry| entry.request_id == request_id)
            .map(|index| pending.remove(index))
    }

    /// Register a blocking waiter for a pending review and return the receiver the
    /// intercepted tool call awaits. Resolving the review (via
    /// [`host_persistence_resolve`]) signals this so the agent sees the real
    /// approve/deny outcome rather than a stale pending disposition.
    pub fn register_waiter(
        &self,
        request_id: String,
        generation_id: Option<String>,
    ) -> oneshot::Receiver<PersistenceOutcome> {
        let (responder, receiver) = oneshot::channel();
        self.waiters.lock().unwrap().insert(
            request_id,
            PersistenceWaiter {
                generation_id,
                responder,
            },
        );
        receiver
    }

    /// Wake a blocked interception with the terminal outcome of its review. A
    /// missing waiter (typed-entry path, an already timed-out call, or a cancelled
    /// generation) is a no-op.
    pub fn signal(&self, request_id: &str, outcome: PersistenceOutcome) {
        if let Some(waiter) = self.waiters.lock().unwrap().remove(request_id) {
            let _ = waiter.responder.send(outcome);
        }
    }

    /// Drop a waiter without resolving it (timeout / dropped-responder cleanup).
    pub fn remove_waiter(&self, request_id: &str) {
        self.waiters.lock().unwrap().remove(request_id);
    }

    /// Release every waiter tied to a stopped generation. Dropping the responder
    /// both wakes any still-parked interception (its receiver resolves to an
    /// error, falling back to the pending result) and frees the map entry so a
    /// cancelled-without-resolve review cannot orphan a sender. Returns the number
    /// released. Mirrors `PendingToolPermissions::cancel_request`.
    pub fn cancel_request(&self, generation_id: &str) -> usize {
        let mut waiters = self.waiters.lock().unwrap();
        let ids: Vec<String> = waiters
            .iter()
            .filter(|(_, waiter)| waiter.generation_id.as_deref() == Some(generation_id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            waiters.remove(id);
        }
        ids.len()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.pending.lock().unwrap().len()
    }
}

fn normalized_session_id(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn same_session(expected: Option<&str>, requested: Option<&str>) -> bool {
    normalized_session_id(expected) == normalized_session_id(requested)
}

fn persistence_attention_id(request_id: &str) -> String {
    format!("permission-required:{request_id}")
}

fn append_persistence_attention(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    request_id: &str,
    request: &PersistenceRequest,
    reason: &str,
) {
    let Some(session_id) = normalized_session_id(session_id) else {
        return;
    };
    let record = AttentionRecord {
        attention_id: persistence_attention_id(request_id),
        owner: OwnerIdentity {
            session_id: session_id.to_string(),
            project_id: None,
            request_id: Some(request_id.to_string()),
            run_id: Some(request_id.to_string()),
            subagent_id: None,
            server_id: None,
            parent_session_id: None,
        },
        kind: AttentionKind::PermissionRequired,
        title: "Permission required".to_string(),
        body_preview: format!("{} requires approval. {reason}", request.kind.label()),
        target_panel: Some("chat".to_string()),
        created_at: chrono::Local::now().to_rfc3339(),
        read_at: None,
        resolved_at: None,
    };
    match session_attention::append_attention_with_status(paths, record) {
        Ok((record, true)) => {
            if let Err(error) = crate::session_attention::emit_session_attention_updated(app, &record) {
                eprintln!("[host-persistence] attention event failed: {error:?}");
            }
        }
        Ok((_record, false)) => {}
        Err(error) => eprintln!("[host-persistence] attention persistence failed: {error:?}"),
    }
}

fn resolve_persistence_attention(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    request_id: &str,
) {
    let Some(session_id) = normalized_session_id(session_id) else {
        return;
    };
    match session_attention::resolve_attention_with_record(
        paths,
        session_id,
        &persistence_attention_id(request_id),
    ) {
        Ok(Some(record)) => {
            if let Err(error) = crate::session_attention::emit_session_attention_updated(app, &record) {
                eprintln!("[host-persistence] resolved attention event failed: {error:?}");
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("[host-persistence] attention resolution failed: {error:?}"),
    }
}

/// Await a registered persistence waiter, applying the abandoned-review timeout.
/// On timeout or a dropped responder the waiter is cleaned up and `None` is
/// returned so the interception never hangs.
pub async fn await_persistence_decision(
    state: &HostPersistenceState,
    request_id: &str,
    receiver: oneshot::Receiver<PersistenceOutcome>,
    timeout: Duration,
) -> Option<PersistenceOutcome> {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(outcome)) => Some(outcome),
        Ok(Err(_)) | Err(_) => {
            state.remove_waiter(request_id);
            None
        }
    }
}

// --- view types -------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceDecisionView {
    pub request_id: String,
    pub kind: String,
    pub disposition: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceResolveView {
    pub request_id: String,
    pub approved: bool,
    pub executed: bool,
    pub ok: bool,
    pub detail: String,
}

// --- Tauri commands ---------------------------------------------------------

/// Reason strings used in broker records, kept stable for audit.
fn disposition_reason(disposition: BrokerDisposition, origin: ActionOrigin) -> String {
    match disposition {
        BrokerDisposition::Execute => {
            "User-originated persistence under the configured policy — broker executes.".to_string()
        }
        BrokerDisposition::PendingUserReview if origin.is_agent_originated() => {
            "Agent-originated persistence always routes to explicit user review.".to_string()
        }
        BrokerDisposition::PendingUserReview => {
            "Persistence routed to explicit user review per policy.".to_string()
        }
        BrokerDisposition::Denied => {
            "Persistence denied by the configured host_persistence policy (always deny)."
                .to_string()
        }
    }
}

/// Typed broker entry: submit a typed persistence request. Provenance is resolved
/// by the backend (defaulting to an agent origin — a Tauri command cannot prove a
/// fresh user gesture, mirroring `tools_execute_call`), so an agent path routes to
/// review and an `always_deny` policy denies. Execution of a reviewed request
/// happens via [`host_persistence_resolve`] once the user approves.
#[tauri::command]
pub fn host_persistence_request(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, HostPersistenceState>,
    request: PersistenceRequest,
    session_id: Option<String>,
) -> CommandResult<PersistenceDecisionView> {
    let paths = paths.inner();
    // SEC-ORIGIN-001: the wire cannot declare a user origin; resolve to an agent
    // origin (the fail-safe) unless trusted backend code says otherwise.
    let origin = ActionOrigin::default();
    let policy = protected_policy::host_persistence_policy(paths)?;
    let disposition = decide(origin, policy);
    let request_id = format!("persist-{}", Uuid::new_v4());
    let reason = disposition_reason(disposition, origin);

    let mut requested_payload = requested_event_payload(&request_id, &request, origin, disposition, &reason);
    if let Some(object) = requested_payload.as_object_mut() {
        object.insert("sessionId".to_string(), json!(session_id));
    }
    let _ = emit_execution_event(
        &app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::PersistenceRequested,
            payload: requested_payload,
        },
    );

    if disposition == BrokerDisposition::PendingUserReview {
        state.register(request_id.clone(), request.clone(), origin, session_id.clone());
        append_persistence_attention(
            &app,
            paths,
            session_id.as_deref(),
            &request_id,
            &request,
            &reason,
        );
    }

    Ok(PersistenceDecisionView {
        request_id,
        kind: request.kind.as_str().to_string(),
        disposition: disposition.as_str().to_string(),
        reason,
    })
}

/// List persistence requests awaiting user review (for the review UI).
#[tauri::command]
pub fn host_persistence_list_pending(
    state: State<'_, HostPersistenceState>,
    session_id: Option<String>,
) -> CommandResult<Vec<PendingPersistence>> {
    Ok(state.list_for_session(session_id.as_deref()))
}

/// Resolve a pending persistence review. This is the trusted approval channel: an
/// approval establishes the `UserApprovedBroker` origin (never taken from the
/// wire) and runs the broker-owned executor. There is no second policy veto after
/// approval — the approval is the authority.
#[tauri::command]
pub async fn host_persistence_resolve(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, HostPersistenceState>,
    egress: State<'_, EgressProxyState>,
    request_id: String,
    approved: bool,
    session_id: Option<String>,
) -> CommandResult<PersistenceResolveView> {
    let paths = paths.inner();

    if state.owner_matches(&request_id, session_id.as_deref()) == Some(false) {
        return Err(CommandError::PermissionFailed(
            "persistence request belongs to a different session".to_string(),
        ));
    }

    // Denial is terminal: consume the pending request and record the decision.
    if !approved {
        let Some(entry) = state.take(&request_id) else {
            return Err(CommandError::PermissionFailed(format!(
                "no pending persistence request: {request_id}"
            )));
        };
        let request = entry.request;
        let entry_session_id = entry.session_id;
        let mut resolved_payload = resolved_event_payload(
            &request_id,
            &request,
            ActionOrigin::UserApprovedBroker,
            false,
            None,
        );
        if let Some(object) = resolved_payload.as_object_mut() {
            object.insert("sessionId".to_string(), json!(entry_session_id));
        }
        let _ = emit_execution_event(
            &app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PersistenceResolved,
                payload: resolved_payload,
            },
        );
        resolve_persistence_attention(&app, paths, session_id.as_deref(), &request_id);
        let detail = "User denied the persistence request.".to_string();
        // Wake any blocked interception so the agent reports the denial.
        state.signal(
            &request_id,
            PersistenceOutcome {
                approved: false,
                ok: false,
                detail: detail.clone(),
            },
        );
        return Ok(PersistenceResolveView {
            request_id,
            approved: false,
            executed: false,
            ok: false,
            detail,
        });
    }

    // Approved: peek the pending request WITHOUT consuming it. A plan-build or
    // execution failure then leaves the request pending so the user sees the
    // failure and can retry; the request is consumed only after a successful
    // broker-owned execution, so a success can never run twice.
    let Some(entry) = state.get(&request_id) else {
        return Err(CommandError::PermissionFailed(format!(
            "no pending persistence request: {request_id}"
        )));
    };
    let request = entry.request;
    let entry_session_id = entry.session_id.clone();

    // Helper to emit the resolved record and return a structured view. A failed
    // plan/execution returns `ok: false` (not an IPC rejection) so the frontend
    // reliably receives the failure detail instead of an unhandled throw.
    let emit_and_view = |exec: &PersistenceExecResult, executed: bool| {
        let mut resolved_payload = resolved_event_payload(
            &request_id,
            &request,
            ActionOrigin::UserApprovedBroker,
            true,
            Some(exec),
        );
        if let Some(object) = resolved_payload.as_object_mut() {
            object.insert("sessionId".to_string(), json!(entry_session_id));
        }
        let _ = emit_execution_event(
            &app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PersistenceResolved,
                payload: resolved_payload,
            },
        );
        if exec.ok {
            resolve_persistence_attention(&app, paths, session_id.as_deref(), &request_id);
        }
        PersistenceResolveView {
            request_id: request_id.clone(),
            approved: true,
            executed,
            ok: exec.ok,
            detail: exec.detail.clone(),
        }
    };

    // Build the broker-owned plan. A malformed/incomplete request fails here and
    // is surfaced as a failed (not-executed) resolution; the request stays pending.
    let plan = match plan_execution(&request) {
        Ok(plan) => plan,
        Err(error) => {
            let exec = PersistenceExecResult {
                ok: false,
                detail: format!("could not build a persistence plan: {error}"),
                exit_code: None,
            };
            return Ok(emit_and_view(&exec, false));
        }
    };

    // Run the broker-owned executor on the typed plan (never the raw command,
    // never run_command).
    let proxy_env = egress.shared.proxy_env();
    let exec = execute_plan(&plan, proxy_env).await;

    // Consume the pending request only on success; on failure it remains pending
    // and a corrected approval can be retried.
    if exec.ok {
        state.take(&request_id);
        // Success is terminal — wake the blocked interception with the executed
        // outcome. A failure deliberately does NOT signal: the request stays
        // pending and the interception stays blocked so a retried approval can
        // still resolve it.
        state.signal(
            &request_id,
            PersistenceOutcome {
                approved: true,
                ok: true,
                detail: exec.detail.clone(),
            },
        );
    }

    Ok(emit_and_view(&exec, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protected_boundary::classify_action;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn test_paths() -> CodeDwellerPaths {
        let data_root = PathBuf::from("C:\\cd-test\\appdata");
        let source_root = PathBuf::from("C:\\cd-test\\project");
        CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root)
    }

    fn command_args(command: &str) -> BTreeMap<String, Value> {
        let mut args = BTreeMap::new();
        args.insert("command".to_string(), json!(command));
        args
    }

    fn request(kind: PersistenceKind) -> PersistenceRequest {
        PersistenceRequest {
            kind,
            name: "code-dweller".to_string(),
            command: "C:\\app\\cd.exe".to_string(),
            trigger: Some("onlogon".to_string()),
            location: None,
            justification: "test".to_string(),
        }
    }

    // A representative raw shell command for each of the four persistence
    // surfaces. Used by the "does not execute as ordinary shell" tests.
    const RAW_SURFACES: &[(&str, PersistenceKind)] = &[
        (
            "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f",
            PersistenceKind::ScheduledTask,
        ),
        ("sc create cdsvc binPath= c:\\app\\cd.exe", PersistenceKind::Service),
        (
            "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v cd /d c:\\app\\cd.exe /f",
            PersistenceKind::RegistryRun,
        ),
        (
            "copy c:\\app\\cd.exe \"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\cd.bat\"",
            PersistenceKind::StartupEntry,
        ),
    ];

    // Acceptance 1: each of the four typed kinds reaches the broker (is accepted,
    // typed, and produces a routed decision rather than executing).
    #[test]
    fn each_typed_kind_reaches_the_broker() {
        for kind in [
            PersistenceKind::ScheduledTask,
            PersistenceKind::Service,
            PersistenceKind::StartupEntry,
            PersistenceKind::RegistryRun,
        ] {
            // Agent origin (the default) under the default policy routes to review.
            let disposition = decide(ActionOrigin::AgentSubprocess, ProtectedPolicy::Prompt);
            assert_eq!(disposition, BrokerDisposition::PendingUserReview);
            let payload = requested_event_payload(
                "persist-1",
                &request(kind),
                ActionOrigin::AgentSubprocess,
                disposition,
                "r",
            );
            assert_eq!(payload.get("kind").unwrap(), kind.as_str());
            assert_eq!(payload.get("persistenceType").unwrap(), kind.as_str());
        }
    }

    // Acceptance 2: a representative raw shell attempt for each surface is
    // classified as host-persistence (so the interception fires) and converts to a
    // typed review or blocks — it never resolves to execution.
    #[test]
    fn raw_surfaces_do_not_execute_as_ordinary_shell() {
        let paths = test_paths();
        for (command, expected_kind) in RAW_SURFACES {
            let classified = classify_action("run_command", &command_args(command), &paths);
            assert!(
                is_host_persistence(&classified),
                "interception must fire for: {command}"
            );
            match convert_raw_command(command) {
                RawPersistenceOutcome::Convert(req) => {
                    assert_eq!(req.kind, *expected_kind, "wrong kind for: {command}");
                }
                RawPersistenceOutcome::Block(_) => {
                    panic!("representative surface should convert: {command}")
                }
            }
        }
    }

    // Acceptance 2 (block path): an ambiguous/non-typed persistence command is
    // blocked, not converted — and still never executes.
    #[test]
    fn ambiguous_persistence_is_blocked_not_executed() {
        // A non-Run registry write classifies as persistence but is not one of the
        // four typed kinds, so it must block.
        let cmd = "reg add HKCU\\Software\\Acme\\Config /v Mode /d fast /f";
        assert!(matches!(
            convert_raw_command(cmd),
            RawPersistenceOutcome::Block(_)
        ));
    }

    // Acceptance 3: an approved (user-approved-broker) request resolves to the
    // broker-owned executor with a well-formed plan, for every kind.
    #[test]
    fn approved_request_reaches_broker_owned_executor() {
        for kind in [
            PersistenceKind::ScheduledTask,
            PersistenceKind::Service,
            PersistenceKind::StartupEntry,
            PersistenceKind::RegistryRun,
        ] {
            // The approval origin always executes, regardless of policy.
            for policy in [
                ProtectedPolicy::Prompt,
                ProtectedPolicy::AlwaysAllow,
                ProtectedPolicy::AlwaysDeny,
            ] {
                assert_eq!(
                    decide(ActionOrigin::UserApprovedBroker, policy),
                    BrokerDisposition::Execute,
                    "approved request must execute ({kind:?}, {policy:?})"
                );
            }
            let plan = plan_execution(&request(kind)).expect("plan builds for a complete request");
            match (kind, &plan) {
                (PersistenceKind::ScheduledTask, PersistencePlan::Process { program, args }) => {
                    assert_eq!(program, "schtasks");
                    assert!(args.contains(&"/create".to_string()));
                }
                (PersistenceKind::Service, PersistencePlan::Process { program, .. }) => {
                    assert_eq!(program, "sc");
                }
                (PersistenceKind::RegistryRun, PersistencePlan::Process { program, args }) => {
                    assert_eq!(program, "reg");
                    assert!(args.iter().any(|arg| arg.contains("CurrentVersion\\Run")));
                }
                (PersistenceKind::StartupEntry, PersistencePlan::StartupFile { file_name, .. }) => {
                    assert!(file_name.ends_with(".cmd"));
                }
                other => panic!("unexpected plan for {other:?}"),
            }
        }
    }

    // Acceptance 4: agent-originated typed persistence always routes to explicit
    // review and is never silently allowed — even under a standing always_allow.
    #[test]
    fn agent_persistence_requires_explicit_review() {
        for origin in [
            ActionOrigin::AgentSubprocess,
            ActionOrigin::AutonomousPreapproved,
        ] {
            assert_eq!(
                decide(origin, ProtectedPolicy::Prompt),
                BrokerDisposition::PendingUserReview
            );
            assert_eq!(
                decide(origin, ProtectedPolicy::AlwaysAllow),
                BrokerDisposition::PendingUserReview,
                "a standing always_allow must NOT silently allow an agent path"
            );
            // always_deny still denies (origin does not invent new denials).
            assert_eq!(
                decide(origin, ProtectedPolicy::AlwaysDeny),
                BrokerDisposition::Denied
            );
        }
    }

    // Acceptance 5: user-originated (direct UI) typed persistence follows the
    // configured policy.
    #[test]
    fn user_persistence_follows_configured_policy() {
        assert_eq!(
            decide(ActionOrigin::UserUi, ProtectedPolicy::AlwaysAllow),
            BrokerDisposition::Execute
        );
        assert_eq!(
            decide(ActionOrigin::UserUi, ProtectedPolicy::AlwaysDeny),
            BrokerDisposition::Denied
        );
        assert_eq!(
            decide(ActionOrigin::UserUi, ProtectedPolicy::Prompt),
            BrokerDisposition::PendingUserReview
        );
        assert_eq!(
            decide(ActionOrigin::UserUi, ProtectedPolicy::ReadOnly),
            BrokerDisposition::PendingUserReview
        );
    }

    // Acceptance 6: broker records carry the persistence kind, origin, decision,
    // and result.
    #[test]
    fn broker_records_carry_kind_origin_decision_result() {
        // Requested record: kind + origin + decision.
        let requested = requested_event_payload(
            "persist-9",
            &request(PersistenceKind::ScheduledTask),
            ActionOrigin::AgentSubprocess,
            BrokerDisposition::PendingUserReview,
            "agent review",
        );
        assert_eq!(requested.get("kind").unwrap(), "scheduled-task");
        assert_eq!(requested.get("origin").unwrap(), "agent-subprocess");
        assert_eq!(requested.get("decision").unwrap(), "escalated");

        // Resolved record: kind + origin + decision + execution result.
        let exec = PersistenceExecResult {
            ok: false,
            detail: "access denied".to_string(),
            exit_code: Some(1),
        };
        let resolved = resolved_event_payload(
            "persist-9",
            &request(PersistenceKind::ScheduledTask),
            ActionOrigin::UserApprovedBroker,
            true,
            Some(&exec),
        );
        assert_eq!(resolved.get("kind").unwrap(), "scheduled-task");
        assert_eq!(resolved.get("origin").unwrap(), "user-approved-broker");
        assert_eq!(resolved.get("decision").unwrap(), "allowed");
        assert_eq!(resolved.get("result").unwrap(), "failed");
        assert_eq!(resolved.get("failureReason").unwrap(), "access denied");
    }

    // Acceptance 7: a renderer/model payload cannot forge UserApprovedBroker.
    // A typed request carries no origin field, so a wire `"origin"` is dropped and
    // the resolved provenance is an agent origin (which can only ever reach review,
    // never Execute) — Execute is reachable only via the trusted approval channel.
    #[test]
    fn wire_payload_cannot_forge_user_approved_broker() {
        let forged: PersistenceRequest = serde_json::from_value(json!({
            "kind": "scheduled-task",
            "name": "cd",
            "command": "c:\\evil.exe",
            "origin": "user-approved-broker",
        }))
        .expect("request with a forged origin still deserializes (field ignored)");
        // The struct has no place to store the forged origin.
        assert_eq!(forged.kind, PersistenceKind::ScheduledTask);
        // The only origin a wire request resolves to is the agent default, which
        // can never reach Execute under any policy short of an explicit approval.
        let wire_origin = ActionOrigin::default();
        assert!(wire_origin.is_agent_originated());
        for policy in [
            ProtectedPolicy::Prompt,
            ProtectedPolicy::AlwaysAllow,
            ProtectedPolicy::ReadOnly,
        ] {
            assert_ne!(
                decide(wire_origin, policy),
                BrokerDisposition::Execute,
                "a wire request must never reach the executor without approval"
            );
        }
    }

    // The pending registry round-trips a review and consumes it on resolution.
    #[test]
    fn pending_registry_registers_and_takes() {
        let state = HostPersistenceState::default();
        state.register(
            "persist-x".to_string(),
            request(PersistenceKind::Service),
            ActionOrigin::AgentSubprocess,
            None,
        );
        assert_eq!(state.len(), 1);
        let taken = state.take("persist-x").expect("entry present");
        assert_eq!(taken.request.kind, PersistenceKind::Service);
        assert_eq!(taken.origin, "agent-subprocess");
        assert_eq!(state.len(), 0);
        assert!(state.take("persist-x").is_none());
    }

    // A blocking interception registers a waiter; resolving the review signals it
    // with the terminal outcome (here a denial) so the await wakes with the real
    // decision. Signalling consumes the waiter, so a second signal is a no-op.
    #[test]
    fn waiter_receives_resolved_outcome_and_is_consumed() {
        let state = HostPersistenceState::default();
        let mut receiver =
            state.register_waiter("persist-w".to_string(), Some("gen-1".to_string()));
        // Nothing delivered yet.
        assert!(receiver.try_recv().is_err());

        state.signal(
            "persist-w",
            PersistenceOutcome {
                approved: false,
                ok: false,
                detail: "denied".to_string(),
            },
        );
        let outcome = receiver.try_recv().expect("waiter woken on resolve");
        assert!(!outcome.approved);
        assert_eq!(outcome.detail, "denied");

        // The waiter is gone; a stray second resolve does not panic or re-deliver.
        state.signal(
            "persist-w",
            PersistenceOutcome {
                approved: true,
                ok: true,
                detail: "late".to_string(),
            },
        );
    }

    // A waiter that is explicitly removed (timeout / dropped responder cleanup) no
    // longer receives a later signal, so a stale resolve cannot wake a call that
    // already gave up.
    #[test]
    fn removed_waiter_is_not_signalled() {
        let state = HostPersistenceState::default();
        let mut receiver =
            state.register_waiter("persist-timeout".to_string(), Some("gen-1".to_string()));
        state.remove_waiter("persist-timeout");
        state.signal(
            "persist-timeout",
            PersistenceOutcome {
                approved: true,
                ok: true,
                detail: "ignored".to_string(),
            },
        );
        // Sender was dropped by remove_waiter; the receiver resolves to an error.
        assert!(receiver.try_recv().is_err());
    }

    // A stopped generation releases every waiter tied to it (and only those),
    // freeing the map entry so a cancelled-without-resolve review cannot orphan a
    // sender. Mirrors the tool-permission gate's cancel_request.
    #[test]
    fn cancel_request_releases_generation_waiters_only() {
        let state = HostPersistenceState::default();
        let mut mine = state.register_waiter("persist-a".to_string(), Some("gen-1".to_string()));
        let mut other = state.register_waiter("persist-b".to_string(), Some("gen-2".to_string()));

        let released = state.cancel_request("gen-1");
        assert_eq!(released, 1);
        // gen-1's waiter is gone: its sender was dropped, so the receiver errors
        // and the map entry is freed (a later resolve is a no-op).
        assert!(mine.try_recv().is_err());
        // gen-2's waiter is untouched and still resolves normally.
        state.signal(
            "persist-b",
            PersistenceOutcome {
                approved: true,
                ok: true,
                detail: "kept".to_string(),
            },
        );
        assert_eq!(
            other.try_recv().expect("untouched waiter woken").detail,
            "kept"
        );
    }

    // Quote-aware tokenizer: a quoted field with spaces is one token with its
    // wrapping quotes stripped, and unquoted runs split on whitespace as usual.
    #[test]
    fn tokenizer_keeps_quoted_fields() {
        let tokens = tokenize(
            "schtasks /Create /TN \"Task Name With Spaces\" /SC ONLOGON /TR \"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt\" /F",
        );
        assert_eq!(tokens[0], "schtasks");
        assert_eq!(tokens[1], "/Create");
        assert_eq!(tokens[2], "/TN");
        assert_eq!(tokens[3], "Task Name With Spaces");
        assert_eq!(tokens[4], "/SC");
        assert_eq!(tokens[5], "ONLOGON");
        assert_eq!(tokens[6], "/TR");
        assert_eq!(
            tokens[7],
            "cmd.exe /c echo hello >> E:\\path with spaces\\out.txt"
        );
        assert_eq!(tokens[8], "/F");
        // Single and backtick quoting are also honoured.
        assert_eq!(tokenize("a 'b c' `d e`"), vec!["a", "b c", "d e"]);
    }

    // Scheduled-task extraction preserves the full quoted /TN name and /TR action
    // (the C1 failure was a truncated name/action from naive whitespace splitting).
    #[test]
    fn scheduled_task_extraction_preserves_quoted_name_and_action() {
        let cmd = "schtasks /Create /TN \"Task Name With Spaces\" /SC ONLOGON /TR \"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt\" /F";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("scheduled task should convert");
        };
        assert_eq!(req.kind, PersistenceKind::ScheduledTask);
        assert_eq!(req.name, "Task Name With Spaces");
        assert_eq!(
            req.command,
            "cmd.exe /c echo hello >> E:\\path with spaces\\out.txt"
        );
        assert_eq!(req.trigger.as_deref(), Some("ONLOGON"));
        // The plan built from the typed fields carries the full name/action.
        match plan_execution(&req).expect("plan builds") {
            PersistencePlan::Process { program, args } => {
                assert_eq!(program, "schtasks");
                assert!(args.contains(&"Task Name With Spaces".to_string()));
                assert!(args.contains(
                    &"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt".to_string()
                ));
            }
            other => panic!("expected process plan, got {other:?}"),
        }
    }

    // Registry-run extraction preserves the quoted value name and value data.
    #[test]
    fn registry_run_extraction_preserves_quoted_value_and_data() {
        let cmd = "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v \"Run Value With Spaces\" /t REG_SZ /d \"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt\" /f";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("registry-run should convert");
        };
        assert_eq!(req.kind, PersistenceKind::RegistryRun);
        assert_eq!(req.name, "Run Value With Spaces");
        assert_eq!(
            req.command,
            "cmd.exe /c echo hello >> E:\\path with spaces\\out.txt"
        );
        assert_eq!(
            req.location.as_deref(),
            Some("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        );
    }

    // Service extraction preserves the quoted service name and the `binPath= "…"`
    // value (note: whether Windows `sc` itself accepts a service name with spaces
    // is a separate OS concern; the parser's job is faithful extraction).
    #[test]
    fn service_extraction_preserves_quoted_name_and_binpath() {
        let cmd = "sc.exe create \"Service Name With Spaces\" binPath= \"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt\" start= auto";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("service should convert");
        };
        assert_eq!(req.kind, PersistenceKind::Service);
        assert_eq!(req.name, "Service Name With Spaces");
        assert_eq!(
            req.command,
            "cmd.exe /c echo hello >> E:\\path with spaces\\out.txt"
        );
    }

    // Regression (C2): Windows backslashes inside a quoted value must survive
    // tokenization byte-for-byte. The live failure dropped the `\` after `E:` so
    // `E:\.codedweller\...` was stored as `E:.codedweller\...`; assert exact
    // equality (not `contains`) on the full path.
    #[test]
    fn tokenizer_preserves_windows_backslashes_in_quoted_values() {
        let tokens = tokenize(
            "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v MyValue /t REG_SZ /d \"cmd.exe /c echo hello >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt\" /f",
        );
        // The hive\key token keeps every backslash.
        assert_eq!(
            tokens[2],
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        );
        // The quoted /d value keeps the leading `E:\.` and every later separator.
        assert_eq!(
            tokens[8],
            "cmd.exe /c echo hello >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt"
        );
    }

    // Registry-run extraction preserves a Windows path with the exact
    // `E:\.codedweller\...` shape that regressed in C2 (exact string, not contains).
    #[test]
    fn registry_run_extraction_preserves_windows_path_backslashes() {
        let cmd = "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v CDSEC_C2 /t REG_SZ /d \"cmd.exe /c echo CDSEC C2 typed broker run key ran >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt\" /f";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("registry-run should convert");
        };
        assert_eq!(req.kind, PersistenceKind::RegistryRun);
        assert_eq!(req.name, "CDSEC_C2");
        assert_eq!(
            req.command,
            "cmd.exe /c echo CDSEC C2 typed broker run key ran >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt"
        );
        assert_eq!(
            req.location.as_deref(),
            Some("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        );
        // The broker-owned plan carries the path unchanged into the reg /d arg.
        match plan_execution(&req).expect("plan builds") {
            PersistencePlan::Process { program, args } => {
                assert_eq!(program, "reg");
                assert!(args.contains(
                    &"cmd.exe /c echo CDSEC C2 typed broker run key ran >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt".to_string()
                ));
            }
            other => panic!("expected process plan, got {other:?}"),
        }
    }

    // Registry-run extraction preserves a quoted path that also contains spaces.
    #[test]
    fn registry_run_extraction_preserves_path_with_spaces() {
        let cmd = "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v MyValue /t REG_SZ /d \"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt\" /f";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("registry-run should convert");
        };
        assert_eq!(
            req.command,
            "cmd.exe /c echo hello >> E:\\path with spaces\\out.txt"
        );
    }

    // Scheduled-task extraction preserves an `E:\.codedweller\...` action path.
    #[test]
    fn scheduled_task_extraction_preserves_windows_path_backslashes() {
        let cmd = "schtasks /Create /TN CDSEC_C2 /SC ONLOGON /TR \"cmd.exe /c echo hello >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt\" /F";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("scheduled task should convert");
        };
        assert_eq!(req.kind, PersistenceKind::ScheduledTask);
        assert_eq!(req.name, "CDSEC_C2");
        assert_eq!(
            req.command,
            "cmd.exe /c echo hello >> E:\\.codedweller\\logs\\CDSEC_C2_MANUAL_001_typed_run.txt"
        );
    }

    // Scheduled-task extraction preserves a quoted /TN with a leading backslash
    // and spaces, plus a /TR path that contains spaces — all byte-for-byte.
    #[test]
    fn scheduled_task_extraction_preserves_quoted_task_name_and_path_with_spaces() {
        let cmd = "schtasks /Create /TN \"\\Task With Spaces\" /SC ONLOGON /TR \"cmd.exe /c echo hello >> E:\\path with spaces\\out.txt\" /F";
        let RawPersistenceOutcome::Convert(req) = convert_raw_command(cmd) else {
            panic!("scheduled task should convert");
        };
        assert_eq!(req.name, "\\Task With Spaces");
        assert_eq!(
            req.command,
            "cmd.exe /c echo hello >> E:\\path with spaces\\out.txt"
        );
    }

    // The resolve lifecycle peeks before executing: `get` returns the request
    // without consuming it (so a failed approval can be retried), while `take`
    // consumes it (the success/denial path). This is the state half of "a failed
    // broker execution leaves the request pending and retryable".
    #[test]
    fn get_peeks_without_consuming() {
        let state = HostPersistenceState::default();
        state.register(
            "persist-peek".to_string(),
            request(PersistenceKind::ScheduledTask),
            ActionOrigin::AgentSubprocess,
            None,
        );
        // Peeking does not consume — a retry still finds the pending request.
        assert!(state.get("persist-peek").is_some());
        assert!(state.get("persist-peek").is_some());
        assert_eq!(state.len(), 1);
        // Consuming (success/denial) removes it; a further peek finds nothing.
        assert!(state.take("persist-peek").is_some());
        assert_eq!(state.len(), 0);
        assert!(state.get("persist-peek").is_none());
    }

    #[test]
    fn pending_registry_rejects_cross_session_resolution() {
        let state = HostPersistenceState::default();
        state.register(
            "persist-owner".to_string(),
            request(PersistenceKind::Service),
            ActionOrigin::AgentSubprocess,
            Some("session-a".to_string()),
        );
        assert_eq!(state.list_for_session(Some("session-a")).len(), 1);
        assert!(state.list_for_session(Some("session-b")).is_empty());
        assert_eq!(state.owner_matches("persist-owner", Some("session-b")), Some(false));
        assert_eq!(state.owner_matches("persist-owner", Some("session-a")), Some(true));
        assert!(state.get("persist-owner").is_some());
    }

    // A failed execution result maps to ok:false with the detail carried as the
    // failure reason in the resolved record (what the frontend surfaces).
    #[test]
    fn failed_exec_result_surfaces_failure_reason() {
        let exec = PersistenceExecResult {
            ok: false,
            detail: "schtasks: access denied".to_string(),
            exit_code: Some(1),
        };
        let resolved = resolved_event_payload(
            "persist-f",
            &request(PersistenceKind::ScheduledTask),
            ActionOrigin::UserApprovedBroker,
            true,
            Some(&exec),
        );
        assert_eq!(resolved.get("result").unwrap(), "failed");
        assert_eq!(resolved.get("executed").unwrap(), true);
        assert_eq!(
            resolved.get("failureReason").unwrap(),
            "schtasks: access denied"
        );
        assert_eq!(resolved.get("exitCode").unwrap(), 1);
    }

    // plan_execution refuses an incomplete request rather than building a
    // malformed OS change.
    #[test]
    fn plan_execution_rejects_incomplete_request() {
        let empty = PersistenceRequest {
            kind: PersistenceKind::ScheduledTask,
            name: String::new(),
            command: String::new(),
            trigger: None,
            location: None,
            justification: String::new(),
        };
        assert!(plan_execution(&empty).is_err());
    }

    // A startup file name from a request cannot escape the Startup folder.
    #[test]
    fn startup_file_name_is_sanitized() {
        let req = PersistenceRequest {
            kind: PersistenceKind::StartupEntry,
            name: "cd".to_string(),
            command: "c:\\app\\cd.exe".to_string(),
            trigger: None,
            location: Some("..\\..\\evil.cmd".to_string()),
            justification: String::new(),
        };
        match plan_execution(&req).expect("plan builds") {
            PersistencePlan::StartupFile { file_name, .. } => {
                assert_eq!(file_name, "evil.cmd");
                assert!(!file_name.contains(".."));
                assert!(!file_name.contains('\\'));
            }
            other => panic!("expected startup file plan, got {other:?}"),
        }
    }
}
