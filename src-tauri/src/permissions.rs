use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    secure_keyring,
    tool_permission_gate::{
        PendingToolPermissions, RespondOutcome, ToolPermissionDecision, ToolPermissionOutcome,
    },
};
use chrono::Local;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::Mutex,
};
use tauri::{AppHandle, State};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const BROKER_KEY_TARGET: &str = "CodeDweller_PermissionBrokerKey";
const SEQUENCE_TARGET: &str = "CodeDweller_PermissionStoreSequence";
const FIELD_SEP: &str = "\0";

const PRE_APPROVABLE: &[&str] = &[
    "action:reversible-local",
    "action:destructive-local",
    "action:network-access",
    "action:read-file",
    "action:write-file",
    "action:browser-read",
    "action:browser-act",
    "action:debug-read",
    "action:debug-act",
];

const HARD_BOUNDARY: &[&str] = &[
    "action:host-destructive",
    "action:secret-egress",
    "action:security-root-mutation",
    "action:host-persistence",
    "action:external-irreversible",
    "action:runtime-bypass",
    "action:browser-submit",
    "action:debug-eval",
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
}

impl PermissionBrokerState {
    pub fn initialize(paths: &CodeDwellerPaths) -> Self {
        let state = Self::default();
        state.initialize_inner(paths);
        let _ = state.write_startup_log(paths);
        state
    }

    fn initialize_inner(&self, paths: &CodeDwellerPaths) {
        let mut inner = self.inner.lock().unwrap();
        if std::env::var("CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED").is_ok() {
            enter_degraded(
                &mut inner,
                "forced degraded mode from CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED",
            );
            return;
        }

        if let Err(error) = ensure_permissions_file(paths) {
            enter_degraded(
                &mut inner,
                &format!("create permissions store failed: {error:?}"),
            );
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
                    enter_degraded(
                        &mut inner,
                        &format!("keyring unavailable during broker init: {error}"),
                    );
                    return;
                }
                fresh
            }
            Err(error) => {
                enter_degraded(
                    &mut inner,
                    &format!("keyring unavailable during broker init: {error}"),
                );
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
        description: String,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner.pending.insert(
            request_id,
            PendingPermission {
                action_type,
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
        let parsed = read_raw_file(paths).unwrap_or_else(empty_persisted_file);
        let has_standing = !parsed.standing.is_empty();
        let looks_signed = parsed
            .standing
            .values()
            .all(|entry| !entry.hmac.trim().is_empty());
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

    pub(crate) fn request_permission(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        input: PermissionRequestInput,
    ) -> CommandResult<PermissionRequestOutcome> {
        let request_id = Uuid::new_v4().to_string();
        if let Some(scope) = self.check_standing(paths, &input.action_type)? {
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

        if input.decision == PermissionResponseDecision::Standing
            && self.security_state().mode != BrokerMode::Healthy
        {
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
                self.set_standing(
                    paths,
                    &pending.action_type,
                    PermissionStandingScope::Persistent,
                )?;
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
                self.set_standing(
                    paths,
                    &pending.action_type,
                    PermissionStandingScope::Session,
                )?;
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

    pub(crate) fn check_standing(&self, paths: &CodeDwellerPaths, action_type: &str) -> CommandResult<Option<PermissionStandingScope>> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.session_standing.contains(action_type) {
                return Ok(Some(PermissionStandingScope::Session));
            }
            if inner.mode != BrokerMode::Healthy || inner.tamper_active {
                return Ok(None);
            }
        }
        if self.read_permissions(paths)?.standing.contains_key(action_type) {
            Ok(Some(PermissionStandingScope::Persistent))
        } else {
            Ok(None)
        }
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
            self.raise_tamper(
                "permission-store",
                "permission store HMAC verification failed",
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
        keyring_set(SEQUENCE_TARGET, &next.to_string()).map_err(|error| {
            CommandError::PermissionFailed(format!("persist permission sequence: {error}"))
        })?;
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
    pending_tools: State<'_, PendingToolPermissions>,
    response: PermissionRespondInput,
) -> CommandResult<PermissionRespondResult> {
    let broker_result = if pending_tools.contains(&response.request_id) {
        Some(broker.respond_permission(&app, paths.inner(), response.clone())?)
    } else {
        None
    };
    // PERM-AWAIT-001: a chat tool call that is paused at the permission boundary
    // registers a pending waiter keyed by the same id used in the prompt event.
    // Resolve that waiter first so the blocked tool call resumes (or is denied)
    // instead of leaving the broker path to no-op on an unknown request id.
    if let Some(result) =
        resolve_pending_tool_permission(pending_tools.inner(), &response, broker_result.clone())?
    {
        return Ok(result);
    }
    if let Some(result) = broker_result {
        return Ok(result);
    }
    broker.respond_permission(&app, paths.inner(), response)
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
    match pending_tools.respond(&response.request_id, outcome) {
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
pub fn autonomous_get_pre_approval(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<PreApprovalState> {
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
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::PermissionFailed(format!("create preapproval dir: {error}"))
        })?;
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(&PreApprovalFile { pre_approved: next }).map_err(|error| {
            CommandError::PermissionFailed(format!("serialize preapproval: {error}"))
        })?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write preapproval: {error}")))?;
    read_preapproval(paths.inner())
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
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::PermissionFailed(format!("create permissions dir: {error}"))
        })?;
    }
    fs::write(
        path,
        serde_json::to_vec_pretty(&empty_persisted_file()).map_err(|error| {
            CommandError::PermissionFailed(format!("serialize permissions: {error}"))
        })?,
    )
    .map_err(|error| CommandError::PermissionFailed(format!("write permissions: {error}")))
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
