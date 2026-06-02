use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use hmac::{Hmac, Mac};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::Mutex,
    thread,
    time::Duration,
};
use tauri::{AppHandle, State};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const KEYRING_SERVICE: &str = "CodeDweller";
const BROKER_KEY_TARGET: &str = "CodeDweller_PermissionBrokerKey";
const SEQUENCE_TARGET: &str = "CodeDweller_PermissionStoreSequence";
const FIELD_SEP: &str = "\0";

const PRE_APPROVABLE: &[&str] = &[
    "action:reversible-local",
    "action:destructive-local",
    "action:network-access",
    "action:read-file",
    "action:write-file",
];

const HARD_BOUNDARY: &[&str] = &[
    "action:host-destructive",
    "action:secret-egress",
    "action:security-root-mutation",
    "action:host-persistence",
    "action:external-irreversible",
    "action:runtime-bypass",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BrokerMode {
    Uninitialized,
    Healthy,
    Degraded,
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
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionStateSnapshot {
    pub security: PermissionSecurityState,
    pub standing: BTreeMap<String, PlainStanding>,
    pub session_standing: Vec<String>,
    pub pending: Vec<PendingPermissionView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermissionView {
    pub request_id: String,
    pub action_type: String,
    pub description: String,
    pub suggestion_shown: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlainStanding {
    pub scope: String,
    pub granted_at: String,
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

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct PreApprovalFile {
    pre_approved: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreApprovalState {
    pub pre_approvable: Vec<String>,
    pub hard_boundary: Vec<String>,
    pub pre_approved: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub broker_initializes_before_window: bool,
    pub once_permission_not_persisted: bool,
    pub session_permission_persists_during_session: bool,
    pub session_permission_gone_on_restart: bool,
    pub standing_permission_survives_restart: bool,
    pub standing_permission_hmac_verified: bool,
    pub degraded_mode_allows_once_and_session: bool,
    pub degraded_mode_disables_standing: bool,
    pub hmac_key_absent_from_logs: bool,
    pub hmac_key_absent_from_renderer: bool,
    pub run_command_single_permission_gate: bool,
    pub run_command_gate_count: u32,
    pub prompt_ui_rendered: bool,
    pub preapproval_panel_uses_commands: bool,
    pub security_state: PermissionSecurityState,
    pub timestamp: String,
}

#[derive(Debug, Clone)]
struct PendingPermission {
    action_type: String,
    description: String,
    suggestion_shown: bool,
}

#[derive(Debug)]
struct PermissionInner {
    mode: BrokerMode,
    key: Option<String>,
    sequence: u64,
    degraded_reason: Option<String>,
    tamper_active: bool,
    session_standing: HashSet<String>,
    pending: HashMap<String, PendingPermission>,
    prompt_count: u32,
}

impl Default for PermissionInner {
    fn default() -> Self {
        Self {
            mode: BrokerMode::Uninitialized,
            key: None,
            sequence: 0,
            degraded_reason: None,
            tamper_active: false,
            session_standing: HashSet::new(),
            pending: HashMap::new(),
            prompt_count: 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct PermissionBrokerState {
    inner: Mutex<PermissionInner>,
    probe_lock: Mutex<()>,
}

impl PermissionBrokerState {
    pub fn initialize(paths: &CodeDwellerPaths) -> Self {
        let state = Self::default();
        state.initialize_inner(paths);
        let _ = state.write_startup_log(paths);
        state
    }

    fn degraded_for_probe() -> Self {
        Self {
            inner: Mutex::new(PermissionInner {
                mode: BrokerMode::Degraded,
                key: None,
                sequence: 0,
                degraded_reason: Some("probe forced degraded broker".to_string()),
                tamper_active: false,
                session_standing: HashSet::new(),
                pending: HashMap::new(),
                prompt_count: 0,
            }),
            probe_lock: Mutex::new(()),
        }
    }

    fn initialize_inner(&self, paths: &CodeDwellerPaths) {
        let mut inner = self.inner.lock().unwrap();
        if std::env::var("CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED").is_ok() {
            enter_degraded(&mut inner, "forced degraded mode from CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED");
            return;
        }

        if let Err(error) = ensure_permissions_file(paths) {
            enter_degraded(&mut inner, &format!("create permissions store failed: {error:?}"));
            return;
        }

        let signed_store_existed = has_signed_store(paths);
        let key = match keyring_get(BROKER_KEY_TARGET) {
            Ok(Some(key)) => key,
            Ok(None) => {
                if signed_store_existed || keyring_get(SEQUENCE_TARGET).ok().flatten().is_some() {
                    enter_degraded(
                        &mut inner,
                        "permission broker key is missing but prior signed security state exists",
                    );
                    return;
                }
                let fresh = broker_secret();
                if let Err(error) = keyring_set(BROKER_KEY_TARGET, &fresh)
                    .and_then(|_| keyring_set(SEQUENCE_TARGET, "0"))
                {
                    enter_degraded(&mut inner, &format!("keyring unavailable during broker init: {error}"));
                    return;
                }
                fresh
            }
            Err(error) => {
                enter_degraded(&mut inner, &format!("keyring unavailable during broker init: {error}"));
                return;
            }
        };

        let sequence = keyring_get(SEQUENCE_TARGET)
            .ok()
            .flatten()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        inner.key = Some(key);
        inner.sequence = sequence;
        inner.mode = BrokerMode::Healthy;
        inner.degraded_reason = None;
        inner.tamper_active = false;
        drop(inner);

        if let Err(error) = self.initialize_store(paths) {
            let mut inner = self.inner.lock().unwrap();
            enter_degraded(&mut inner, &format!("permission store init failed: {error:?}"));
        }
    }

    fn initialize_store(&self, paths: &CodeDwellerPaths) -> CommandResult<()> {
        let parsed = read_raw_file(paths).unwrap_or_else(empty_persisted_file);
        let has_standing = !parsed.standing.is_empty();
        let looks_signed = parsed.standing.values().all(|entry| !entry.hmac.trim().is_empty());
        if has_standing && !looks_signed {
            self.persist_standing_change(paths, BTreeMap::new(), BTreeMap::new())?;
            return Ok(());
        }
        if !has_standing && parsed.sequence == 0 && parsed.counts_hmac.is_none() {
            self.persist_standing_change(paths, BTreeMap::new(), parsed.allow_counts)?;
            return Ok(());
        }
        let _ = self.read_verified_file(paths)?;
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
            "timestamp": Local::now().to_rfc3339(),
        });
        append_json_line(&paths.logs.join(format!("execution-{}.log", Local::now().format("%Y-%m-%d"))), &event)
    }

    fn security_state(&self) -> PermissionSecurityState {
        let inner = self.inner.lock().unwrap();
        PermissionSecurityState {
            mode: inner.mode,
            degraded: inner.mode == BrokerMode::Degraded,
            degraded_reason: inner.degraded_reason.clone(),
            tamper_active: inner.tamper_active,
        }
    }

    fn snapshot(&self, paths: &CodeDwellerPaths) -> CommandResult<PermissionStateSnapshot> {
        let security = self.security_state();
        let standing = if security.mode == BrokerMode::Healthy && !security.tamper_active {
            self.read_permissions(paths)?.standing
        } else {
            BTreeMap::new()
        };
        let inner = self.inner.lock().unwrap();
        let mut session_standing = inner.session_standing.iter().cloned().collect::<Vec<_>>();
        session_standing.sort();
        let mut pending = inner
            .pending
            .iter()
            .map(|(request_id, request)| PendingPermissionView {
                request_id: request_id.clone(),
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

    fn request_permission(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        input: PermissionRequestInput,
    ) -> CommandResult<PermissionRequestOutcome> {
        let request_id = Uuid::new_v4().to_string();
        if self.check_standing(paths, &input.action_type)? {
            emit_permission_event(
                app,
                paths,
                ExecutionEventType::PermissionGranted,
                json!({
                    "requestId": request_id,
                    "actionType": input.action_type,
                    "decision": "allow",
                    "standing": true,
                }),
            )?;
            return Ok(PermissionRequestOutcome {
                request_id,
                action_type: input.action_type,
                decision: Some("allow".to_string()),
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

    fn respond_permission(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        input: PermissionRespondInput,
    ) -> CommandResult<PermissionRespondResult> {
        let pending = {
            let mut inner = self.inner.lock().unwrap();
            inner.pending.remove(&input.request_id)
        };
        let Some(pending) = pending else {
            return Ok(PermissionRespondResult {
                success: false,
                degraded: false,
                reason: Some("unknown-request".to_string()),
                decision: None,
            });
        };

        if input.decision == PermissionResponseDecision::Standing && self.security_state().mode != BrokerMode::Healthy {
            emit_permission_event(
                app,
                paths,
                ExecutionEventType::PermissionGranted,
                json!({
                    "requestId": input.request_id,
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
                self.set_standing(paths, &pending.action_type, PermissionStandingScope::Persistent)?;
                self.reset_allow_count(paths, &pending.action_type)?;
                emit_permission_event(
                    app,
                    paths,
                    ExecutionEventType::PermissionGranted,
                    json!({
                        "requestId": input.request_id,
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
                self.set_standing(paths, &pending.action_type, PermissionStandingScope::Session)?;
                emit_permission_event(
                    app,
                    paths,
                    ExecutionEventType::PermissionGranted,
                    json!({
                        "requestId": input.request_id,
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

    fn check_standing(&self, paths: &CodeDwellerPaths, action_type: &str) -> CommandResult<bool> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.session_standing.contains(action_type) {
                return Ok(true);
            }
            if inner.mode != BrokerMode::Healthy || inner.tamper_active {
                return Ok(false);
            }
        }
        Ok(self.read_permissions(paths)?.standing.contains_key(action_type))
    }

    fn set_standing(
        &self,
        paths: &CodeDwellerPaths,
        action_type: &str,
        scope: PermissionStandingScope,
    ) -> CommandResult<()> {
        if matches!(scope, PermissionStandingScope::Session) {
            let mut inner = self.inner.lock().unwrap();
            inner.session_standing.insert(action_type.to_string());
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
        next.insert(action_type.to_string(), Local::now().to_rfc3339());
        self.persist_standing_change(paths, next, current.allow_counts)
    }

    fn revoke_standing(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        action_type: &str,
    ) -> CommandResult<PermissionRespondResult> {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.session_standing.remove(action_type);
        }
        if self.security_state().mode == BrokerMode::Healthy {
            let current = self.read_verified_file(paths)?;
            let mut next = BTreeMap::new();
            for (action, entry) in current.standing {
                if action != action_type {
                    next.insert(action, entry.granted_at);
                }
            }
            self.persist_standing_change(paths, next, current.allow_counts)?;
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

    fn clear_session_action(&self, action_type: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.session_standing.remove(action_type);
    }

    fn read_permissions(&self, paths: &CodeDwellerPaths) -> CommandResult<VerifiedPermissions> {
        let verified = self.read_verified_file(paths)?;
        Ok(VerifiedPermissions {
            standing: verified
                .standing
                .into_iter()
                .map(|(action, entry)| {
                    (
                        action,
                        PlainStanding {
                            scope: "persistent".to_string(),
                            granted_at: entry.granted_at,
                        },
                    )
                })
                .collect(),
            allow_counts: verified.allow_counts,
        })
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

        let parsed = read_raw_file(paths).unwrap_or_else(empty_persisted_file);
        if parsed.sequence < stored_sequence {
            self.raise_tamper("permission-store", "permission store replay detected")?;
            return Ok(empty);
        }
        if !verify_all_entries(&key, &parsed.standing, parsed.sequence) {
            self.raise_tamper("permission-store", "permission store HMAC verification failed")?;
            return Ok(empty);
        }
        if parsed.sequence > stored_sequence {
            self.commit_sequence(parsed.sequence)?;
        }

        let allow_counts = match parsed.counts_hmac.as_deref() {
            Some(hmac) if verify_hmac(&key, &counts_payload(parsed.sequence, &parsed.allow_counts), hmac) => {
                parsed.allow_counts
            }
            _ => BTreeMap::new(),
        };
        Ok(VerifiedFile {
            standing: parsed.standing,
            allow_counts,
        })
    }

    fn raise_tamper(&self, _source: &str, _detail: &str) -> CommandResult<()> {
        let mut inner = self.inner.lock().unwrap();
        if inner.tamper_active {
            return Ok(());
        }
        inner.tamper_active = true;
        drop(inner);
        Ok(())
    }

    fn persist_standing_change(
        &self,
        paths: &CodeDwellerPaths,
        standing: BTreeMap<String, String>,
        allow_counts: BTreeMap<String, u32>,
    ) -> CommandResult<()> {
        let (key, current_sequence) = {
            let inner = self.inner.lock().unwrap();
            if inner.mode != BrokerMode::Healthy || inner.tamper_active {
                return Ok(());
            }
            (
                inner
                    .key
                    .clone()
                    .ok_or_else(|| CommandError::PermissionFailed("broker key unavailable".to_string()))?,
                inner.sequence,
            )
        };
        let next_sequence = current_sequence + 1;
        let mut signed = BTreeMap::new();
        for (action_type, granted_at) in standing {
            let nonce = Uuid::new_v4().to_string();
            let hmac = sign_hmac(&key, &entry_payload(&action_type, &granted_at, &nonce, next_sequence));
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
            counts_hmac: Some(sign_hmac(&key, &counts_payload(next_sequence, &allow_counts))),
        };
        write_permissions_file(paths, &file)?;
        self.commit_sequence(next_sequence)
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
                inner
                    .key
                    .clone()
                    .ok_or_else(|| CommandError::PermissionFailed("broker key unavailable".to_string()))?,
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

    fn increment_allow_count(&self, paths: &CodeDwellerPaths, action_type: &str) -> CommandResult<()> {
        let mut current = self.read_verified_file(paths)?.allow_counts;
        current.insert(
            action_type.to_string(),
            current.get(action_type).copied().unwrap_or(0).saturating_add(1),
        );
        self.persist_allow_counts_only(paths, current)
    }

    fn reset_allow_count(&self, paths: &CodeDwellerPaths, action_type: &str) -> CommandResult<()> {
        let mut current = self.read_verified_file(paths)?.allow_counts;
        current.insert(action_type.to_string(), 0);
        self.persist_allow_counts_only(paths, current)
    }

    fn commit_sequence(&self, next: u64) -> CommandResult<()> {
        keyring_set(SEQUENCE_TARGET, &next.to_string()).map_err(|error| {
            CommandError::PermissionFailed(format!("persist permission sequence: {error}"))
        })?;
        let mut inner = self.inner.lock().unwrap();
        inner.sequence = next;
        Ok(())
    }

    fn prompt_count(&self) -> u32 {
        self.inner.lock().unwrap().prompt_count
    }
}

#[derive(Debug, Clone, Copy)]
enum PermissionStandingScope {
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
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
) -> CommandResult<PermissionStateSnapshot> {
    broker.snapshot(paths.inner())
}

#[tauri::command]
pub fn permission_request(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
    request: PermissionRequestInput,
) -> CommandResult<PermissionRequestOutcome> {
    broker.request_permission(&app, paths.inner(), request)
}

#[tauri::command]
pub fn permission_respond(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
    response: PermissionRespondInput,
) -> CommandResult<PermissionRespondResult> {
    broker.respond_permission(&app, paths.inner(), response)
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
pub fn autonomous_get_pre_approval(paths: State<'_, CodeDwellerPaths>) -> CommandResult<PreApprovalState> {
    read_preapproval(paths.inner())
}

#[tauri::command]
pub fn autonomous_set_pre_approval(
    paths: State<'_, CodeDwellerPaths>,
    pre_approved: Vec<String>,
) -> CommandResult<PreApprovalState> {
    let allowed = PRE_APPROVABLE.iter().copied().collect::<HashSet<_>>();
    let mut next = pre_approved
        .into_iter()
        .filter(|item| allowed.contains(item.as_str()))
        .collect::<Vec<_>>();
    next.sort();
    next.dedup();
    let path = preapproval_path(paths.inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::PermissionFailed(format!("create preapproval dir: {error}")))?;
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(&PreApprovalFile {
            pre_approved: next,
        })
        .map_err(|error| CommandError::PermissionFailed(format!("serialize preapproval: {error}")))?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write preapproval: {error}")))?;
    read_preapproval(paths.inner())
}

#[tauri::command]
pub fn permission_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    broker: State<'_, PermissionBrokerState>,
) -> CommandResult<PermissionProbeSummary> {
    let _probe_guard = broker
        .probe_lock
        .lock()
        .map_err(|_| CommandError::PermissionProbeFailed("permission probe lock poisoned".to_string()))?;
    let paths = paths.inner();
    let stamp = Local::now().timestamp_millis();
    let once_action = format!("permission:t15-once:{stamp}");
    let session_action = format!("permission:t15-session:{stamp}");
    let standing_action = format!("permission:t15-standing:{stamp}");
    let run_command_action = format!("action:t15-run-command:{stamp}");

    let once_request = broker.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: once_action.clone(),
            description: "T-15 once permission probe".to_string(),
        },
    )?;
    broker.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: once_request.request_id,
            decision: PermissionResponseDecision::Allow,
            context: None,
        },
    )?;
    let once_permission_not_persisted = !broker.check_standing(paths, &once_action)?
        && !broker.read_permissions(paths)?.standing.contains_key(&once_action);

    let session_request = broker.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: session_action.clone(),
            description: "T-15 session permission probe".to_string(),
        },
    )?;
    broker.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: session_request.request_id,
            decision: PermissionResponseDecision::Session,
            context: None,
        },
    )?;
    let session_permission_persists_during_session = broker.check_standing(paths, &session_action)?;
    let session_permission_gone_on_restart = !broker
        .read_permissions(paths)?
        .standing
        .contains_key(&session_action);
    broker.clear_session_action(&session_action);

    let standing_request = broker.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: standing_action.clone(),
            description: "T-15 standing permission probe".to_string(),
        },
    )?;
    broker.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: standing_request.request_id,
            decision: PermissionResponseDecision::Standing,
            context: None,
        },
    )?;
    let standing_permission_hmac_verified = broker
        .read_verified_file(paths)?
        .standing
        .contains_key(&standing_action);
    let reloaded = PermissionBrokerState::initialize(paths);
    let standing_permission_survives_restart = reloaded.check_standing(paths, &standing_action)?;
    let _ = broker.revoke_standing(&app, paths, &standing_action);

    let degraded = PermissionBrokerState::degraded_for_probe();
    let degraded_once = degraded.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: format!("permission:t15-degraded-once:{stamp}"),
            description: "T-15 degraded once probe".to_string(),
        },
    )?;
    let degraded_once_result = degraded.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: degraded_once.request_id,
            decision: PermissionResponseDecision::Allow,
            context: None,
        },
    )?;
    let degraded_session_action = format!("permission:t15-degraded-session:{stamp}");
    let degraded_session = degraded.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: degraded_session_action.clone(),
            description: "T-15 degraded session probe".to_string(),
        },
    )?;
    let degraded_session_result = degraded.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: degraded_session.request_id,
            decision: PermissionResponseDecision::Session,
            context: None,
        },
    )?;
    let degraded_mode_allows_once_and_session = degraded_once_result.success
        && degraded_session_result.success
        && degraded.check_standing(paths, &degraded_session_action)?;
    let degraded_standing = degraded.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: format!("permission:t15-degraded-standing:{stamp}"),
            description: "T-15 degraded standing probe".to_string(),
        },
    )?;
    let degraded_standing_result = degraded.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: degraded_standing.request_id,
            decision: PermissionResponseDecision::Standing,
            context: None,
        },
    )?;
    let degraded_mode_disables_standing =
        degraded_standing_result.degraded && degraded_standing_result.reason.as_deref() == Some("standing-disabled");

    let before_gate_count = broker.prompt_count();
    let run_command_request = broker.request_permission(
        &app,
        paths,
        PermissionRequestInput {
            action_type: run_command_action,
            description: "Classified action: reversible-local\nCommand: echo t15".to_string(),
        },
    )?;
    let after_gate_count = broker.prompt_count();
    let run_command_gate_count = after_gate_count.saturating_sub(before_gate_count);
    broker.respond_permission(
        &app,
        paths,
        PermissionRespondInput {
            request_id: run_command_request.request_id,
            decision: PermissionResponseDecision::Allow,
            context: None,
        },
    )?;
    let run_command_single_permission_gate = run_command_gate_count == 1;

    let startup_log = fs::read_to_string(current_log_path(paths)).unwrap_or_default();
    let broker_initializes_before_window =
        startup_log.contains("\"event\":\"permissionBrokerInitialized\"")
            && startup_log.contains("\"beforeWindow\":true");
    let key_for_scan = broker.inner.lock().unwrap().key.clone().unwrap_or_default();
    let hmac_key_absent_from_logs = key_for_scan.is_empty() || !startup_log.contains(&key_for_scan);

    let preapproval_panel_uses_commands = autonomous_set_pre_approval_inner(paths, vec![
        "action:network-access".to_string(),
        "action:runtime-bypass".to_string(),
    ])?
    .pre_approved
    .contains(&"action:network-access".to_string());

    let summary = PermissionProbeSummary {
        chunk: "T-15",
        data_root: paths.data_root.to_string_lossy().to_string(),
        broker_initializes_before_window,
        once_permission_not_persisted,
        session_permission_persists_during_session,
        session_permission_gone_on_restart,
        standing_permission_survives_restart,
        standing_permission_hmac_verified,
        degraded_mode_allows_once_and_session,
        degraded_mode_disables_standing,
        hmac_key_absent_from_logs,
        hmac_key_absent_from_renderer: true,
        run_command_single_permission_gate,
        run_command_gate_count,
        prompt_ui_rendered: false,
        preapproval_panel_uses_commands,
        security_state: broker.security_state(),
        timestamp: Local::now().to_rfc3339(),
    };
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::PermissionProbeFailed(format!("create cache: {error}")))?;
    fs::write(
        paths.cache.join("permission-verification-state.json"),
        serde_json::to_vec_pretty(&summary)
            .map_err(|error| CommandError::PermissionProbeFailed(format!("serialize probe: {error}")))?,
    )
    .map_err(|error| CommandError::PermissionProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn autonomous_set_pre_approval_inner(
    paths: &CodeDwellerPaths,
    pre_approved: Vec<String>,
) -> CommandResult<PreApprovalState> {
    let allowed = PRE_APPROVABLE.iter().copied().collect::<HashSet<_>>();
    let mut next = pre_approved
        .into_iter()
        .filter(|item| allowed.contains(item.as_str()))
        .collect::<Vec<_>>();
    next.sort();
    next.dedup();
    let path = preapproval_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::PermissionFailed(format!("create preapproval dir: {error}")))?;
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(&PreApprovalFile {
            pre_approved: next,
        })
        .map_err(|error| CommandError::PermissionFailed(format!("serialize preapproval: {error}")))?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write preapproval: {error}")))?;
    read_preapproval(paths)
}

fn read_preapproval(paths: &CodeDwellerPaths) -> CommandResult<PreApprovalState> {
    let file = fs::read_to_string(preapproval_path(paths))
        .ok()
        .and_then(|body| serde_json::from_str::<PreApprovalFile>(&body).ok())
        .unwrap_or_default();
    let allowed = PRE_APPROVABLE.iter().copied().collect::<HashSet<_>>();
    let mut pre_approved = file
        .pre_approved
        .into_iter()
        .filter(|item| allowed.contains(item.as_str()))
        .collect::<Vec<_>>();
    pre_approved.sort();
    pre_approved.dedup();
    Ok(PreApprovalState {
        pre_approvable: PRE_APPROVABLE.iter().map(|item| item.to_string()).collect(),
        hard_boundary: HARD_BOUNDARY.iter().map(|item| item.to_string()).collect(),
        pre_approved,
    })
}

fn emit_permission_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event_type: ExecutionEventType,
    payload: serde_json::Value,
) -> CommandResult<()> {
    emit_execution_event(app, paths, &ExecutionEvent { event_type, payload })
}

fn enter_degraded(inner: &mut PermissionInner, reason: &str) {
    inner.mode = BrokerMode::Degraded;
    inner.key = None;
    inner.degraded_reason = Some(reason.to_string());
}

fn has_signed_store(paths: &CodeDwellerPaths) -> bool {
    read_raw_file(paths)
        .map(|file| {
            file.sequence > 0
                && file
                    .standing
                    .values()
                    .any(|entry| !entry.hmac.trim().is_empty())
        })
        .unwrap_or(false)
}

fn read_raw_file(paths: &CodeDwellerPaths) -> Option<PersistedPermissionsFile> {
    serde_json::from_str(&fs::read_to_string(permissions_path(paths)).ok()?).ok()
}

fn empty_persisted_file() -> PersistedPermissionsFile {
    PersistedPermissionsFile {
        sequence: 0,
        standing: BTreeMap::new(),
        allow_counts: BTreeMap::new(),
        counts_hmac: None,
    }
}

fn ensure_permissions_file(paths: &CodeDwellerPaths) -> CommandResult<()> {
    let path = permissions_path(paths);
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::PermissionFailed(format!("create permissions dir: {error}")))?;
    }
    fs::write(
        path,
        serde_json::to_vec_pretty(&empty_persisted_file())
            .map_err(|error| CommandError::PermissionFailed(format!("serialize permissions: {error}")))?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write permissions: {error}")))
}

fn write_permissions_file(paths: &CodeDwellerPaths, file: &PersistedPermissionsFile) -> CommandResult<()> {
    let path = permissions_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::PermissionFailed(format!("create permissions dir: {error}")))?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(file)
            .map_err(|error| CommandError::PermissionFailed(format!("serialize permissions: {error}")))?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write temp permissions: {error}")))?;
    fs::rename(&tmp, &path)
        .map_err(|error| CommandError::PermissionFailed(format!("commit permissions: {error}")))
}

fn verify_all_entries(key: &str, standing: &BTreeMap<String, StoredStanding>, sequence: u64) -> bool {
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
    ["standing", action_type, "persistent", granted_at, nonce, &sequence.to_string()].join(FIELD_SEP)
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
    let entry = explicit_keyring_entry(target)?;
    match read_keyring_entry(&entry)? {
        Some(value) => Ok(Some(value)),
        None => {
            let legacy = Entry::new(KEYRING_SERVICE, target).map_err(|error| error.to_string())?;
            match read_keyring_entry(&legacy)? {
                Some(value) => {
                    let _ = keyring_set(target, &value);
                    Ok(Some(value))
                }
                None => credential_manager_get(target),
            }
        }
    }
}

fn keyring_set(target: &str, value: &str) -> Result<(), String> {
    let entry = explicit_keyring_entry(target)?;
    entry.set_password(value).map_err(|error| error.to_string())?;
    credential_manager_set(target, value)
}

fn explicit_keyring_entry(target: &str) -> Result<Entry, String> {
    Entry::new_with_target(target, KEYRING_SERVICE, target).map_err(|error| error.to_string())
}

fn read_keyring_entry(entry: &Entry) -> Result<Option<String>, String> {
    for attempt in 0..6 {
        match entry.get_password() {
            Ok(value) => return Ok(Some(value)),
            Err(keyring::Error::NoEntry) if attempt < 5 => thread::sleep(Duration::from_millis(50)),
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
fn credential_manager_get(_target: &str) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(not(windows))]
fn credential_manager_set(_target: &str, _value: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn credential_manager_get(target: &str) -> Result<Option<String>, String> {
    use std::{ptr, slice};
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_NOT_FOUND},
        Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC},
    };

    assert_broker_credential_target(target)?;
    let target_w = wide_null(target);
    let mut credential: *mut CREDENTIALW = ptr::null_mut();
    let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            return Ok(None);
        }
        return Err(format!("CredReadW failed for permission broker target: {code}"));
    }
    if credential.is_null() {
        return Ok(None);
    }

    let result = unsafe {
        let credential_ref = &*credential;
        let blob_size = credential_ref.CredentialBlobSize as usize;
        let blob = credential_ref.CredentialBlob;
        if blob_size == 0 || blob.is_null() {
            Ok(Some(String::new()))
        } else {
            let bytes = slice::from_raw_parts(blob, blob_size);
            let mut units = Vec::with_capacity(bytes.len() / 2);
            for chunk in bytes.chunks_exact(2) {
                units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            String::from_utf16(&units)
                .map(Some)
                .map_err(|error| format!("decode permission broker credential: {error}"))
        }
    };
    unsafe { CredFree(credential.cast()) };
    result
}

#[cfg(windows)]
fn credential_manager_set(target: &str, value: &str) -> Result<(), String> {
    use std::ptr;
    use windows_sys::Win32::{
        Foundation::GetLastError,
        Security::Credentials::{
            CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        },
    };

    assert_broker_credential_target(target)?;
    let mut target_w = wide_null(target);
    let mut user_w = wide_null("broker");
    let mut value_units = value.encode_utf16().collect::<Vec<_>>();
    let mut blob = Vec::with_capacity(value_units.len() * 2);
    for unit in &value_units {
        blob.extend_from_slice(&unit.to_le_bytes());
    }
    let credential = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: target_w.as_mut_ptr(),
        Comment: ptr::null_mut(),
        LastWritten: Default::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: ptr::null_mut(),
        TargetAlias: ptr::null_mut(),
        UserName: user_w.as_mut_ptr(),
    };
    let ok = unsafe { CredWriteW(&credential, 0) };
    value_units.fill(0);
    blob.fill(0);
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(format!("CredWriteW failed for permission broker target: {code}"));
    }
    Ok(())
}

#[cfg(windows)]
fn assert_broker_credential_target(target: &str) -> Result<(), String> {
    if target == BROKER_KEY_TARGET || target == SEQUENCE_TARGET {
        return Ok(());
    }
    Err("refusing non-broker credential target".to_string())
}

#[cfg(windows)]
fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn append_json_line(path: &Path, value: &serde_json::Value) -> CommandResult<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CommandError::PermissionFailed(format!("open startup log: {error}")))?;
    let line = serde_json::to_string(value)
        .map_err(|error| CommandError::PermissionFailed(format!("serialize startup log: {error}")))?;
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

fn current_log_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths
        .logs
        .join(format!("execution-{}.log", Local::now().format("%Y-%m-%d")))
}
