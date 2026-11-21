use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{
        current_daily_log_path, emit_execution_event, ExecutionEvent, ExecutionEventType,
    },
    paths::CodeDwellerPaths,
    secure_keyring,
    tool_permission_gate::{
        PendingToolPermissions, RespondOutcome, ToolPermissionDecision, ToolPermissionOutcome,
    },
};
use crate::permission_registry::{self as registry, PermissionDefinition};
use chrono::{Local, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use tauri::{AppHandle, State};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const BROKER_KEY_TARGET: &str = "CodeDweller_PermissionBrokerKey";
const SEQUENCE_TARGET: &str = "CodeDweller_PermissionStoreSequence";
const FIELD_SEP: &str = "\0";

/// Monotonic in-process revision for permission authority that is not fully
/// represented by the signed on-disk permission file (notably session-scoped
/// standing grants). The key is the Code Dweller data root so independent app
/// instances/tests cannot invalidate one another's queued execution permits.
static EXECUTION_PERMISSION_REVISIONS: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static EXECUTION_PERMISSION_LAUNCH_BARRIER: LazyLock<Mutex<()>> =
    LazyLock::new(|| Mutex::new(()));

/// Held only across the final current-authority proof and target resume.
/// Every mutation that can invalidate an execution permission snapshot takes
/// the same barrier before changing authority, closing the last check-to-use
/// window without serializing the lifetime of the spawned process.
pub(crate) struct ExecutionPermissionLaunchGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn acquire_execution_permission_launch_guard(
) -> Result<ExecutionPermissionLaunchGuard, String> {
    EXECUTION_PERMISSION_LAUNCH_BARRIER
        .lock()
        .map(|guard| ExecutionPermissionLaunchGuard { _guard: guard })
        .map_err(|_| "execution permission launch barrier is poisoned".to_string())
}

fn execution_permission_revision_key(paths: &CodeDwellerPaths) -> String {
    let normalized = paths
        .data_root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

pub(crate) fn execution_permission_revision(paths: &CodeDwellerPaths) -> u64 {
    EXECUTION_PERMISSION_REVISIONS
        .lock()
        .ok()
        .and_then(|revisions| {
            revisions
                .get(&execution_permission_revision_key(paths))
                .copied()
        })
        .unwrap_or(0)
}

fn bump_execution_permission_revision_unlocked(paths: &CodeDwellerPaths) {
    if let Ok(mut revisions) = EXECUTION_PERMISSION_REVISIONS.lock() {
        let revision = revisions
            .entry(execution_permission_revision_key(paths))
            .or_insert(0);
        *revision = revision.saturating_add(1);
    }
}

#[cfg(test)]
fn bump_execution_permission_revision(paths: &CodeDwellerPaths) {
    if let Ok(_guard) = EXECUTION_PERMISSION_LAUNCH_BARRIER.lock() {
        bump_execution_permission_revision_unlocked(paths);
    }
}

/// Advance the execution permission revision for a backend-owned authority
/// mutation while the caller ALREADY holds the launch barrier. The
/// additional-writable-location mutations hold the barrier across their
/// whole read-modify-write-persist (barrier -> store is the legal lock
/// order), so they must bump the revision without re-acquiring the
/// non-reentrant barrier.
pub(crate) fn bump_execution_permission_revision_under_held_barrier(
    paths: &CodeDwellerPaths,
) {
    bump_execution_permission_revision_unlocked(paths);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BrokerMode {
    Uninitialized,
    Healthy,
    Degraded,
}

/// The single backend-authoritative broker-integrity state. Every consumer (the
/// autonomous lifecycle gate, the tool gate, the frontend state query) reads this
/// one value so they cannot disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IntegrityStatus {
    Trusted,
    Tampered(String),
    Degraded(String),
    Initializing,
}

impl IntegrityStatus {
    pub(crate) fn is_trusted(&self) -> bool {
        matches!(self, IntegrityStatus::Trusted)
    }

    /// Stable machine reason the autonomous lifecycle must stay suspended, or
    /// `None` when trusted (lifecycle may proceed). Both the queue-wake gate and
    /// the inference-start micro-gate consume this so they cannot disagree.
    #[cfg(test)]
    pub(crate) fn lifecycle_reason(&self) -> Option<&'static str> {
        match self {
            IntegrityStatus::Trusted => None,
            IntegrityStatus::Tampered(_) => Some("broker_untrusted"),
            IntegrityStatus::Degraded(_) => Some("broker_degraded"),
            IntegrityStatus::Initializing => Some("broker_initializing"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestInput {
    pub action_type: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRespondInput {
    pub request_id: String,
    pub decision: PermissionResponseDecision,
    pub context: Option<String>,
    /// Exact chat owner of the prompt. `None` is only valid for explicitly
    /// unscoped broker requests such as messaging-bridge checks.
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PermissionResponseDecision {
    Allow,
    Session,
    Standing,
    Deny,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestOutcome {
    pub request_id: String,
    pub action_type: String,
    pub decision: Option<String>,
    pub prompted: bool,
    pub standing: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRespondResult {
    pub success: bool,
    pub degraded: bool,
    pub reason: Option<String>,
    pub decision: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionSecurityState {
    pub mode: BrokerMode,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    pub tamper_active: bool,
    /// Machine-readable reason code for the active integrity incident, if any
    /// (e.g. `permission-store-hmac-mismatch`, `permission-broker-degraded`).
    pub reason_code: Option<String>,
    /// Whether the user has acknowledged the active incident. Acknowledgement is
    /// recorded for the UI only; it never clears `tamper_active`/degraded and
    /// never restores autonomous authority.
    pub acknowledged: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionStateSnapshot {
    pub security: PermissionSecurityState,
    pub standing: BTreeMap<String, PlainStanding>,
    pub session_standing: Vec<SessionStandingPermissionView>,
    pub pending: Vec<PendingPermissionView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStandingPermissionView {
    pub grant_key: String,
    pub display: StandingPermissionDisplay,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermissionView {
    pub request_id: String,
    pub session_id: Option<String>,
    pub action_type: String,
    pub description: String,
    pub suggestion_shown: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandingPermissionDisplay {
    pub label: String,
    pub command: Option<String>,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlainStanding {
    pub scope: String,
    pub granted_at: String,
    pub display: StandingPermissionDisplay,
}

/// The canonical registry definition a grant key names, or `None` when the key
/// has no registry identity.
///
/// A protected grant scope is built as `protected:{matched_boundary}` — the
/// classifier's hyphenated slug (`external-irreversible`), not a registry key
/// (`external_irreversible`). Resolving the slug through the policy layer's own
/// mapping is what keeps a real `git push` grant from displaying as an unnamed
/// "Standing permission". Boundaries with no registry category (for example
/// `unresolved-execution-effects`) legitimately resolve to `None`.
pub(crate) fn grant_key_definition(grant_key: &str) -> Option<&'static registry::PermissionDefinition> {
    let scope_key = grant_key.split("|cwd:").next().unwrap_or(grant_key);
    let key = scope_key.strip_prefix("protected:").unwrap_or(scope_key);
    registry::capability(key)
        .or_else(|| registry::protected(key))
        .or_else(|| crate::protected_policy::builtin_key_for(key).and_then(registry::protected))
}

/// Canonical registry-backed display for a grant key. The permission modal and
/// the Settings list both render from this one projection so the reusable
/// capability vocabulary cannot drift between them.
pub(crate) fn standing_display_projection(grant_key: &str) -> StandingPermissionDisplay {
    let (cwd, command) = grant_key
        .split_once("|cwd:")
        .and_then(|(_, rest)| {
            rest.split_once("|cmd:")
                .map(|(cwd, command)| (Some(cwd), Some(command)))
        })
        .unwrap_or((None, None));
    let label = grant_key_definition(grant_key)
        .map(|definition| definition.label)
        .unwrap_or("Standing permission")
        .to_string();
    let cwd = cwd
        .filter(|value| !value.is_empty())
        .map(|value| {
            if value.len() >= 2
                && value.as_bytes()[1] == b':'
                && value.as_bytes()[0].is_ascii_lowercase()
            {
                format!("{}{}", (value.as_bytes()[0] as char).to_ascii_uppercase(), &value[1..])
            } else {
                value.to_string()
            }
        });
    let command = command
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    StandingPermissionDisplay {
        label,
        command,
        cwd,
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredStanding {
    scope: String,
    granted_at: String,
    nonce: String,
    hmac: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPermissionsFile {
    sequence: u64,
    standing: BTreeMap<String, StoredStanding>,
    allow_counts: BTreeMap<String, u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    counts_hmac: Option<String>,
}

#[derive(Debug)]
enum PermissionStoreReadError {
    Malformed(serde_json::Error),
    Unreadable(std::io::Error),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreApprovalState {
    pub pre_approvable: Vec<PermissionDefinition>,
    pub protected_actions: Vec<PermissionDefinition>,
    pub pre_approved: Vec<String>,
}

#[derive(Debug, Clone)]
struct PendingPermission {
    /// Canonical action class — used for audit/display and allow-count tracking.
    action_type: String,
    /// SEC: the key a session/standing grant is stored under. For run_command this
    /// is command-scoped (exact normalized command + runtime + cwd), so approving
    /// one shell command never silently authorizes a different one. For other tools
    /// it is the `action_type`.
    grant_key: String,
    /// SEC: the chat session this prompt belongs to. A "session" grant is scoped to
    /// this id, so it never carries into a different conversation. `None` for
    /// non-chat (agent/autonomous) contexts.
    session_id: Option<String>,
    description: String,
    suggestion_shown: bool,
}

fn normalized_session_id(session_id: Option<&str>) -> Option<String> {
    session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn same_session(expected: Option<&str>, requested: Option<&str>) -> bool {
    match (
        normalized_session_id(expected),
        normalized_session_id(requested),
    ) {
        (Some(expected), Some(requested)) => expected == requested,
        (None, None) => true,
        _ => false,
    }
}

#[derive(Debug)]
struct PermissionInner {
    mode: BrokerMode,
    key: Option<String>,
    sequence: u64,
    degraded_reason: Option<String>,
    tamper_active: bool,
    /// Reason code for the active tamper/degraded incident.
    tamper_reason: Option<String>,
    /// User has acknowledged the active incident (UI only; does not clear it).
    tamper_acknowledged: bool,
    /// Whether the active incident has already been pushed to the notification
    /// surface. Lets a no-`AppHandle` detection still emit later from an
    /// app-bearing boundary (the lifecycle gate or a frontend state query)
    /// exactly once. NOTE: the broker deliberately does NOT store an `AppHandle`
    /// — doing so links the Wry windowing/webview runtime into the headless
    /// unit-test binary and breaks `cargo test`.
    tamper_notified: bool,
    /// SEC: in-memory session grants, keyed by chat session id (outer) → set of
    /// grant keys (inner). Scoping by session id is what stops a "session" grant
    /// made in one chat from authorizing actions in another. The empty-string outer
    /// key holds grants made in non-chat (`session_id == None`) contexts and only
    /// matches other `None` contexts.
    session_standing: HashMap<String, HashSet<String>>,
    pending: HashMap<String, PendingPermission>,
    prompt_count: u32,
    /// Test-only: when set, `commit_sequence` skips the real OS keyring call and
    /// only updates the in-memory sequence. `for_test` sets this so unit tests
    /// never depend on the host's Windows Credential Manager / OS keyring being
    /// available or behaving deterministically.
    #[cfg(test)]
    test_bypass_keyring: bool,
}

impl Default for PermissionInner {
    fn default() -> Self {
        Self {
            mode: BrokerMode::Uninitialized,
            key: None,
            sequence: 0,
            degraded_reason: None,
            tamper_active: false,
            tamper_reason: None,
            tamper_acknowledged: false,
            tamper_notified: false,
            session_standing: HashMap::new(),
            pending: HashMap::new(),
            prompt_count: 0,
            #[cfg(test)]
            test_bypass_keyring: false,
        }
    }
}

#[derive(Debug, Default)]
pub struct PermissionBrokerState {
    inner: Mutex<PermissionInner>,
}

impl PermissionBrokerState {
    pub fn initialize(paths: &CodeDwellerPaths) -> Self {
        let state = Self::default();
        state.initialize_inner(paths);
        let _ = state.write_startup_log(paths);
        // Detection during init only records flags (no `AppHandle` is stored or
        // available here). The unresolved incident is pushed to the frontend the
        // first time an app-bearing boundary calls `verify_and_notify` — the
        // banner's mount-time `permission_get_state` query, or the autonomous
        // lifecycle gate — so restart redisplay is deterministic.
        state
    }

    fn initialize_inner(&self, paths: &CodeDwellerPaths) {
        self.initialize_with_keyring(paths, keyring_get, keyring_set);
    }

    fn initialize_with_keyring(
        &self,
        paths: &CodeDwellerPaths,
        get_key: impl Fn(&str) -> Result<Option<String>, String>,
        set_key: impl Fn(&str, &str) -> Result<(), String>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        if std::env::var("CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED").is_ok() {
            enter_degraded(
                &mut inner,
                "forced degraded mode from CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED",
            );
            return;
        }

        drop(inner);
        let store = match self.read_store(paths) {
            Ok(store) => store,
            Err(_) => return,
        };
        let mut inner = self.inner.lock().unwrap();
        let key = match get_key(BROKER_KEY_TARGET) {
            Ok(key) => key,
            Err(error) => {
                enter_degraded(
                    &mut inner,
                    &format!("keyring unavailable during broker init: {error}"),
                );
                return;
            }
        };

        let sequence = match get_key(SEQUENCE_TARGET) {
            Ok(Some(value)) => match value.parse::<u64>() {
                Ok(sequence) => Some(sequence),
                Err(error) => {
                    enter_degraded(&mut inner, &format!("malformed permission sequence: {error}"));
                    return;
                }
            },
            Ok(None) => None,
            Err(error) => {
                enter_degraded(&mut inner, &format!("read permission sequence failed: {error}"));
                return;
            }
        };
        let fresh_install = store.is_none() && key.is_none() && sequence.is_none();
        let key = match key {
            Some(key) => key,
            None if fresh_install => {
                let fresh = broker_secret();
                if let Err(error) = set_key(BROKER_KEY_TARGET, &fresh)
                    .and_then(|_| set_key(SEQUENCE_TARGET, "0"))
                {
                    enter_degraded(
                        &mut inner,
                        &format!("keyring unavailable during broker init: {error}"),
                    );
                    return;
                }
                fresh
            }
            None => {
                enter_degraded(
                    &mut inner,
                    "permission broker key is missing but prior security state exists",
                );
                return;
            }
        };
        let sequence = match sequence {
            Some(sequence) => sequence,
            None if fresh_install => 0,
            None => {
                enter_degraded(&mut inner, "permission sequence is missing for existing security state");
                return;
            }
        };
        inner.key = Some(key);
        inner.sequence = sequence;
        inner.mode = BrokerMode::Healthy;
        inner.degraded_reason = None;
        inner.tamper_active = false;
        drop(inner);

        if let Err(error) = self.initialize_store(paths) {
            let mut inner = self.inner.lock().unwrap();
            enter_degraded(
                &mut inner,
                &format!("permission store init failed: {error:?}"),
            );
        }
    }

    pub(crate) fn register_pending(
        &self,
        request_id: String,
        action_type: String,
        grant_key: String,
        session_id: Option<String>,
        description: String,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner.pending.insert(
            request_id,
            PendingPermission {
                action_type,
                grant_key,
                session_id,
                description,
                suggestion_shown: false,
            },
        );
    }

    pub(crate) fn clear_pending(&self, request_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.pending.remove(request_id);
    }

    fn initialize_store(&self, paths: &CodeDwellerPaths) -> CommandResult<()> {
        let parsed = self.read_store(paths)?.unwrap_or_else(empty_persisted_file);
        let has_standing = !parsed.standing.is_empty();
        let looks_signed = parsed
            .standing
            .values()
            .all(|entry| !entry.hmac.trim().is_empty());
        if has_standing && !looks_signed {
            self.persist_standing_change(paths, BTreeMap::new(), BTreeMap::new(), true)?;
            return Ok(());
        }
        if !has_standing && parsed.sequence == 0 && parsed.counts_hmac.is_none() {
            self.persist_standing_change(paths, BTreeMap::new(), parsed.allow_counts, false)?;
            return Ok(());
        }
        let verified = self.read_verified_file(paths)?;
        let mut migrated = BTreeMap::new();
        let mut changed = false;
        for (grant_key, entry) in &verified.standing {
            let next_key = if let Some(key) = registry::migrate_legacy_standing(grant_key) {
                Some(key.to_string())
            } else if let Some((legacy, suffix)) = grant_key.split_once("|cwd:") {
                registry::migrate_legacy_standing(legacy)
                    .map(|key| format!("{key}|cwd:{suffix}"))
            } else {
                // Old broad standing grants cannot be safely merged. They are
                // deliberately discarded instead of widening authority.
                None
            };
            match next_key {
                Some(key) => {
                    changed |= key != *grant_key;
                    migrated.insert(key, entry.granted_at.clone());
                }
                None => changed = true,
            }
        }
        if changed {
            self.persist_standing_change(paths, migrated, BTreeMap::new(), true)?;
        }
        Ok(())
    }

    fn write_startup_log(&self, paths: &CodeDwellerPaths) -> CommandResult<()> {
        let inner = self.inner.lock().unwrap();
        let event = json!({
            "event": "permissionBrokerInitialized",
            "mode": format!("{:?}", inner.mode).to_ascii_lowercase(),
            "degraded": inner.mode == BrokerMode::Degraded,
            "reason": inner.degraded_reason,
            "beforeWindow": true,
            "timestamp": Utc::now().to_rfc3339(),
        });
        append_json_line(
            &paths
                .logs
                .join(format!("execution-{}.log", Local::now().format("%Y-%m-%d"))),
            &event,
        )
    }

    fn security_state(&self) -> PermissionSecurityState {
        let inner = self.inner.lock().unwrap();
        PermissionSecurityState {
            mode: inner.mode,
            degraded: inner.mode == BrokerMode::Degraded,
            degraded_reason: inner.degraded_reason.clone(),
            tamper_active: inner.tamper_active,
            reason_code: inner.tamper_reason.clone(),
            acknowledged: inner.tamper_acknowledged,
        }
    }

    /// The single backend-authoritative integrity state, read from the current
    /// in-memory flags. Pure: no disk/keyring I/O, no mutation, no emission — safe
    /// to call on every autonomous action. The flags are kept current by
    /// `verify` at lifecycle boundaries (init, queue wake, run start).
    pub(crate) fn integrity_status(&self) -> IntegrityStatus {
        let inner = self.inner.lock().unwrap();
        match inner.mode {
            BrokerMode::Uninitialized => IntegrityStatus::Initializing,
            BrokerMode::Degraded => IntegrityStatus::Degraded(
                inner
                    .degraded_reason
                    .clone()
                    .unwrap_or_else(|| "permission-broker-degraded".to_string()),
            ),
            BrokerMode::Healthy if inner.tamper_active => IntegrityStatus::Tampered(
                inner
                    .tamper_reason
                    .clone()
                    .unwrap_or_else(|| "permission-store-tamper".to_string()),
            ),
            BrokerMode::Healthy => IntegrityStatus::Trusted,
        }
    }

    /// Re-verify the persisted store against the trusted key (this is the only
    /// I/O-performing integrity operation; callers invoke it at lifecycle
    /// boundaries, never per token/per tool call) and then push any *unnotified*
    /// incident to the existing `securityTamperDetected` surface exactly once.
    /// Returns the authoritative status. This is the method consumed by both the
    /// autonomous lifecycle gate and the frontend state query, so they can never
    /// disagree.
    pub(crate) fn verify_and_notify(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
    ) -> IntegrityStatus {
        let _ = self.read_verified_file(paths);
        let pending = {
            let mut inner = self.inner.lock().unwrap();
            let untrusted = inner.tamper_active || inner.mode == BrokerMode::Degraded;
            if untrusted && !inner.tamper_notified {
                inner.tamper_notified = true;
                Some((
                    inner
                        .tamper_reason
                        .clone()
                        .or_else(|| inner.degraded_reason.clone())
                        .unwrap_or_else(|| "permission-broker-untrusted".to_string()),
                    inner.degraded_reason.clone(),
                    inner.mode == BrokerMode::Degraded,
                ))
            } else {
                None
            }
        };
        if let Some((reason_code, degraded_reason, degraded)) = pending {
            let (code, detail) = if degraded {
                (
                    "permission-broker-degraded".to_string(),
                    degraded_reason.unwrap_or_else(|| {
                        "permission broker verification infrastructure unavailable".to_string()
                    }),
                )
            } else {
                (reason_code.clone(), reason_code)
            };
            let _ = append_json_line(
                &current_daily_log_path(paths),
                &json!({
                    "event": "permissionBrokerTamperDetected",
                    "reasonCode": code,
                    "detail": detail,
                    "timestamp": Utc::now().to_rfc3339(),
                }),
            );
            let _ = emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::SecurityTamperDetected,
                    payload: integrity_event_payload(&code, &detail),
                },
            );
        }
        self.integrity_status()
    }

    pub(crate) fn pending_views(&self) -> Vec<PendingPermissionView> {
        let inner = self.inner.lock().unwrap();
        inner.pending.iter().map(|(id, request)| PendingPermissionView {
            request_id: id.clone(), session_id: request.session_id.clone(),
            action_type: request.action_type.clone(), description: request.description.clone(), suggestion_shown: request.suggestion_shown,
        }).collect()
    }

    pub(crate) fn snapshot(
        &self,
        paths: &CodeDwellerPaths,
        session_id: Option<&str>,
    ) -> CommandResult<PermissionStateSnapshot> {
        let security = self.security_state();
        let standing = if security.mode == BrokerMode::Healthy && !security.tamper_active {
            self.read_permissions(paths)?.standing
        } else {
            BTreeMap::new()
        };
        let inner = self.inner.lock().unwrap();
        let session_bucket = normalized_session_id(session_id);
        let mut session_standing = session_bucket
            .as_deref()
            .and_then(|id| inner.session_standing.get(id))
            .into_iter()
            .flat_map(|keys| keys.iter().cloned())
            .map(|grant_key| SessionStandingPermissionView {
                display: standing_display_projection(&grant_key),
                grant_key,
            })
            .collect::<Vec<_>>();
        session_standing.sort_by(|left, right| left.grant_key.cmp(&right.grant_key));
        session_standing.dedup_by(|left, right| left.grant_key == right.grant_key);
        let mut pending = inner
            .pending
            .iter()
            .filter(|(_, request)| same_session(request.session_id.as_deref(), session_bucket.as_deref()))
            .map(|(request_id, request)| PendingPermissionView {
                request_id: request_id.clone(),
                session_id: request.session_id.clone(),
                action_type: request.action_type.clone(),
                description: request.description.clone(),
                suggestion_shown: request.suggestion_shown,
            })
            .collect::<Vec<_>>();
        pending.sort_by(|left, right| left.request_id.cmp(&right.request_id));
        Ok(PermissionStateSnapshot {
            security,
            standing,
            session_standing,
            pending,
        })
    }

    pub(crate) fn request_permission(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        input: PermissionRequestInput,
    ) -> CommandResult<PermissionRequestOutcome> {
        let request_id = Uuid::new_v4().to_string();
        // The typed permission-request command is not the run_command tool path; it
        // is keyed by action class and has no chat session context.
        if let Some(scope) = self.check_standing(paths, &input.action_type, None)? {
            let decision = match scope {
                PermissionStandingScope::Session => "session",
                PermissionStandingScope::Persistent => "standing",
            };
            emit_permission_event(
                app,
                paths,
                ExecutionEventType::PermissionGranted,
                json!({
                    "requestId": request_id,
                    "actionType": input.action_type,
                    "decision": decision,
                    "standing": true,
                    "prompted": false,
                }),
            )?;
            return Ok(PermissionRequestOutcome {
                request_id,
                action_type: input.action_type,
                decision: Some(decision.to_string()),
                prompted: false,
                standing: true,
            });
        }

        let permissions = self.read_permissions(paths).unwrap_or_default();
        let suggestion_shown = permissions
            .allow_counts
            .get(&input.action_type)
            .copied()
            .unwrap_or(0)
            >= 3
            && self.security_state().mode == BrokerMode::Healthy;

        {
            let mut inner = self.inner.lock().unwrap();
            inner.prompt_count = inner.prompt_count.saturating_add(1);
            inner.pending.insert(
                request_id.clone(),
                PendingPermission {
                    action_type: input.action_type.clone(),
                    // Typed permission-request path: keyed by action class, no chat
                    // session context.
                    grant_key: input.action_type.clone(),
                    session_id: None,
                    description: input.description.clone(),
                    suggestion_shown,
                },
            );
        }

        emit_permission_event(
            app,
            paths,
            ExecutionEventType::PermissionRequested,
            json!({
                "requestId": request_id,
                "actionType": input.action_type,
                "description": input.description,
                "suggestionPayload": suggestion_shown.then(|| json!({
                    "suggest": true,
                    "actionType": input.action_type,
                })),
            }),
        )?;

        Ok(PermissionRequestOutcome {
            request_id,
            action_type: input.action_type,
            decision: None,
            prompted: true,
            standing: false,
        })
    }

    pub(crate) fn respond_permission(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        input: PermissionRespondInput,
    ) -> CommandResult<PermissionRespondResult> {
        let pending = {
            let mut inner = self.inner.lock().unwrap();
            let Some(candidate) = inner.pending.get(&input.request_id) else {
                return Ok(PermissionRespondResult {
                    success: false,
                    degraded: false,
                    reason: Some("unknown-request".to_string()),
                    decision: None,
                });
            };
            if !same_session(candidate.session_id.as_deref(), input.session_id.as_deref()) {
                return Ok(PermissionRespondResult {
                    success: false,
                    degraded: false,
                    reason: Some("owner-mismatch".to_string()),
                    decision: None,
                });
            }
            inner.pending.remove(&input.request_id)
        };
        let pending = pending.expect("pending permission was checked under the lock");

        if input.decision == PermissionResponseDecision::Standing
            && self.security_state().mode != BrokerMode::Healthy
        {
            emit_permission_event(
                app,
                paths,
                ExecutionEventType::PermissionGranted,
                json!({
                    "requestId": input.request_id,
                    "sessionId": pending.session_id,
                    "actionType": pending.action_type,
                    "decision": "allow",
                    "standing": false,
                }),
            )?;
            return Ok(PermissionRespondResult {
                success: false,
                degraded: true,
                reason: Some("standing-disabled".to_string()),
                decision: Some("allow".to_string()),
            });
        }

        match input.decision {
            PermissionResponseDecision::Standing => {
                self.set_standing(
                    paths,
                    &pending.grant_key,
                    PermissionStandingScope::Persistent,
                    None,
                )?;
                self.reset_allow_count(paths, &pending.action_type)?;
                emit_permission_event(
                    app,
                    paths,
                    ExecutionEventType::PermissionGranted,
                    json!({
                        "requestId": input.request_id,
                        "sessionId": pending.session_id,
                        "actionType": pending.action_type,
                        "decision": "standing",
                        "standing": true,
                    }),
                )?;
                Ok(PermissionRespondResult {
                    success: true,
                    degraded: false,
                    reason: None,
                    decision: Some("allow".to_string()),
                })
            }
            PermissionResponseDecision::Session => {
                self.set_standing(
                    paths,
                    &pending.grant_key,
                    PermissionStandingScope::Session,
                    pending.session_id.as_deref(),
                )?;
                emit_permission_event(
                    app,
                    paths,
                    ExecutionEventType::PermissionGranted,
                    json!({
                        "requestId": input.request_id,
                        "sessionId": pending.session_id,
                        "actionType": pending.action_type,
                        "decision": "session",
                        "standing": true,
                    }),
                )?;
                Ok(PermissionRespondResult {
                    success: true,
                    degraded: false,
                    reason: None,
                    decision: Some("session".to_string()),
                })
            }
            PermissionResponseDecision::Allow => {
                if pending.suggestion_shown {
                    self.reset_allow_count(paths, &pending.action_type)?;
                } else {
                    self.increment_allow_count(paths, &pending.action_type)?;
                }
                emit_permission_event(
                    app,
                    paths,
                    ExecutionEventType::PermissionGranted,
                    json!({
                        "requestId": input.request_id,
                        "sessionId": pending.session_id,
                        "actionType": pending.action_type,
                        "decision": "allow",
                        "standing": false,
                    }),
                )?;
                Ok(PermissionRespondResult {
                    success: true,
                    degraded: false,
                    reason: None,
                    decision: Some("allow".to_string()),
                })
            }
            PermissionResponseDecision::Deny => {
                if pending.suggestion_shown {
                    self.reset_allow_count(paths, &pending.action_type)?;
                }
                emit_permission_event(
                    app,
                    paths,
                    ExecutionEventType::PermissionDenied,
                    json!({
                        "requestId": input.request_id,
                        "sessionId": pending.session_id,
                        "actionType": pending.action_type,
                        "context": input.context.as_deref().unwrap_or(""),
                    }),
                )?;
                Ok(PermissionRespondResult {
                    success: true,
                    degraded: false,
                    reason: None,
                    decision: Some("deny".to_string()),
                })
            }
        }
    }

    /// Look up a standing/session grant for `grant_key`. A session grant only
    /// matches within the same `session_id` (the empty-string bucket holds
    /// non-chat grants and matches only `session_id == None`).
    pub(crate) fn check_standing(
        &self,
        paths: &CodeDwellerPaths,
        grant_key: &str,
        session_id: Option<&str>,
    ) -> CommandResult<Option<PermissionStandingScope>> {
        {
            let inner = self.inner.lock().unwrap();
            let bucket = session_id.unwrap_or("");
            if inner
                .session_standing
                .get(bucket)
                .is_some_and(|keys| keys.contains(grant_key))
            {
                return Ok(Some(PermissionStandingScope::Session));
            }
            if inner.mode != BrokerMode::Healthy || inner.tamper_active {
                return Ok(None);
            }
        }
        if self
            .read_permissions(paths)?
            .standing
            .contains_key(grant_key)
        {
            Ok(Some(PermissionStandingScope::Persistent))
        } else {
            Ok(None)
        }
    }

    fn set_standing(
        &self,
        paths: &CodeDwellerPaths,
        grant_key: &str,
        scope: PermissionStandingScope,
        session_id: Option<&str>,
    ) -> CommandResult<()> {
        if matches!(scope, PermissionStandingScope::Session) {
            let _launch_guard = acquire_execution_permission_launch_guard()
                .map_err(CommandError::PermissionFailed)?;
            let mut inner = self.inner.lock().unwrap();
            let changed = inner
                .session_standing
                .entry(session_id.unwrap_or("").to_string())
                .or_default()
                .insert(grant_key.to_string());
            drop(inner);
            // Adding authority cannot invalidate a permit that was already
            // admitted. Bumping the revocation epoch here made one worker's
            // freshly-approved grant stale a sibling permit while it waited
            // for a launch/mutation barrier. Revocations and integrity loss
            // still bump the epoch below.
            let _ = changed;
            return Ok(());
        }
        if self.security_state().mode != BrokerMode::Healthy {
            return Ok(());
        }
        let current = self.read_verified_file(paths)?;
        let mut next = BTreeMap::new();
        for (action, entry) in current.standing {
            next.insert(action, entry.granted_at);
        }
        next.insert(grant_key.to_string(), Utc::now().to_rfc3339());
        self.persist_standing_change(paths, next, current.allow_counts, false)
    }

    fn revoke_session_standing(
        &self,
        paths: &CodeDwellerPaths,
        grant_key: &str,
        session_id: Option<&str>,
    ) -> bool {
        let Some(session_id) = normalized_session_id(session_id) else {
            return false;
        };
        let Ok(_launch_guard) = acquire_execution_permission_launch_guard() else {
            return false;
        };
        let mut inner = self.inner.lock().unwrap();
        let removed = inner
            .session_standing
            .get_mut(&session_id)
            .map(|keys| keys.remove(grant_key))
            .unwrap_or(false);
        if inner
            .session_standing
            .get(&session_id)
            .is_some_and(HashSet::is_empty)
        {
            inner.session_standing.remove(&session_id);
        }
        drop(inner);
        if removed {
            bump_execution_permission_revision_unlocked(paths);
        }
        removed
    }

    fn revoke_standing(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        action_type: &str,
    ) -> CommandResult<PermissionRespondResult> {
        if self.security_state().mode == BrokerMode::Healthy {
            let current = self.read_verified_file(paths)?;
            let mut next = BTreeMap::new();
            for (action, entry) in current.standing {
                if action != action_type {
                    next.insert(action, entry.granted_at);
                }
            }
            self.persist_standing_change(paths, next, current.allow_counts, true)?;
        }
        emit_permission_event(
            app,
            paths,
            ExecutionEventType::PermissionStandingRevoked,
            json!({ "actionType": action_type }),
        )?;
        Ok(PermissionRespondResult {
            success: self.security_state().mode == BrokerMode::Healthy,
            degraded: self.security_state().mode == BrokerMode::Degraded,
            reason: None,
            decision: None,
        })
    }

    fn read_permissions(&self, paths: &CodeDwellerPaths) -> CommandResult<VerifiedPermissions> {
        let verified = self.read_verified_file(paths)?;
        Ok(VerifiedPermissions {
            standing: verified
                .standing
                .into_iter()
                .map(|(action, entry)| {
                    let display = standing_display_projection(&action);
                    (
                        action,
                        PlainStanding {
                            scope: "persistent".to_string(),
                            granted_at: entry.granted_at,
                            display,
                        },
                    )
                })
                .collect(),
            allow_counts: verified.allow_counts,
        })
    }

    fn read_store(&self, paths: &CodeDwellerPaths) -> CommandResult<Option<PersistedPermissionsFile>> {
        match read_raw_file_result(paths) {
            Ok(file) => Ok(file),
            Err(error) => {
                let (reason_code, detail, malformed) = match error {
                    PermissionStoreReadError::Malformed(error) => (
                        "permission-store-malformed",
                        format!("parse permission store failed: {error}"),
                        true,
                    ),
                    PermissionStoreReadError::Unreadable(error) => (
                        "permission-store-unreadable",
                        format!("read permission store failed: {error}"),
                        false,
                    ),
                };
                let _launch_guard = acquire_execution_permission_launch_guard()
                    .map_err(CommandError::PermissionFailed)?;
                let mut inner = self.inner.lock().unwrap();
                enter_degraded(&mut inner, &detail);
                inner.session_standing.clear();
                inner.tamper_active |= malformed;
                inner.tamper_reason = Some(reason_code.to_string());
                inner.tamper_acknowledged = false;
                inner.tamper_notified = false;
                drop(inner);
                bump_execution_permission_revision_unlocked(paths);
                Err(CommandError::PermissionFailed(detail))
            }
        }
    }

    fn read_verified_file(&self, paths: &CodeDwellerPaths) -> CommandResult<VerifiedFile> {
        let empty = VerifiedFile::default();
        let (key, stored_sequence, tamper_active) = {
            let inner = self.inner.lock().unwrap();
            (inner.key.clone(), inner.sequence, inner.tamper_active)
        };
        let Some(key) = key else { return Ok(empty) };
        if tamper_active {
            return Ok(empty);
        }

        let parsed = self.read_store(paths)?.unwrap_or_else(empty_persisted_file);
        if parsed.sequence < stored_sequence {
            self.recover_from_tamper(
                paths,
                "permission-store-replay",
                "permission store replay detected (persisted sequence rolled back)",
            )?;
            return Ok(empty);
        }
        if !verify_all_entries(&key, &parsed.standing, parsed.sequence) {
            self.recover_from_tamper(
                paths,
                "permission-store-hmac-mismatch",
                "permission store signature verification failed",
            )?;
            return Ok(empty);
        }
        if parsed.sequence > stored_sequence {
            self.commit_sequence(parsed.sequence)?;
        }

        let allow_counts = match parsed.counts_hmac.as_deref() {
            Some(hmac)
                if verify_hmac(
                    &key,
                    &counts_payload(parsed.sequence, &parsed.allow_counts),
                    hmac,
                ) =>
            {
                parsed.allow_counts
            }
            _ => BTreeMap::new(),
        };
        Ok(VerifiedFile {
            standing: parsed.standing,
            allow_counts,
        })
    }

    /// Record an untrusted transition in the in-memory flags. Pure state only — no
    /// I/O, no emission, no `AppHandle`. Deduplicated on `tamper_active` so a
    /// repeated detection of the same unresolved incident does not overwrite the
    /// original reason code; `tamper_notified`/`tamper_acknowledged` are reset so a
    /// fresh distinct incident re-arms notification and the banner. Surfacing
    /// happens later, once, in `verify_and_notify` (which has an `AppHandle`).
    #[cfg(test)]
    fn raise_tamper(&self, reason_code: &str, _detail: &str) -> CommandResult<()> {
        let mut inner = self.inner.lock().unwrap();
        if inner.tamper_active {
            return Ok(());
        }
        inner.tamper_active = true;
        inner.tamper_reason = Some(reason_code.to_string());
        inner.tamper_acknowledged = false;
        inner.tamper_notified = false;
        Ok(())
    }

    fn recover_from_tamper(
        &self,
        paths: &CodeDwellerPaths,
        reason_code: &str,
        detail: &str,
    ) -> CommandResult<()> {
        let _launch_guard = acquire_execution_permission_launch_guard()
            .map_err(CommandError::PermissionFailed)?;
        let (key, next_sequence) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.tamper_active {
                return Ok(());
            }
            inner.session_standing.clear();
            // Any recovery attempt invalidates queued execution permission
            // snapshots before the broker can clear/rebuild authority.
            bump_execution_permission_revision_unlocked(paths);
            let Some(key) = inner.key.clone() else {
                enter_degraded(
                    &mut inner,
                    &format!("permission store recovery failed after {reason_code}: broker key unavailable"),
                );
                inner.tamper_active = true;
                inner.tamper_reason = Some("permission-store-recovery-failed".to_string());
                inner.tamper_acknowledged = false;
                inner.tamper_notified = false;
                return Ok(());
            };
            (key, inner.sequence + 1)
        };

        let recovery_result = (|| -> CommandResult<()> {
            let _ = quarantine_store(paths)?;
            write_fresh_signed_store(paths, &key, next_sequence)?;
            verify_fresh_signed_store(paths, &key, next_sequence)?;
            self.commit_sequence(next_sequence)?;
            Ok(())
        })();

        let mut inner = self.inner.lock().unwrap();
        inner.session_standing.clear();
        match recovery_result {
            Ok(()) => {
                inner.mode = BrokerMode::Healthy;
                inner.degraded_reason = None;
                inner.sequence = next_sequence;
                inner.tamper_active = true;
                inner.tamper_reason = Some(reason_code.to_string());
                inner.tamper_acknowledged = false;
                inner.tamper_notified = false;
            }
            Err(error) => {
                inner.mode = BrokerMode::Degraded;
                inner.degraded_reason = Some(format!(
                    "permission store recovery failed after {reason_code}: {error:?}"
                ));
                inner.tamper_active = true;
                inner.tamper_reason = Some("permission-store-recovery-failed".to_string());
                inner.tamper_acknowledged = false;
                inner.tamper_notified = false;
                let _ = append_json_line(
                    &current_daily_log_path(paths),
                    &json!({
                        "event": "permissionBrokerRecoveryFailed",
                        "reasonCode": reason_code,
                        "detail": detail,
                        "error": format!("{error:?}"),
                        "timestamp": Utc::now().to_rfc3339(),
                    }),
                );
            }
        }
        Ok(())
    }

    /// Record that the user has seen and acknowledged the active integrity
    /// incident. This stops the banner from re-nagging but never clears
    /// `tamper_active`/degraded and never restores autonomous authority.
    fn acknowledge_tamper(
        &self,
        paths: &CodeDwellerPaths,
    ) -> CommandResult<PermissionSecurityState> {
        let _launch_guard = acquire_execution_permission_launch_guard()
            .map_err(CommandError::PermissionFailed)?;
        let (reason, tamper_cleared) = {
            let verify_target = {
                let inner = self.inner.lock().unwrap();
                if inner.tamper_active && inner.mode == BrokerMode::Healthy {
                    inner.key.clone().map(|key| (key, inner.sequence))
                } else {
                    None
                }
            };
            let verified_clean_store = match verify_target {
                Some((key, sequence)) => match verify_fresh_signed_store(paths, &key, sequence) {
                    Ok(()) => true,
                    Err(error) => {
                        let mut inner = self.inner.lock().unwrap();
                        inner.mode = BrokerMode::Degraded;
                        inner.degraded_reason =
                            Some(format!("permission store recovery failed: {error:?}"));
                        inner.tamper_active = true;
                        inner.tamper_reason = Some("permission-store-recovery-failed".to_string());
                        inner.tamper_acknowledged = false;
                        inner.tamper_notified = false;
                        false
                    }
                },
                None => false,
            };
            let mut inner = self.inner.lock().unwrap();
            let untrusted = inner.tamper_active || inner.mode == BrokerMode::Degraded;
            let mut cleared = false;
            if verified_clean_store && inner.tamper_active && inner.mode == BrokerMode::Healthy {
                inner.tamper_active = false;
                inner.tamper_reason = None;
                inner.tamper_acknowledged = true;
                inner.tamper_notified = false;
                inner.degraded_reason = None;
                cleared = true;
            } else if untrusted && inner.mode != BrokerMode::Degraded {
                inner.tamper_acknowledged = true;
            }
            (
                inner
                    .tamper_reason
                    .clone()
                    .or_else(|| inner.degraded_reason.clone())
                    .unwrap_or_else(|| "unknown".to_string()),
                cleared,
            )
        };
        if tamper_cleared {
            bump_execution_permission_revision_unlocked(paths);
            append_json_line(
                &current_daily_log_path(paths),
                &json!({
                    "event": "permissionBrokerTamperAcknowledged",
                    "reasonCode": reason,
                    "tamperCleared": true,
                    "timestamp": Utc::now().to_rfc3339(),
                }),
            )?;
            return Ok(self.security_state());
        }
        let reason = {
            let inner = self.inner.lock().unwrap();
            inner
                .tamper_reason
                .clone()
                .or_else(|| inner.degraded_reason.clone())
                .unwrap_or_else(|| "unknown".to_string())
        };
        append_json_line(
            &current_daily_log_path(paths),
            &json!({
                "event": "permissionBrokerTamperAcknowledged",
                "reasonCode": reason,
                "tamperCleared": tamper_cleared,
                "timestamp": Utc::now().to_rfc3339(),
            }),
        )?;
        Ok(self.security_state())
    }

    fn persist_standing_change(
        &self,
        paths: &CodeDwellerPaths,
        standing: BTreeMap<String, String>,
        allow_counts: BTreeMap<String, u32>,
        invalidate_queued_execution: bool,
    ) -> CommandResult<()> {
        let _launch_guard = acquire_execution_permission_launch_guard()
            .map_err(CommandError::PermissionFailed)?;
        let (key, current_sequence) = {
            let inner = self.inner.lock().unwrap();
            if inner.mode != BrokerMode::Healthy || inner.tamper_active {
                return Ok(());
            }
            (
                inner.key.clone().ok_or_else(|| {
                    CommandError::PermissionFailed("broker key unavailable".to_string())
                })?,
                inner.sequence,
            )
        };
        let next_sequence = current_sequence + 1;
        let mut signed = BTreeMap::new();
        for (action_type, granted_at) in standing {
            let nonce = Uuid::new_v4().to_string();
            let hmac = sign_hmac(
                &key,
                &entry_payload(&action_type, &granted_at, &nonce, next_sequence),
            );
            signed.insert(
                action_type,
                StoredStanding {
                    scope: "persistent".to_string(),
                    granted_at,
                    nonce,
                    hmac,
                },
            );
        }
        let file = PersistedPermissionsFile {
            sequence: next_sequence,
            standing: signed,
            allow_counts: allow_counts.clone(),
            counts_hmac: Some(sign_hmac(
                &key,
                &counts_payload(next_sequence, &allow_counts),
            )),
        };
        write_permissions_file(paths, &file)?;
        self.commit_sequence(next_sequence)?;
        if invalidate_queued_execution {
            bump_execution_permission_revision_unlocked(paths);
        }
        Ok(())
    }

    fn persist_allow_counts_only(
        &self,
        paths: &CodeDwellerPaths,
        allow_counts: BTreeMap<String, u32>,
    ) -> CommandResult<()> {
        let (key, sequence) = {
            let inner = self.inner.lock().unwrap();
            if inner.mode != BrokerMode::Healthy || inner.tamper_active {
                return Ok(());
            }
            (
                inner.key.clone().ok_or_else(|| {
                    CommandError::PermissionFailed("broker key unavailable".to_string())
                })?,
                inner.sequence,
            )
        };
        let current = self.read_verified_file(paths)?;
        let file = PersistedPermissionsFile {
            sequence,
            standing: current.standing,
            allow_counts: allow_counts.clone(),
            counts_hmac: Some(sign_hmac(&key, &counts_payload(sequence, &allow_counts))),
        };
        write_permissions_file(paths, &file)
    }

    fn increment_allow_count(
        &self,
        paths: &CodeDwellerPaths,
        action_type: &str,
    ) -> CommandResult<()> {
        let mut current = self.read_verified_file(paths)?.allow_counts;
        current.insert(
            action_type.to_string(),
            current
                .get(action_type)
                .copied()
                .unwrap_or(0)
                .saturating_add(1),
        );
        self.persist_allow_counts_only(paths, current)
    }

    fn reset_allow_count(&self, paths: &CodeDwellerPaths, action_type: &str) -> CommandResult<()> {
        let mut current = self.read_verified_file(paths)?.allow_counts;
        current.insert(action_type.to_string(), 0);
        self.persist_allow_counts_only(paths, current)
    }

    fn commit_sequence(&self, next: u64) -> CommandResult<()> {
        #[cfg(test)]
        let bypass_keyring = self.inner.lock().unwrap().test_bypass_keyring;
        #[cfg(not(test))]
        let bypass_keyring = false;
        if !bypass_keyring {
            keyring_set(SEQUENCE_TARGET, &next.to_string()).map_err(|error| {
                CommandError::PermissionFailed(format!("persist permission sequence: {error}"))
            })?;
        }
        let mut inner = self.inner.lock().unwrap();
        inner.sequence = next;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PermissionStandingScope {
    Session,
    Persistent,
}

#[derive(Debug, Default)]
struct VerifiedFile {
    standing: BTreeMap<String, StoredStanding>,
    allow_counts: BTreeMap<String, u32>,
}

#[derive(Debug, Default)]
struct VerifiedPermissions {
    standing: BTreeMap<String, PlainStanding>,
    allow_counts: BTreeMap<String, u32>,
}

#[tauri::command]
pub fn permission_get_state(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
    session_id: Option<String>,
) -> CommandResult<PermissionStateSnapshot> {
    // Re-verify on every state query so a restart (or a store tampered while the
    // app runs) deterministically re-detects the incident and pushes it to the
    // banner. This is the mount-time path the frontend relies on for redisplay.
    let _ = broker.verify_and_notify(&app, paths.inner());
    broker.snapshot(paths.inner(), session_id.as_deref())
}

#[tauri::command]
pub fn permission_respond(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
    pending_tools: State<'_, PendingToolPermissions>,
    response: PermissionRespondInput,
) -> CommandResult<PermissionRespondResult> {
    if let Some(owner) = pending_tools.owner_session_id(&response.request_id) {
        if !same_session(owner.as_deref(), response.session_id.as_deref()) {
            return Ok(PermissionRespondResult {
                success: false,
                degraded: false,
                reason: Some("owner-mismatch".to_string()),
                decision: None,
            });
        }
    }
    let broker_result = if pending_tools.contains(&response.request_id) {
        Some(broker.respond_permission(&app, paths.inner(), response.clone())?)
    } else {
        None
    };
    let owner = response.session_id.clone();
    let request_id = response.request_id.clone();
    let label = decision_str(response.decision);
    let notify = |result: PermissionRespondResult| {
        if result.success {
            if let Some(session) = owner.as_deref() {
                crate::messaging_delivery::notify_status(&app, session, &format!("permission-resolved:{request_id}"),
                    &format!("Permission request resolved ({label}). Execution follows that decision."));
            }
        }
        Ok(result)
    };
    // PERM-AWAIT-001: a chat tool call that is paused at the permission boundary
    // registers a pending waiter keyed by the same id used in the prompt event.
    // Resolve that waiter first so the blocked tool call resumes (or is denied)
    // instead of leaving the broker path to no-op on an unknown request id.
    if let Some(result) =
        resolve_pending_tool_permission(pending_tools.inner(), &response, broker_result.clone())?
    {
        return notify(result);
    }
    if let Some(result) = broker_result {
        return notify(result);
    }
    notify(broker.respond_permission(&app, paths.inner(), response)?)
}

/// Resolve a paused chat tool call if `response.request_id` matches a pending
/// permission waiter. Returns `Ok(None)` when no waiter matched so the caller
/// can fall through to the standing-permission broker path.
fn resolve_pending_tool_permission(
    pending_tools: &PendingToolPermissions,
    response: &PermissionRespondInput,
    broker_result: Option<PermissionRespondResult>,
) -> CommandResult<Option<PermissionRespondResult>> {
    if !pending_tools.contains(&response.request_id) {
        return Ok(None);
    }
    let Some(decision) =
        ToolPermissionDecision::from_response_decision(decision_str(response.decision))
    else {
        return Ok(None);
    };
    // The resume-capable `permissionResolved` event is emitted by the awaiting
    // tool call once it wakes (so timeout/cancel resolutions are covered by the
    // same path); here we only deliver the decision to the waiter.
    let outcome = ToolPermissionOutcome {
        decision,
        context: response.context.clone(),
        broker_decision: broker_result
            .as_ref()
            .and_then(|result| result.decision.clone()),
        broker_success: broker_result
            .as_ref()
            .map(|result| result.success)
            .unwrap_or(false),
        broker_degraded: broker_result
            .as_ref()
            .map(|result| result.degraded)
            .unwrap_or(false),
        broker_reason: broker_result
            .as_ref()
            .and_then(|result| result.reason.clone()),
    };
    match pending_tools.respond_for_session(
        &response.request_id,
        response.session_id.as_deref(),
        outcome,
    ) {
        RespondOutcome::Resolved {
            tool_call_id: _,
            outcome,
        } => Ok(Some(PermissionRespondResult {
            success: true,
            degraded: outcome.broker_degraded,
            reason: outcome.broker_reason.clone(),
            decision: outcome
                .broker_decision
                .clone()
                .or_else(|| Some(outcome.decision.as_str().to_string())),
        })),
        // The waiter disappeared between the contains() check and respond()
        // (timeout/cancel raced the user). Report a typed stale response rather
        // than silently accepting it.
        RespondOutcome::AlreadyResolved | RespondOutcome::Unknown => {
            Ok(Some(PermissionRespondResult {
                success: false,
                degraded: false,
                reason: Some("stale-permission".to_string()),
                decision: None,
            }))
        }
    }
}

fn decision_str(decision: PermissionResponseDecision) -> &'static str {
    match decision {
        PermissionResponseDecision::Allow => "allow",
        PermissionResponseDecision::Session => "session",
        PermissionResponseDecision::Standing => "standing",
        PermissionResponseDecision::Deny => "deny",
    }
}

#[tauri::command]
pub fn permission_revoke_standing(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
    action_type: String,
) -> CommandResult<PermissionRespondResult> {
    broker.revoke_standing(&app, paths.inner(), &action_type)
}

#[tauri::command]
pub fn permission_revoke_session_standing(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
    grant_key: String,
    session_id: String,
) -> CommandResult<PermissionRespondResult> {
    let removed = broker.revoke_session_standing(paths.inner(), &grant_key, Some(&session_id));
    if removed {
        emit_permission_event(
            &app,
            paths.inner(),
            ExecutionEventType::PermissionStandingRevoked,
            json!({
                "actionType": grant_key,
                "scope": "session",
                "sessionId": session_id,
            }),
        )?;
    }
    Ok(PermissionRespondResult {
        success: removed,
        degraded: false,
        reason: if removed { None } else { Some("session-standing-not-found".to_string()) },
        decision: None,
    })
}

#[tauri::command]
pub fn permission_acknowledge_tamper(
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
) -> CommandResult<PermissionSecurityState> {
    broker.acknowledge_tamper(paths.inner())
}

// NOTE (SEC-RECOVERY): a renderer-invocable `permission_recover_broker` command
// was intentionally NOT exposed. Recovery quarantines security state, rebuilds
// the signed store, and would clear the untrusted status — a security-authority
// action that must run only behind an explicit, confirmed, dedicated security-UI
// flow. Until that flow exists, notification + acknowledgement + suspension stand
// alone; trust is restored only by repairing the store out-of-band and restarting
// (re-verified at init). The file-level recovery primitives (`quarantine_store`,
// `write_fresh_signed_store`) remain unit-tested for that future flow.

#[tauri::command]
pub fn autonomous_get_pre_approval(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<PreApprovalState> {
    read_preapproval(paths.inner())
}

/// The pre-approvable classes the settings model exposes, derived from the
/// single shared authority in `protected_boundary.rs`. Exposed so the drift
/// guard can prove the autonomous evaluator and this settings model answer
/// from ONE set rather than two diverged copies.
#[cfg(test)]
pub(crate) fn settings_pre_approvable_classes() -> &'static [&'static str] {
    registry::CAPABILITY_KEYS
}

#[tauri::command]
pub fn autonomous_set_pre_approval(
    paths: State<'_, CodeDwellerPaths>,
    pre_approved: Vec<String>,
) -> CommandResult<PreApprovalState> {
    let allowed = registry::CAPABILITY_KEYS.iter().copied().collect::<HashSet<_>>();
    let mut next = registry::migrate_preapprovals(pre_approved)
        .into_iter().filter(|item| allowed.contains(item.as_str())).collect::<Vec<_>>();
    next.sort();
    next.dedup();
    registry::save_preapprovals(&preapproval_path(paths.inner()), &next)
        .map_err(CommandError::PermissionFailed)?;
    read_preapproval(paths.inner())
}

fn read_preapproval(paths: &CodeDwellerPaths) -> CommandResult<PreApprovalState> {
    let migrated = registry::load_preapprovals(&preapproval_path(paths))
        .map_err(CommandError::PermissionFailed)?;
    let allowed = registry::CAPABILITY_KEYS.iter().copied().collect::<HashSet<_>>();
    let mut pre_approved = migrated
        .into_iter()
        .filter(|item| allowed.contains(item.as_str()))
        .collect::<Vec<_>>();
    pre_approved.sort();
    pre_approved.dedup();
    Ok(PreApprovalState {
        pre_approvable: registry::CAPABILITIES.to_vec(),
        protected_actions: registry::PROTECTED_ACTIONS.to_vec(),
        pre_approved,
    })
}

fn emit_permission_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event_type: ExecutionEventType,
    payload: serde_json::Value,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type,
            payload,
        },
    )
}

fn enter_degraded(inner: &mut PermissionInner, reason: &str) {
    inner.mode = BrokerMode::Degraded;
    inner.key = None;
    inner.degraded_reason = Some(reason.to_string());
}

/// Distinguish an absent store (`Ok(None)`) from one that exists but cannot be
/// parsed or read. Only NotFound has first-run semantics; errors preserve evidence.
fn read_raw_file_result(
    paths: &CodeDwellerPaths,
) -> Result<Option<PersistedPermissionsFile>, PermissionStoreReadError> {
    let body = match fs::read_to_string(permissions_path(paths)) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(PermissionStoreReadError::Unreadable(error)),
    };
    serde_json::from_str::<PersistedPermissionsFile>(&body)
        .map(Some)
        .map_err(PermissionStoreReadError::Malformed)
}

/// Safe, secret-free payload for the `securityTamperDetected` surface. Never
/// includes the signing key, stored signatures, or raw store contents.
fn integrity_event_payload(reason_code: &str, detail: &str) -> serde_json::Value {
    json!({
        "source": "permission-broker",
        "reasonCode": reason_code,
        "detail": detail,
        "requiresAcknowledgement": true,
        "timestamp": Utc::now().to_rfc3339(),
    })
}

/// Move a suspect permission store aside, preserving it as evidence. Returns the
/// quarantine path, or `None` if there was nothing to quarantine. Retained (and
/// unit-tested) for the future confirmed-recovery flow; not yet wired to a command.
#[allow(dead_code)]
fn quarantine_store(paths: &CodeDwellerPaths) -> CommandResult<Option<PathBuf>> {
    let path = permissions_path(paths);
    if !path.exists() {
        return Ok(None);
    }
    let dest = paths.config.join(format!(
        "permissions-quarantine-{}.json",
        // UTC + Z: unambiguous and collision-free across the DST fall-back hour,
        // when a local timestamp without offset would repeat and overwrite the
        // prior quarantine of tampered security evidence (F3-8).
        Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ")
    ));
    fs::rename(&path, &dest).map_err(|error| {
        CommandError::PermissionFailed(format!("quarantine permissions: {error}"))
    })?;
    Ok(Some(dest))
}

/// Write a fresh, empty, validly-signed store at `sequence`. Retained (and
/// unit-tested) for the future confirmed-recovery flow; not yet wired to a command.
#[allow(dead_code)]
fn write_fresh_signed_store(
    paths: &CodeDwellerPaths,
    key: &str,
    sequence: u64,
) -> CommandResult<()> {
    let allow_counts = BTreeMap::new();
    let file = PersistedPermissionsFile {
        sequence,
        standing: BTreeMap::new(),
        allow_counts: allow_counts.clone(),
        counts_hmac: Some(sign_hmac(key, &counts_payload(sequence, &allow_counts))),
    };
    write_permissions_file(paths, &file)
}

fn verify_fresh_signed_store(
    paths: &CodeDwellerPaths,
    key: &str,
    sequence: u64,
) -> CommandResult<()> {
    let parsed = read_raw_file_result(paths)
        .map_err(|error| CommandError::PermissionFailed(format!("verify replacement store: {error:?}")))?
        .ok_or_else(|| {
            CommandError::PermissionFailed(
                "verify replacement store: missing permissions store".to_string(),
            )
        })?;
    if parsed.sequence != sequence {
        return Err(CommandError::PermissionFailed(format!(
            "verify replacement store: expected sequence {sequence}, found {}",
            parsed.sequence
        )));
    }
    if !parsed.standing.is_empty() {
        return Err(CommandError::PermissionFailed(
            "verify replacement store: standing grants were not cleared".to_string(),
        ));
    }
    let counts_hmac = parsed.counts_hmac.as_deref().ok_or_else(|| {
        CommandError::PermissionFailed(
            "verify replacement store: missing counts signature".to_string(),
        )
    })?;
    if !verify_hmac(
        key,
        &counts_payload(parsed.sequence, &parsed.allow_counts),
        counts_hmac,
    ) {
        return Err(CommandError::PermissionFailed(
            "verify replacement store: counts signature mismatch".to_string(),
        ));
    }
    Ok(())
}

fn empty_persisted_file() -> PersistedPermissionsFile {
    PersistedPermissionsFile {
        sequence: 0,
        standing: BTreeMap::new(),
        allow_counts: BTreeMap::new(),
        counts_hmac: None,
    }
}

fn write_permissions_file(
    paths: &CodeDwellerPaths,
    file: &PersistedPermissionsFile,
) -> CommandResult<()> {
    let path = permissions_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::PermissionFailed(format!("create permissions dir: {error}"))
        })?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(file).map_err(|error| {
            CommandError::PermissionFailed(format!("serialize permissions: {error}"))
        })?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write temp permissions: {error}")))?;
    fs::rename(&tmp, &path)
        .map_err(|error| CommandError::PermissionFailed(format!("commit permissions: {error}")))
}

fn verify_all_entries(
    key: &str,
    standing: &BTreeMap<String, StoredStanding>,
    sequence: u64,
) -> bool {
    standing.iter().all(|(action_type, entry)| {
        entry.scope == "persistent"
            && !entry.granted_at.is_empty()
            && !entry.nonce.is_empty()
            && verify_hmac(
                key,
                &entry_payload(action_type, &entry.granted_at, &entry.nonce, sequence),
                &entry.hmac,
            )
    })
}

fn entry_payload(action_type: &str, granted_at: &str, nonce: &str, sequence: u64) -> String {
    [
        "standing",
        action_type,
        "persistent",
        granted_at,
        nonce,
        &sequence.to_string(),
    ]
    .join(FIELD_SEP)
}

fn counts_payload(sequence: u64, allow_counts: &BTreeMap<String, u32>) -> String {
    let stable = allow_counts
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    ["counts", &sequence.to_string(), &stable].join(FIELD_SEP)
}

fn sign_hmac(key: &str, payload: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key length");
    mac.update(payload.as_bytes());
    hex_encode(&mac.finalize().into_bytes())
}

fn verify_hmac(key: &str, payload: &str, signature: &str) -> bool {
    let expected = sign_hmac(key, payload);
    expected.len() == signature.len()
        && expected
            .as_bytes()
            .iter()
            .zip(signature.as_bytes())
            .fold(0u8, |diff, (left, right)| diff | (left ^ right))
            == 0
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn broker_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn keyring_get(target: &str) -> Result<Option<String>, String> {
    secure_keyring::get(target)
}

fn keyring_set(target: &str, value: &str) -> Result<(), String> {
    secure_keyring::set(target, value)
}

fn append_json_line(path: &Path, value: &serde_json::Value) -> CommandResult<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CommandError::PermissionFailed(format!("open startup log: {error}")))?;
    let line = serde_json::to_string(value).map_err(|error| {
        CommandError::PermissionFailed(format!("serialize startup log: {error}"))
    })?;
    writeln!(file, "{line}")
        .map_err(|error| CommandError::PermissionFailed(format!("write startup log: {error}")))?;
    Ok(())
}

fn permissions_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join("permissions.json")
}

fn preapproval_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join("autonomous-preapproval.json")
}

#[cfg(test)]
impl PermissionBrokerState {
    /// Build a broker with an injected key/sequence/mode for tests, bypassing the
    /// keyring and any `AppHandle`. With `app == None`, integrity detection still
    /// flips the in-memory state and records reason codes; only the live event
    /// emission is skipped.
    pub(crate) fn for_test(mode: BrokerMode, key: Option<&str>, sequence: u64) -> Self {
        let inner = PermissionInner {
            mode,
            key: key.map(|value| value.to_string()),
            sequence,
            test_bypass_keyring: true,
            ..Default::default()
        };
        Self {
            inner: Mutex::new(inner),
        }
    }

    fn tamper_active_for_test(&self) -> bool {
        self.inner.lock().unwrap().tamper_active
    }

    fn reason_for_test(&self) -> Option<String> {
        self.inner.lock().unwrap().tamper_reason.clone()
    }

    pub(crate) fn grant_session_standing_for_test(
        &self,
        paths: &CodeDwellerPaths,
        grant_key: &str,
        session_id: &str,
    ) {
        let _launch_guard = acquire_execution_permission_launch_guard()
            .expect("test permission launch barrier must be available");
        let changed = self.inner
            .lock()
            .unwrap()
            .session_standing
            .entry(session_id.to_string())
            .or_default()
            .insert(grant_key.to_string());
        if changed {
            bump_execution_permission_revision_unlocked(paths);
        }
    }


    pub(crate) fn revoke_session_standing_for_test(
        &self,
        paths: &CodeDwellerPaths,
        grant_key: &str,
        session_id: &str,
    ) -> bool {
        self.revoke_session_standing(paths, grant_key, Some(session_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-perm-{}", Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root);
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(&paths.logs).unwrap();
        paths
    }

    fn signed_file(
        key: &str,
        sequence: u64,
        standing: &[(&str, &str)],
    ) -> PersistedPermissionsFile {
        let mut signed = BTreeMap::new();
        for (action, granted_at) in standing {
            let nonce = format!("nonce-{action}");
            let hmac = sign_hmac(key, &entry_payload(action, granted_at, &nonce, sequence));
            signed.insert(
                action.to_string(),
                StoredStanding {
                    scope: "persistent".to_string(),
                    granted_at: granted_at.to_string(),
                    nonce,
                    hmac,
                },
            );
        }
        let allow_counts = BTreeMap::new();
        PersistedPermissionsFile {
            sequence,
            standing: signed,
            allow_counts: allow_counts.clone(),
            counts_hmac: Some(sign_hmac(key, &counts_payload(sequence, &allow_counts))),
        }
    }

    const KEY: &str = "test-broker-key-0123456789abcdef";

    fn startup_with_keys(
        paths: &CodeDwellerPaths,
        key: Result<Option<&str>, &str>,
        sequence: Result<Option<&str>, &str>,
    ) -> (PermissionBrokerState, Vec<String>) {
        use std::cell::RefCell;
        let values = RefCell::new(HashMap::from([
            (BROKER_KEY_TARGET.to_string(), key.map(|value| value.map(str::to_string)).map_err(str::to_string)),
            (SEQUENCE_TARGET.to_string(), sequence.map(|value| value.map(str::to_string)).map_err(str::to_string)),
        ]));
        let writes = RefCell::new(Vec::new());
        let broker = PermissionBrokerState::for_test(BrokerMode::Uninitialized, None, 0);
        broker.initialize_with_keyring(
            paths,
            |target| values.borrow().get(target).unwrap().clone(),
            |target, value| {
                writes.borrow_mut().push(target.to_string());
                values.borrow_mut().insert(target.to_string(), Ok(Some(value.to_string())));
                Ok(())
            },
        );
        (broker, writes.into_inner())
    }

    #[test]
    fn startup_missing_store_key_and_sequence_creates_healthy_signed_state() {
        let paths = temp_paths();
        assert!(!permissions_path(&paths).exists());
        let (broker, writes) = startup_with_keys(&paths, Ok(None), Ok(None));
        assert!(broker.integrity_status().is_trusted());
        let file = read_raw_file_result(&paths).unwrap().unwrap();
        assert!(file.standing.is_empty());
        assert_eq!(file.sequence, broker.inner.lock().unwrap().sequence);
        let key = broker.inner.lock().unwrap().key.clone().unwrap();
        assert!(verify_hmac(&key, &counts_payload(file.sequence, &file.allow_counts),
            file.counts_hmac.as_deref().unwrap()));
        assert_eq!(writes, vec![BROKER_KEY_TARGET, SEQUENCE_TARGET]);
    }

    #[test]
    fn startup_valid_signed_store_preserves_standing_authority() {
        let paths = temp_paths();
        write_permissions_file(&paths, &signed_file(KEY, 4, &[(registry::WRITE, "t")])).unwrap();
        let before = fs::read(permissions_path(&paths)).unwrap();
        let (broker, writes) = startup_with_keys(&paths, Ok(Some(KEY)), Ok(Some("4")));
        assert!(broker.integrity_status().is_trusted());
        assert_eq!(broker.inner.lock().unwrap().sequence, 4);
        assert!(matches!(broker.check_standing(&paths, registry::WRITE, None).unwrap(),
            Some(PermissionStandingScope::Persistent)));
        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), before);
        assert!(writes.is_empty());
    }

    #[test]
    fn startup_unsigned_legacy_store_with_known_keys_migrates_safely() {
        let paths = temp_paths();
        let mut legacy = empty_persisted_file();
        legacy.standing.insert(registry::WRITE.to_string(), StoredStanding {
            scope: "persistent".to_string(),
            granted_at: "t".to_string(),
            nonce: String::new(),
            hmac: String::new(),
        });
        write_permissions_file(&paths, &legacy).unwrap();
        let (broker, writes) = startup_with_keys(&paths, Ok(Some(KEY)), Ok(Some("0")));
        assert!(broker.integrity_status().is_trusted());
        assert!(broker.check_standing(&paths, registry::WRITE, None).unwrap().is_none());
        let migrated = read_raw_file_result(&paths).unwrap().unwrap();
        assert!(migrated.standing.is_empty());
        assert_eq!(migrated.sequence, 1);
        assert!(verify_hmac(KEY, &counts_payload(migrated.sequence, &migrated.allow_counts),
            migrated.counts_hmac.as_deref().unwrap()));
        assert!(writes.is_empty(), "legacy migration must retain the known signing key");
    }

    #[test]
    fn startup_malformed_zero_and_positive_history_preserves_suspect_bytes() {
        for sequence in ["0", "4"] {
            let paths = temp_paths();
            let suspect = b"malformed permission store evidence";
            fs::write(permissions_path(&paths), suspect).unwrap();
            let (broker, writes) = startup_with_keys(&paths, Ok(Some(KEY)), Ok(Some(sequence)));
            assert!(!broker.integrity_status().is_trusted());
            assert!(broker.tamper_active_for_test());
            assert_eq!(broker.reason_for_test().as_deref(), Some("permission-store-malformed"));
            assert_eq!(fs::read(permissions_path(&paths)).unwrap(), suspect);
            assert_eq!(fs::read_dir(&paths.config).unwrap().count(), 1, "no automatic quarantine or replacement");
            assert!(writes.is_empty());
        }
    }

    #[test]
    fn startup_malformed_store_without_keys_cannot_mint_fresh_authority() {
        let paths = temp_paths();
        fs::write(permissions_path(&paths), b"malformed evidence").unwrap();
        let (broker, writes) = startup_with_keys(&paths, Ok(None), Ok(None));
        assert!(!broker.integrity_status().is_trusted());
        assert!(writes.is_empty(), "failed store detection must not mint a broker key");
        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), b"malformed evidence");
    }

    #[test]
    fn startup_unreadable_store_is_not_missing_and_does_not_reset_keys() {
        let paths = temp_paths();
        fs::create_dir(permissions_path(&paths)).unwrap();
        let evidence = permissions_path(&paths).join("evidence");
        fs::write(&evidence, b"suspect evidence").unwrap();
        let (broker, writes) = startup_with_keys(&paths, Ok(None), Ok(None));
        assert!(matches!(broker.integrity_status(), IntegrityStatus::Degraded(_)));
        assert!(writes.is_empty(), "an unreadable store must not be treated as first-run state");
        assert!(permissions_path(&paths).is_dir());
        assert_eq!(fs::read(evidence).unwrap(), b"suspect evidence");
        assert!(read_raw_file_result(&paths).is_err());
    }

    #[test]
    fn startup_missing_key_with_signed_store_is_degraded_even_without_sequence_key() {
        for sequence in [0, 4] {
            let paths = temp_paths();
            write_permissions_file(&paths, &signed_file(KEY, sequence, &[])).unwrap();
            let before = fs::read(permissions_path(&paths)).unwrap();
            let (broker, writes) = startup_with_keys(&paths, Ok(None), Ok(None));
            assert!(matches!(broker.integrity_status(), IntegrityStatus::Degraded(_)));
            assert!(writes.is_empty());
            assert_eq!(fs::read(permissions_path(&paths)).unwrap(), before);
        }
    }

    #[test]
    fn startup_sequence_read_failure_does_not_create_zero_history() {
        let paths = temp_paths();
        write_permissions_file(&paths, &signed_file(KEY, 4, &[(registry::WRITE, "t")])).unwrap();
        let before = fs::read(permissions_path(&paths)).unwrap();
        let (broker, writes) = startup_with_keys(&paths, Ok(Some(KEY)), Err("sequence read unavailable"));
        assert!(matches!(broker.integrity_status(), IntegrityStatus::Degraded(_)));
        assert!(!broker.integrity_status().is_trusted());
        assert!(broker.check_standing(&paths, registry::WRITE, None).unwrap().is_none());
        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), before);
        assert!(writes.is_empty());
    }

    #[test]
    fn startup_malformed_sequence_is_not_fresh_zero() {
        for value in ["", "garbage", "-1", "18446744073709551616"] {
            let paths = temp_paths();
            write_permissions_file(&paths, &signed_file(KEY, 4, &[(registry::WRITE, "t")])).unwrap();
            let before = fs::read(permissions_path(&paths)).unwrap();
            let (broker, writes) = startup_with_keys(&paths, Ok(Some(KEY)), Ok(Some(value)));
            assert!(matches!(broker.integrity_status(), IntegrityStatus::Degraded(_)));
            assert!(broker.check_standing(&paths, registry::WRITE, None).unwrap().is_none());
            assert_eq!(fs::read(permissions_path(&paths)).unwrap(), before);
            assert!(writes.is_empty());
        }
    }

    #[test]
    fn startup_sequence_read_failure_without_key_cannot_mint_authority() {
        let paths = temp_paths();
        let (broker, writes) = startup_with_keys(&paths, Ok(None), Err("sequence read unavailable"));
        assert!(matches!(broker.integrity_status(), IntegrityStatus::Degraded(_)));
        assert!(writes.is_empty());
        assert!(!permissions_path(&paths).exists());
    }

    #[test]
    fn startup_missing_sequence_with_existing_key_is_degraded() {
        let paths = temp_paths();
        write_permissions_file(&paths, &signed_file(KEY, 4, &[(registry::WRITE, "t")])).unwrap();
        let before = fs::read(permissions_path(&paths)).unwrap();
        let (broker, writes) = startup_with_keys(&paths, Ok(Some(KEY)), Ok(None));
        assert!(matches!(broker.integrity_status(), IntegrityStatus::Degraded(_)));
        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), before);
        assert!(writes.is_empty());
    }

    #[test]
    fn authoritative_read_failure_does_not_become_missing_or_delete_standing() {
        let paths = temp_paths();
        let file = signed_file(KEY, 0, &[(registry::WRITE, "t")]);
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 0);
        assert!(broker.check_standing(&paths, registry::WRITE, None).unwrap().is_some());
        broker.set_standing(&paths, registry::WRITE, PermissionStandingScope::Session, Some("chat-a")).unwrap();
        let revision = execution_permission_revision(&paths);
        let before = fs::read(permissions_path(&paths)).unwrap();
        fs::remove_file(permissions_path(&paths)).unwrap();
        fs::create_dir(permissions_path(&paths)).unwrap();
        fs::write(permissions_path(&paths).join("preserved-store"), &before).unwrap();
        assert!(broker.read_permissions(&paths).is_err());
        assert!(!broker.integrity_status().is_trusted());
        assert_eq!(execution_permission_revision(&paths), revision + 1);
        assert!(broker.check_standing(&paths, registry::WRITE, Some("chat-a")).unwrap().is_none());
        assert!(permissions_path(&paths).is_dir());
        assert_eq!(fs::read(permissions_path(&paths).join("preserved-store")).unwrap(), before);
    }

    #[test]
    fn additive_permission_grant_does_not_invalidate_already_admitted_execution() {
        let paths = temp_paths();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 0);
        let initial = execution_permission_revision(&paths);

        broker
            .set_standing(
                &paths,
                registry::WRITE,
                PermissionStandingScope::Session,
                Some("chat-grant"),
            )
            .unwrap();
        assert_eq!(
            execution_permission_revision(&paths),
            initial,
            "adding authority must not stale a permit that was already authorized"
        );

        assert!(broker.revoke_session_standing(&paths, registry::WRITE, Some("chat-grant")));
        assert_eq!(
            execution_permission_revision(&paths),
            initial + 1,
            "revoking authority must still invalidate queued execution"
        );
    }

    #[test]
    fn execution_permission_mutation_waits_for_pre_resume_launch_barrier() {
        let paths = temp_paths();
        let initial = execution_permission_revision(&paths);
        let launch_guard = acquire_execution_permission_launch_guard()
            .expect("pre-resume launch barrier must be available");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread_paths = paths.clone();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            bump_execution_permission_revision(&thread_paths);
            done_tx.send(()).unwrap();
        });
        started_rx.recv().unwrap();
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err(),
            "permission mutation must not cross the final pre-resume barrier"
        );
        assert_eq!(
            execution_permission_revision(&paths),
            initial,
            "revision must remain unchanged while the target-resume barrier is held"
        );
        drop(launch_guard);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("permission mutation must continue after target resume releases the barrier");
        worker.join().unwrap();
        assert_eq!(execution_permission_revision(&paths), initial + 1);
    }

    #[test]
    fn standing_display_uses_registry_label_for_capability() {
        let display = standing_display_projection(registry::READ);

        assert_eq!(display.label, "Read local files");
        assert_eq!(display.command, None);
        assert_eq!(display.cwd, None);
    }

    // The grant scope production builds is `protected:{matched_boundary}` — the
    // classifier's hyphenated slug, not the snake_case registry key. A test
    // that spells the registry key into the scope proves nothing about a real
    // `git push` grant, which is how this displayed as an unnamed "Standing
    // permission" while the suite was green.
    #[test]
    fn production_shaped_protected_grant_keys_resolve_to_registry_labels() {
        for (boundary, expected) in [
            ("external-irreversible", "External irreversible actions"),
            ("host-persistence", "Host persistence"),
            ("os-destructive", "OS-destructive operations"),
            ("unknown-command", "Unknown / opaque execution"),
            ("arbitrary-code-evaluation", "Arbitrary code evaluation"),
            ("app-config-authority", "Code Dweller configuration"),
            ("app-boot", "Souls & boot files"),
            ("app-soul", "Souls & boot files"),
            ("app-session", "Sessions & audit history"),
            ("app-log", "Sessions & audit history"),
            ("secret-vault", "Credentials & secrets"),
        ] {
            let bare = format!("protected:{boundary}");
            assert_eq!(
                standing_display_projection(&bare).label,
                expected,
                "bare boundary {boundary}"
            );

            let command_scoped = format!(r"protected:{boundary}|cwd:e:\repo|cmd:git push");
            let display = standing_display_projection(&command_scoped);
            assert_eq!(display.label, expected, "command-scoped boundary {boundary}");
            assert_eq!(display.command.as_deref(), Some("git push"));
            assert_eq!(display.cwd.as_deref(), Some(r"E:\repo"));
        }
    }

    // A protected boundary with no registry category has no canonical name to
    // show. It must degrade to the unnamed fallback rather than borrow an
    // unrelated label, and `grant_key_definition` must say so with `None` so
    // the modal can drop the name from its copy instead of inventing one.
    #[test]
    fn a_boundary_outside_the_registry_has_no_canonical_identity() {
        let key = r"protected:unresolved-execution-effects|cwd:e:\repo|cmd:python script.py";

        assert!(grant_key_definition(key).is_none());
        assert_eq!(standing_display_projection(key).label, "Standing permission");
        assert_eq!(
            standing_display_projection(key).command.as_deref(),
            Some("python script.py")
        );
    }

    #[test]
    fn command_scoped_git_push_display_exposes_command_cwd_without_raw_key() {
        let raw = r"protected:external_irreversible|cwd:e:\sample_project|cmd:git push";
        let display = standing_display_projection(raw);

        assert_eq!(display.label, "External irreversible actions");
        assert_eq!(display.command.as_deref(), Some("git push"));
        assert_eq!(display.cwd.as_deref(), Some(r"E:\sample_project"));
        let visible = serde_json::to_string(&display).unwrap();
        assert!(!visible.contains(raw));
    }

    #[test]
    fn similarly_prefixed_command_grants_remain_independent_in_display_projection() {
        let push = r"protected:external_irreversible|cwd:e:\repo|cmd:git push";
        let push_main = r"protected:external_irreversible|cwd:e:\repo|cmd:git push origin main";
        let file = signed_file(
            KEY,
            7,
            &[
                (push, "2026-08-29T00:00:00Z"),
                (push_main, "2026-08-29T00:00:01Z"),
            ],
        );
        let paths = temp_paths();
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 7);

        let permissions = broker.read_permissions(&paths).unwrap();
        assert_eq!(permissions.standing.len(), 2);
        assert_eq!(
            permissions.standing.get(push).unwrap().display.command.as_deref(),
            Some("git push")
        );
        assert_eq!(
            permissions.standing.get(push_main).unwrap().display.command.as_deref(),
            Some("git push origin main")
        );
    }

    #[test]
    fn standing_display_projection_does_not_mutate_signed_grant_or_matching() {
        let raw = r"protected:external_irreversible|cwd:e:\repo|cmd:git push";
        let other = r"protected:external_irreversible|cwd:e:\repo|cmd:git push origin main";
        let file = signed_file(KEY, 8, &[(raw, "2026-08-29T00:00:00Z")]);
        let paths = temp_paths();
        write_permissions_file(&paths, &file).unwrap();
        let before = fs::read(permissions_path(&paths)).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 8);

        let _ = broker.read_permissions(&paths).unwrap();

        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), before);
        assert!(broker.check_standing(&paths, raw, None).unwrap().is_some());
        assert!(broker.check_standing(&paths, other, None).unwrap().is_none());
    }

    // Detection: a valid signed store loads and the broker reports trusted.
    #[test]
    fn valid_signed_store_loads_trusted() {
        let paths = temp_paths();
        let file = signed_file(KEY, 4, &[("action:write-file", "2026-06-13T00:00:00Z")]);
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 4);

        let verified = broker.read_verified_file(&paths).unwrap();
        assert!(verified.standing.contains_key("action:write-file"));
        assert!(!broker.tamper_active_for_test());
        assert!(broker.integrity_status().is_trusted());
    }

    // Detection: a modified signature is caught, the compromised standing grant
    // is removed, and the store is replaced with a valid empty signed store.
    #[test]
    fn hmac_mismatch_replaces_store_with_empty_trusted_store() {
        let paths = temp_paths();
        let mut file = signed_file(KEY, 2, &[("action:network-access", "2026-06-13T00:00:00Z")]);
        // Forge the granted_at without re-signing: signature no longer matches.
        file.standing
            .get_mut("action:network-access")
            .unwrap()
            .granted_at = "2099-01-01T00:00:00Z".to_string();
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 2);

        let verified = broker.read_verified_file(&paths).unwrap();
        assert!(verified.standing.is_empty());
        assert!(broker.tamper_active_for_test());
        assert_eq!(
            broker.reason_for_test().as_deref(),
            Some("permission-store-hmac-mismatch")
        );
        assert!(!broker.integrity_status().is_trusted());

        let replacement = read_raw_file_result(&paths)
            .unwrap()
            .expect("replacement store");
        assert!(
            replacement.standing.is_empty(),
            "old standing grants are removed"
        );
        assert_eq!(replacement.sequence, 3);
        assert!(
            verify_hmac(
                KEY,
                &counts_payload(replacement.sequence, &replacement.allow_counts),
                replacement.counts_hmac.as_deref().expect("counts hmac"),
            ),
            "replacement store verifies against the trusted broker key",
        );
    }

    // Detection: a sequence rollback (replay) is caught.
    #[test]
    fn sequence_replay_raises_tamper() {
        let paths = temp_paths();
        // File at sequence 1, but the trusted keyring sequence is 5.
        let file = signed_file(KEY, 1, &[("action:write-file", "2026-06-13T00:00:00Z")]);
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 5);

        let verified = broker.read_verified_file(&paths).unwrap();
        assert!(verified.standing.is_empty());
        assert_eq!(
            broker.reason_for_test().as_deref(),
            Some("permission-store-replay")
        );
    }

    // Detection: a present-but-unparseable store with prior history is tamper.
    #[test]
    fn malformed_with_history_raises_tamper() {
        let paths = temp_paths();
        fs::write(permissions_path(&paths), b"{ this is not valid json").unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 3);

        assert!(matches!(broker.read_verified_file(&paths), Err(CommandError::PermissionFailed(_))));
        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), b"{ this is not valid json");
        assert!(broker.tamper_active_for_test());
        assert_eq!(
            broker.reason_for_test().as_deref(),
            Some("permission-store-malformed")
        );
    }

    // Malformed input remains an integrity failure even at sequence zero.
    #[test]
    fn malformed_without_history_is_tamper_and_preserves_evidence() {
        let paths = temp_paths();
        fs::write(permissions_path(&paths), b"garbage").unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 0);

        assert!(matches!(broker.read_verified_file(&paths), Err(CommandError::PermissionFailed(_))));
        assert!(broker.tamper_active_for_test());
        assert!(!broker.integrity_status().is_trusted());
        assert_eq!(fs::read(permissions_path(&paths)).unwrap(), b"garbage");
    }

    // Detection: required signing material unavailable => degraded => not trusted.
    #[test]
    fn degraded_broker_is_not_trusted() {
        let paths = temp_paths();
        let broker = PermissionBrokerState::for_test(BrokerMode::Degraded, None, 0);
        let _ = paths;
        assert!(matches!(
            broker.integrity_status(),
            IntegrityStatus::Degraded(_)
        ));
        assert!(!broker.integrity_status().is_trusted());
    }

    // Manual behavior: an untrusted broker does not honor persisted standing even
    // though the file still contains a valid-looking grant.
    #[test]
    fn untrusted_broker_does_not_honor_persisted_standing() {
        let paths = temp_paths();
        let file = signed_file(KEY, 1, &[("action:write-file", "2026-06-13T00:00:00Z")]);
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 1);
        // Trusted: the persisted grant is honored.
        assert!(broker
            .check_standing(&paths, "action:write-file", None)
            .unwrap()
            .is_some());
        // Untrusted: the same grant is no longer honored.
        broker.raise_tamper("test", "forced").unwrap();
        assert!(broker
            .check_standing(&paths, "action:write-file", None)
            .unwrap()
            .is_none());
    }

    // SEC: a "session" grant is scoped to the chat session it was made in. It must
    // not match a different chat session, nor a non-chat (None) context. This is the
    // regression guard for session grants leaking across conversations.
    #[test]
    fn session_grant_is_scoped_to_its_chat_session() {
        let paths = temp_paths();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 0);
        let key = "action:reversible-local|rt:powershell|cwd:c:\\proj|cmd:git status";
        broker
            .set_standing(
                &paths,
                key,
                PermissionStandingScope::Session,
                Some("chat-A"),
            )
            .unwrap();

        // Same chat: honored.
        assert!(broker
            .check_standing(&paths, key, Some("chat-A"))
            .unwrap()
            .is_some());
        // Different chat: not honored (the original cross-chat bug).
        assert!(broker
            .check_standing(&paths, key, Some("chat-B"))
            .unwrap()
            .is_none());
        // Non-chat (agent/autonomous) context: not honored.
        assert!(broker.check_standing(&paths, key, None).unwrap().is_none());
    }

    // SEC: grant keys for run_command are command-scoped, so a grant for one command
    // never satisfies the check for a different command (or the same command in a
    // different cwd). Regression guard for `date` riding on a `git status` grant.
    #[test]
    fn session_grant_revoke_removes_only_exact_grant_from_exact_session() {
        let paths = temp_paths();
        let key = r"protected:external_irreversible|cwd:e:\repo|cmd:git push";
        let other = r"protected:external_irreversible|cwd:e:\repo|cmd:git push origin main";
        let file = signed_file(KEY, 1, &[(key, "2026-08-29T00:00:00Z")]);
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 1);
        for session in ["chat-A", "chat-B"] {
            broker
                .set_standing(&paths, key, PermissionStandingScope::Session, Some(session))
                .unwrap();
        }
        broker
            .set_standing(&paths, other, PermissionStandingScope::Session, Some("chat-A"))
            .unwrap();

        assert!(broker.revoke_session_standing(&paths, key, Some("chat-A")));

        let chat_a = broker.snapshot(&paths, Some("chat-A")).unwrap();
        let chat_b = broker.snapshot(&paths, Some("chat-B")).unwrap();
        assert_eq!(chat_a.session_standing.len(), 1);
        assert_eq!(chat_a.session_standing[0].grant_key, other);
        assert_eq!(chat_b.session_standing.len(), 1);
        assert_eq!(chat_b.session_standing[0].grant_key, key);
        assert!(broker.read_permissions(&paths).unwrap().standing.contains_key(key));
    }

    #[test]
    fn command_scoped_grant_key_does_not_authorize_other_commands() {
        let paths = temp_paths();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 0);
        let git_status = "action:reversible-local|rt:powershell|cwd:c:\\proj|cmd:git status";
        broker
            .set_standing(
                &paths,
                git_status,
                PermissionStandingScope::Session,
                Some("chat-A"),
            )
            .unwrap();

        // A different command in the same class/session is not authorized.
        for other in [
            "action:reversible-local|rt:powershell|cwd:c:\\proj|cmd:git log",
            "action:reversible-local|rt:powershell|cwd:c:\\proj|cmd:date",
            // Same command, different cwd.
            "action:reversible-local|rt:powershell|cwd:c:\\other|cmd:git status",
            // The bare class key (the old coarse key) must not match either.
            "action:reversible-local",
        ] {
            assert!(
                broker
                    .check_standing(&paths, other, Some("chat-A"))
                    .unwrap()
                    .is_none(),
                "grant for `git status` must not authorize `{other}`"
            );
        }
    }

    // Notification: a stable, secret-free reason code is carried on the event.
    #[test]
    fn integrity_event_payload_carries_reason_code() {
        let payload = integrity_event_payload("permission-store-hmac-mismatch", "sig failed");
        assert_eq!(payload["source"], "permission-broker");
        assert_eq!(payload["reasonCode"], "permission-store-hmac-mismatch");
        assert_eq!(payload["requiresAcknowledgement"], true);
        // No key/signature/raw-store material leaks into the payload.
        let text = payload.to_string();
        assert!(!text.contains(KEY));
    }

    // Notification dedup: a second detection of the same unresolved incident does
    // not overwrite the original reason code.
    #[test]
    fn repeated_tamper_is_deduplicated() {
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 0);
        broker
            .raise_tamper("permission-store-replay", "first")
            .unwrap();
        broker
            .raise_tamper("permission-store-hmac-mismatch", "second")
            .unwrap();
        assert_eq!(
            broker.reason_for_test().as_deref(),
            Some("permission-store-replay")
        );
    }

    // Acknowledgement after a successful automatic reset clears the incident and
    // restores broker health. It does not restore any old standing grant.
    #[test]
    fn acknowledge_after_reset_restores_broker_health() {
        let paths = temp_paths();
        let mut file = signed_file(KEY, 2, &[("action:network-access", "2026-06-13T00:00:00Z")]);
        file.standing.get_mut("action:network-access").unwrap().hmac = "deadbeef".to_string();
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 2);
        let _ = broker.read_verified_file(&paths).unwrap();
        let before_ack_revision = execution_permission_revision(&paths);

        let state = broker.acknowledge_tamper(&paths).unwrap();
        assert!(state.acknowledged);
        assert!(!state.tamper_active);
        assert!(!state.degraded);
        assert!(broker.integrity_status().is_trusted());
        assert_eq!(
            execution_permission_revision(&paths),
            before_ack_revision + 1,
            "restoring broker trust must invalidate queued execution permission snapshots",
        );
        assert!(matches!(
            broker
                .check_standing(&paths, "action:network-access", None)
                .unwrap(),
            None
        ));
    }

    // Recovery: quarantine the suspect store, write a fresh signed store, and the
    // result re-verifies as trusted with no carried-over standing.
    #[test]
    fn recovery_quarantines_and_reverifies() {
        let paths = temp_paths();
        // A tampered file with a forged grant.
        let mut file = signed_file(KEY, 2, &[("action:write-file", "2026-06-13T00:00:00Z")]);
        file.standing.get_mut("action:write-file").unwrap().hmac = "deadbeef".to_string();
        write_permissions_file(&paths, &file).unwrap();

        let quarantined = quarantine_store(&paths).unwrap().expect("quarantine path");
        assert!(quarantined.exists(), "suspect store preserved as evidence");
        assert!(
            !permissions_path(&paths).exists(),
            "suspect store moved aside"
        );

        write_fresh_signed_store(&paths, KEY, 3).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 3);
        let verified = broker.read_verified_file(&paths).unwrap();
        assert!(broker.integrity_status().is_trusted());
        assert!(
            verified.standing.is_empty(),
            "no untrusted grant carried over"
        );
        assert!(!broker.tamper_active_for_test());
    }

    // Lifecycle gate: the exact stable reason consumed by the queue-wake gate and
    // the inference-start micro-gate to suspend ALL autonomous ignition.
    #[test]
    fn lifecycle_reason_maps_each_status() {
        assert_eq!(IntegrityStatus::Trusted.lifecycle_reason(), None);
        assert_eq!(
            IntegrityStatus::Tampered("x".to_string()).lifecycle_reason(),
            Some("broker_untrusted")
        );
        assert_eq!(
            IntegrityStatus::Degraded("x".to_string()).lifecycle_reason(),
            Some("broker_degraded")
        );
        assert_eq!(
            IntegrityStatus::Initializing.lifecycle_reason(),
            Some("broker_initializing")
        );
    }

    // Lifecycle gate at the broker boundary: a trusted broker lets the lifecycle
    // proceed (None); a tampered store suspends it (`broker_untrusted`). This is
    // the precise value `wake_inner`/`run_*_from_app` branch on to refuse pumping,
    // promotion, sub-agent launch, and inference.
    #[test]
    fn untrusted_broker_suspends_lifecycle_reason() {
        let paths = temp_paths();
        let mut file = signed_file(KEY, 2, &[("action:write-file", "2026-06-13T00:00:00Z")]);
        write_permissions_file(&paths, &file).unwrap();
        let trusted_broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 2);
        let _ = trusted_broker.read_verified_file(&paths);
        assert_eq!(trusted_broker.integrity_status().lifecycle_reason(), None);

        // Now tamper the same store and re-verify with a fresh broker.
        file.standing.get_mut("action:write-file").unwrap().hmac = "deadbeef".to_string();
        write_permissions_file(&paths, &file).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 2);
        let _ = broker.read_verified_file(&paths);
        assert_eq!(
            broker.integrity_status().lifecycle_reason(),
            Some("broker_untrusted")
        );
    }

    // A degraded broker (verification infrastructure unavailable) also suspends.
    #[test]
    fn degraded_broker_suspends_lifecycle_reason() {
        let broker = PermissionBrokerState::for_test(BrokerMode::Degraded, None, 0);
        assert_eq!(
            broker.integrity_status().lifecycle_reason(),
            Some("broker_degraded")
        );
    }

    // Recovery must NOT restore trust when the rebuilt store fails verification,
    // and acknowledgement cannot pretend recovery succeeded.
    #[test]
    fn acknowledgement_cannot_restore_health_after_failed_recovery() {
        let paths = temp_paths();
        write_fresh_signed_store(&paths, "the-wrong-key", 3).unwrap();
        let broker = PermissionBrokerState::for_test(BrokerMode::Healthy, Some(KEY), 3);
        broker
            .raise_tamper("permission-store-recovery-failed", "verification failed")
            .unwrap();

        let state = broker.acknowledge_tamper(&paths).unwrap();
        assert!(!state.acknowledged);
        assert!(state.degraded);
        assert!(state.tamper_active);
        assert!(!broker.integrity_status().is_trusted());
    }
}
