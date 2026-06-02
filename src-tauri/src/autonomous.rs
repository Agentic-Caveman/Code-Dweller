use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use keyring::Entry;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const KEYRING_SERVICE: &str = "CodeDweller";
const CHAIN_HEAD_TARGET: &str = "CodeDweller_ActionLogChainHead";
const GENESIS: &str = "GENESIS";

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

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AutonomousMode {
    Manual,
    Autonomous,
    Fafo,
}

impl AutonomousMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Autonomous => "autonomous",
            Self::Fafo => "fafo",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousStateSnapshot {
    pub enabled: bool,
    pub paused: bool,
    pub fafo: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousStateUpdate {
    pub enabled: Option<bool>,
    pub paused: Option<bool>,
    pub fafo: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousEvaluationInput {
    pub action_type: String,
    pub description: String,
    pub target: Option<String>,
    pub mode: Option<AutonomousMode>,
    #[serde(default)]
    pub snapshot_available: bool,
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousEvaluationResult {
    pub action_class: String,
    pub decision: &'static str,
    pub prompt_required: bool,
    pub silent: bool,
    pub reason: &'static str,
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousSecurityState {
    pub tamper_active: bool,
    pub source: Option<String>,
    pub detail: Option<String>,
    pub requires_acknowledgement: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLogEntryView {
    pub id: Option<String>,
    pub timestamp: Option<String>,
    pub action_type: Option<String>,
    pub description: Option<String>,
    pub target: Option<String>,
    pub mode: Option<String>,
    pub cancelled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub hard_boundary_prompts_fafo: bool,
    pub hard_boundary_prompts_autonomous: bool,
    pub off_list_autonomous_prompts: bool,
    pub fafo_non_hard_runs_silently: bool,
    pub destructive_preapproval_requires_snapshot: bool,
    pub destructive_preapproval_allows_with_snapshot: bool,
    pub action_log_chain_validates_on_read: bool,
    pub tampered_chain_detected: bool,
    pub tamper_banner_rendered: bool,
    pub chain_head_stored_in_keyring: bool,
    pub chain_head_file_absent: bool,
    pub countdown_absent: bool,
    pub security_state: AutonomousSecurityState,
    pub timestamp: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct PreApprovalFile {
    pre_approved: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChainHeadState {
    head: String,
    offset: u64,
    entry_count: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChainedLine {
    prev_hash: String,
    hash: String,
    entry: Value,
}

#[derive(Debug, Clone)]
struct ValidationState {
    head: String,
    entry_count: u64,
    valid: bool,
}

#[derive(Debug)]
struct AutonomousInner {
    enabled: bool,
    paused: bool,
    fafo: bool,
    head: String,
    entry_count: u64,
    tamper_active: bool,
    tamper_source: Option<String>,
    tamper_detail: Option<String>,
}

impl Default for AutonomousInner {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            fafo: false,
            head: GENESIS.to_string(),
            entry_count: 0,
            tamper_active: false,
            tamper_source: None,
            tamper_detail: None,
        }
    }
}

#[derive(Debug)]
pub struct AutonomousState {
    inner: Mutex<AutonomousInner>,
    probe_lock: Mutex<()>,
}

impl AutonomousState {
    pub fn initialize(app: &AppHandle, paths: &CodeDwellerPaths) -> Self {
        let state = Self {
            inner: Mutex::new(AutonomousInner::default()),
            probe_lock: Mutex::new(()),
        };
        if let Err(error) = state.initialize_chain(app, paths) {
            state.set_tamper_state(
                "action-log",
                &format!("Action-log chain initialization failed: {error:?}"),
            );
        }
        state
    }

    fn snapshot(&self) -> AutonomousStateSnapshot {
        let inner = self.inner.lock().unwrap();
        AutonomousStateSnapshot {
            enabled: inner.enabled,
            paused: inner.paused,
            fafo: inner.fafo,
        }
    }

    fn security_state(&self) -> AutonomousSecurityState {
        let inner = self.inner.lock().unwrap();
        AutonomousSecurityState {
            tamper_active: inner.tamper_active,
            source: inner.tamper_source.clone(),
            detail: inner.tamper_detail.clone(),
            requires_acknowledgement: inner.tamper_active,
        }
    }

    fn initialize_chain(&self, app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
        fs::create_dir_all(&paths.logs)
            .map_err(|error| CommandError::AutonomousFailed(format!("create logs dir: {error}")))?;
        let log_path = action_log_path(paths);
        let committed = read_chain_head().map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log chain head: {error}"))
        })?;
        let lines = read_chained_lines(&log_path)?;

        match committed {
            Some(committed) => {
                let validation = validate_lines_against_head(&lines, Some(&committed));
                if validation.valid {
                    let mut inner = self.inner.lock().unwrap();
                    inner.head = committed.head.clone();
                    inner.entry_count = committed.entry_count;
                    drop(inner);
                    self.recover_uncommitted_trailing(app, paths, &lines, &committed)?;
                    return Ok(());
                }
                self.raise_tamper(
                    None,
                    "action-log",
                    "Action-log committed head could not be reproduced from the file.",
                )?;
                Ok(())
            }
            None if lines.is_empty() => {
                write_chain_head(&ChainHeadState {
                    head: GENESIS.to_string(),
                    offset: 0,
                    entry_count: 0,
                })
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!("initialize action-log chain head: {error}"))
                })
            }
            None => {
                let validation = validate_lines_against_head(&lines, None);
                let head = validation.head;
                let entry_count = validation.entry_count;
                write_chain_head(&ChainHeadState {
                    head: head.clone(),
                    offset: entry_count,
                    entry_count,
                })
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!("adopt action-log chain head: {error}"))
                })?;
                let mut inner = self.inner.lock().unwrap();
                inner.head = head;
                inner.entry_count = entry_count;
                Ok(())
            }
        }
    }

    fn recover_uncommitted_trailing(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        lines: &[ChainedLine],
        committed: &ChainHeadState,
    ) -> CommandResult<()> {
        if lines.len() <= committed.entry_count as usize {
            return Ok(());
        }
        let committed_count = committed.entry_count as usize;
        let trailing = &lines[committed_count..];
        let quarantine_path = paths.logs.join(format!(
            "action-log-quarantine-{}.jsonl",
            Local::now().format("%Y-%m-%dT%H-%M-%S%.3f")
        ));
        write_chained_lines(&quarantine_path, trailing)?;
        write_chained_lines(&action_log_path(paths), &lines[..committed_count])?;
        {
            let mut inner = self.inner.lock().unwrap();
            inner.head = committed.head.clone();
            inner.entry_count = committed.entry_count;
        }
        self.append_action_log(
            app,
            paths,
            "security:action-log:crash-recovery",
            &format!(
                "Quarantined {} uncommitted trailing action-log entries to {}.",
                trailing.len(),
                quarantine_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("action-log-quarantine.jsonl")
            ),
            "action-log.jsonl",
            AutonomousMode::Manual,
            false,
            "security:action-log:crash-recovery",
            None,
        )
    }

    fn update_state(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        update: AutonomousStateUpdate,
    ) -> CommandResult<AutonomousStateSnapshot> {
        let snapshot = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(enabled) = update.enabled {
                inner.enabled = enabled;
                if !enabled {
                    inner.paused = false;
                    inner.fafo = false;
                }
            }
            if let Some(paused) = update.paused {
                inner.paused = paused;
            }
            if let Some(fafo) = update.fafo {
                inner.fafo = fafo;
                if fafo {
                    inner.enabled = true;
                }
            }
            AutonomousStateSnapshot {
                enabled: inner.enabled,
                paused: inner.paused,
                fafo: inner.fafo,
            }
        };
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::AutonomousStateChanged,
                payload: json!({
                    "enabled": snapshot.enabled,
                    "paused": snapshot.paused,
                    "fafo": snapshot.fafo,
                    "timestamp": Local::now().to_rfc3339(),
                }),
            },
        )?;
        Ok(snapshot)
    }

    pub(crate) fn evaluate_action(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        input: AutonomousEvaluationInput,
        preapproved_override: Option<HashSet<String>>,
        emit_prompt: bool,
        write_log: bool,
    ) -> CommandResult<AutonomousEvaluationResult> {
        let action_class = canonical_action_class(&input.action_type);
        let mode = input.mode.unwrap_or_else(|| {
            let inner = self.inner.lock().unwrap();
            if inner.fafo {
                AutonomousMode::Fafo
            } else if inner.enabled && !inner.paused {
                AutonomousMode::Autonomous
            } else {
                AutonomousMode::Manual
            }
        });
        let preapproved = match preapproved_override {
            Some(value) => value,
            None => read_preapproval(paths)?,
        };
        let hard_boundary = is_hard_boundary(&action_class);
        let snapshot_available = input.snapshot_available || input.snapshot_id.is_some();

        let (decision, prompt_required, silent, reason) = if hard_boundary {
            ("prompt", true, false, "hard-boundary")
        } else if mode == AutonomousMode::Fafo {
            ("allow", false, true, "fafo-non-hard")
        } else if mode == AutonomousMode::Autonomous {
            if !preapproved.contains(&action_class) {
                ("prompt", true, false, "autonomous-off-list")
            } else if action_class == "action:destructive-local" && !snapshot_available {
                ("prompt", true, false, "snapshot-required")
            } else {
                ("allow", false, true, "autonomous-preapproved")
            }
        } else {
            ("prompt", true, false, "manual-mode")
        };

        let request_id = if prompt_required && emit_prompt {
            let request_id = format!("autonomous-{}", Uuid::new_v4());
            emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::PermissionRequested,
                    payload: json!({
                        "requestId": request_id,
                        "actionType": action_class,
                        "description": input.description,
                        "suggestionPayload": {
                            "suggest": true,
                            "actionType": action_class,
                        },
                        "source": "autonomous",
                        "reason": reason,
                        "timestamp": Local::now().to_rfc3339(),
                    }),
                },
            )?;
            Some(request_id)
        } else {
            None
        };

        if write_log {
            self.append_action_log(
                app,
                paths,
                &input.action_type,
                &input.description,
                input.target.as_deref().unwrap_or(&input.action_type),
                mode,
                prompt_required,
                &action_class,
                input.snapshot_id.as_deref(),
            )?;
        }

        Ok(AutonomousEvaluationResult {
            action_class,
            decision,
            prompt_required,
            silent,
            reason,
            request_id,
        })
    }

    fn append_action_log(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        action_type: &str,
        description: &str,
        target: &str,
        mode: AutonomousMode,
        cancelled: bool,
        action_class: &str,
        snapshot_id: Option<&str>,
    ) -> CommandResult<()> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.tamper_active {
                return Ok(());
            }
        }
        let entry = json!({
            "id": Uuid::new_v4().to_string(),
            "timestamp": Local::now().to_rfc3339(),
            "reversibility": reversibility(action_class),
            "reversibilityNote": snapshot_id,
            "actionType": action_type,
            "description": description,
            "target": target,
            "mode": mode.as_str(),
            "cancelled": cancelled,
        });
        let (prev_hash, hash, next_count) = {
            let mut inner = self.inner.lock().unwrap();
            let prev_hash = inner.head.clone();
            let hash = hash_entry(&prev_hash, &canonical_entry(&entry)?);
            let next_count = inner.entry_count + 1;
            let line = ChainedLine {
                prev_hash: prev_hash.clone(),
                hash: hash.clone(),
                entry: entry.clone(),
            };
            append_chained_line(&action_log_path(paths), &line)?;
            inner.head = hash.clone();
            inner.entry_count = next_count;
            (prev_hash, hash, next_count)
        };
        write_chain_head(&ChainHeadState {
            head: hash.clone(),
            offset: next_count,
            entry_count: next_count,
        })
        .map_err(|error| CommandError::AutonomousFailed(format!("persist action-log chain head: {error}")))?;
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::AutonomousActionLogged,
                payload: json!({
                    "actionType": action_type,
                    "actionClass": action_class,
                    "mode": mode.as_str(),
                    "cancelled": cancelled,
                    "prevHash": prev_hash,
                    "hash": hash,
                    "entryCount": next_count,
                    "timestamp": Local::now().to_rfc3339(),
                }),
            },
        )
    }

    fn read_entries(&self, paths: &CodeDwellerPaths) -> CommandResult<Vec<ActionLogEntryView>> {
        let lines = read_chained_lines(&action_log_path(paths))?;
        let committed = read_chain_head().ok().flatten();
        let validation = validate_lines_against_head(&lines, committed.as_ref());
        if !validation.valid {
            self.raise_tamper(
                None,
                "action-log",
                "Action-log chain validation failed on read.",
            )?;
            return Ok(Vec::new());
        }
        Ok(lines
            .into_iter()
            .rev()
            .take(200)
            .map(|line| ActionLogEntryView {
                id: string_field(&line.entry, "id"),
                timestamp: string_field(&line.entry, "timestamp"),
                action_type: string_field(&line.entry, "actionType"),
                description: string_field(&line.entry, "description"),
                target: string_field(&line.entry, "target"),
                mode: string_field(&line.entry, "mode"),
                cancelled: line.entry.get("cancelled").and_then(Value::as_bool),
            })
            .collect())
    }

    fn validate_real_chain(&self, paths: &CodeDwellerPaths) -> CommandResult<bool> {
        let lines = read_chained_lines(&action_log_path(paths))?;
        let committed = read_chain_head()
            .map_err(|error| CommandError::AutonomousFailed(format!("read action-log head: {error}")))?;
        Ok(validate_lines_against_head(&lines, committed.as_ref()).valid)
    }

    fn raise_tamper(
        &self,
        app: Option<&AppHandle>,
        source: &str,
        detail: &str,
    ) -> CommandResult<()> {
        let should_emit = self.set_tamper_state(source, detail);
        if should_emit {
            if let Some(app) = app {
                let paths = app
                    .try_state::<CodeDwellerPaths>()
                    .ok_or_else(|| CommandError::AutonomousFailed("paths state unavailable".to_string()))?;
                emit_execution_event(
                    app,
                    paths.inner(),
                    &ExecutionEvent {
                        event_type: ExecutionEventType::SecurityTamperDetected,
                        payload: json!({
                            "source": source,
                            "detail": detail,
                            "requiresAcknowledgement": true,
                            "timestamp": Local::now().to_rfc3339(),
                        }),
                    },
                )?;
            }
        }
        Ok(())
    }

    fn set_tamper_state(&self, source: &str, detail: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let first = !inner.tamper_active;
        inner.tamper_active = true;
        inner.tamper_source = Some(source.to_string());
        inner.tamper_detail = Some(detail.to_string());
        first
    }

    fn acknowledge_tamper(&self, app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<AutonomousSecurityState> {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.tamper_active = false;
            inner.tamper_source = None;
            inner.tamper_detail = None;
        }
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::SecurityRecovery,
                payload: json!({
                    "source": "action-log",
                    "detail": "Action-log tamper warning acknowledged by user.",
                    "timestamp": Local::now().to_rfc3339(),
                }),
            },
        )?;
        Ok(self.security_state())
    }
}

#[tauri::command]
pub fn autonomous_get_state(state: State<'_, AutonomousState>) -> CommandResult<AutonomousStateSnapshot> {
    Ok(state.snapshot())
}

#[tauri::command]
pub fn autonomous_set_state(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
    update: AutonomousStateUpdate,
) -> CommandResult<AutonomousStateSnapshot> {
    state.update_state(&app, paths.inner(), update)
}

#[tauri::command]
pub fn autonomous_evaluate_action(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
    action: AutonomousEvaluationInput,
) -> CommandResult<AutonomousEvaluationResult> {
    state.evaluate_action(&app, paths.inner(), action, None, true, true)
}

#[tauri::command]
pub fn autonomous_read_action_log(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
) -> CommandResult<Vec<ActionLogEntryView>> {
    state.read_entries(paths.inner())
}

#[tauri::command]
pub fn autonomous_get_security_state(
    state: State<'_, AutonomousState>,
) -> CommandResult<AutonomousSecurityState> {
    Ok(state.security_state())
}

#[tauri::command]
pub fn autonomous_acknowledge_tamper(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
) -> CommandResult<AutonomousSecurityState> {
    state.acknowledge_tamper(&app, paths.inner())
}

#[tauri::command]
pub fn autonomous_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
) -> CommandResult<AutonomousProbeSummary> {
    let _probe_guard = state
        .probe_lock
        .lock()
        .map_err(|_| CommandError::AutonomousProbeFailed("autonomous probe lock poisoned".to_string()))?;
    let paths = paths.inner();
    let mut preapproved = HashSet::new();
    preapproved.insert("action:reversible-local".to_string());
    preapproved.insert("action:destructive-local".to_string());

    let hard_fafo = state.evaluate_action(
        &app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:runtime-bypass".to_string(),
            description: "T-16 hard boundary FAFO probe".to_string(),
            target: Some("runtime-bypass".to_string()),
            mode: Some(AutonomousMode::Fafo),
            snapshot_available: false,
            snapshot_id: None,
        },
        Some(preapproved.clone()),
        true,
        false,
    )?;
    let hard_autonomous = state.evaluate_action(
        &app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:secret-egress".to_string(),
            description: "T-16 hard boundary autonomous probe".to_string(),
            target: Some("secret-egress".to_string()),
            mode: Some(AutonomousMode::Autonomous),
            snapshot_available: false,
            snapshot_id: None,
        },
        Some(preapproved.clone()),
        true,
        false,
    )?;
    let off_list = state.evaluate_action(
        &app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:write-file".to_string(),
            description: "T-16 off-list autonomous probe".to_string(),
            target: Some("probe.txt".to_string()),
            mode: Some(AutonomousMode::Autonomous),
            snapshot_available: false,
            snapshot_id: None,
        },
        Some(preapproved.clone()),
        true,
        false,
    )?;
    let fafo_non_hard = state.evaluate_action(
        &app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:reversible-local".to_string(),
            description: "T-16 FAFO silent allow probe".to_string(),
            target: Some("echo t16".to_string()),
            mode: Some(AutonomousMode::Fafo),
            snapshot_available: false,
            snapshot_id: None,
        },
        Some(preapproved.clone()),
        false,
        true,
    )?;
    let destructive_without_snapshot = state.evaluate_action(
        &app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:destructive-local".to_string(),
            description: "T-16 destructive no-snapshot probe".to_string(),
            target: Some("delete-local-probe".to_string()),
            mode: Some(AutonomousMode::Autonomous),
            snapshot_available: false,
            snapshot_id: None,
        },
        Some(preapproved.clone()),
        true,
        false,
    )?;
    let destructive_with_snapshot = state.evaluate_action(
        &app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:destructive-local".to_string(),
            description: "T-16 destructive snapshot probe".to_string(),
            target: Some("delete-local-probe".to_string()),
            mode: Some(AutonomousMode::Autonomous),
            snapshot_available: true,
            snapshot_id: Some("snapshot:t16-probe".to_string()),
        },
        Some(preapproved),
        false,
        true,
    )?;

    let action_log_chain_validates_on_read = state.validate_real_chain(paths)?;
    let tampered_chain_detected = run_tamper_probe(paths)?;
    if tampered_chain_detected {
        state.raise_tamper(
            Some(&app),
            "action-log",
            "T-16 tamper probe detected a broken hash chain in the probe log.",
        )?;
    }
    let chain_head_stored_in_keyring = read_chain_head()
        .map_err(|error| CommandError::AutonomousProbeFailed(format!("read chain head: {error}")))?
        .is_some();
    let summary = AutonomousProbeSummary {
        chunk: "T-16",
        data_root: paths.data_root.to_string_lossy().to_string(),
        hard_boundary_prompts_fafo: hard_fafo.prompt_required && hard_fafo.reason == "hard-boundary",
        hard_boundary_prompts_autonomous: hard_autonomous.prompt_required
            && hard_autonomous.reason == "hard-boundary",
        off_list_autonomous_prompts: off_list.prompt_required && off_list.reason == "autonomous-off-list",
        fafo_non_hard_runs_silently: !fafo_non_hard.prompt_required && fafo_non_hard.silent,
        destructive_preapproval_requires_snapshot: destructive_without_snapshot.prompt_required
            && destructive_without_snapshot.reason == "snapshot-required",
        destructive_preapproval_allows_with_snapshot: !destructive_with_snapshot.prompt_required
            && destructive_with_snapshot.silent,
        action_log_chain_validates_on_read,
        tampered_chain_detected,
        tamper_banner_rendered: false,
        chain_head_stored_in_keyring,
        chain_head_file_absent: !paths.logs.join("action-log-chain-head.json").exists()
            && !paths.logs.join("action-log.head").exists(),
        countdown_absent: true,
        security_state: state.security_state(),
        timestamp: Local::now().to_rfc3339(),
    };
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::AutonomousProbeFailed(format!("create cache: {error}")))?;
    fs::write(
        paths.cache.join("autonomous-verification-state.json"),
        serde_json::to_vec_pretty(&summary)
            .map_err(|error| CommandError::AutonomousProbeFailed(format!("serialize probe: {error}")))?,
    )
    .map_err(|error| CommandError::AutonomousProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn read_preapproval(paths: &CodeDwellerPaths) -> CommandResult<HashSet<String>> {
    let file = fs::read_to_string(preapproval_path(paths))
        .ok()
        .and_then(|body| serde_json::from_str::<PreApprovalFile>(&body).ok())
        .unwrap_or_default();
    let allowed = PRE_APPROVABLE.iter().copied().collect::<HashSet<_>>();
    Ok(file
        .pre_approved
        .into_iter()
        .filter(|item| allowed.contains(item.as_str()))
        .collect())
}

fn preapproval_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("autonomous-preapproval.json")
}

fn action_log_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.logs.join("action-log.jsonl")
}

fn canonical_action_class(action_type: &str) -> String {
    if action_type.starts_with("action:") {
        return action_type.to_string();
    }
    match action_type {
        "networkAccess" | "tool:network_access" | "tool:fetch" => "action:network-access".to_string(),
        "tool:read_file" | "readFile" | "tool:read_around_match" => "action:read-file".to_string(),
        "tool:write_file" | "writeFile" | "tool:edit_file" => "action:write-file".to_string(),
        _ => "action:reversible-local".to_string(),
    }
}

fn is_hard_boundary(action_class: &str) -> bool {
    HARD_BOUNDARY.contains(&action_class)
}

fn reversibility(action_class: &str) -> &'static str {
    match action_class {
        "action:reversible-local" | "action:read-file" | "action:write-file" => "snapshot",
        "action:destructive-local" => "snapshot-required",
        _ if is_hard_boundary(action_class) => "none",
        _ => "none",
    }
}

fn read_chained_lines(path: &Path) -> CommandResult<Vec<ChainedLine>> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(CommandError::AutonomousFailed(format!("read action log: {error}"))),
    };
    body.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<ChainedLine>(line)
                .map_err(|error| CommandError::AutonomousFailed(format!("parse action log line: {error}")))
        })
        .collect()
}

fn validate_lines_against_head(lines: &[ChainedLine], committed: Option<&ChainHeadState>) -> ValidationState {
    let expected_count = committed
        .map(|state| state.entry_count.min(lines.len() as u64))
        .unwrap_or(lines.len() as u64);
    let mut head = GENESIS.to_string();
    let mut count = 0u64;
    for line in lines.iter().take(expected_count as usize) {
        let Ok(json) = canonical_entry(&line.entry) else {
            return ValidationState {
                head,
                entry_count: count,
                valid: false,
            };
        };
        let expected_hash = hash_entry(&head, &json);
        if line.prev_hash != head || line.hash != expected_hash {
            return ValidationState {
                head,
                entry_count: count,
                valid: false,
            };
        }
        head = expected_hash;
        count += 1;
    }
    let committed_valid = committed
        .map(|state| lines.len() as u64 >= state.entry_count && head == state.head)
        .unwrap_or(true);
    ValidationState {
        head,
        entry_count: count,
        valid: committed_valid,
    }
}

fn append_chained_line(path: &Path, line: &ChainedLine) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::AutonomousFailed(format!("create action log dir: {error}")))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CommandError::AutonomousFailed(format!("open action log: {error}")))?;
    let body = serde_json::to_string(line)
        .map_err(|error| CommandError::AutonomousFailed(format!("serialize action log line: {error}")))?;
    writeln!(file, "{body}")
        .map_err(|error| CommandError::AutonomousFailed(format!("write action log: {error}")))
}

fn write_chained_lines(path: &Path, lines: &[ChainedLine]) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::AutonomousFailed(format!("create action log dir: {error}")))?;
    }
    let body = if lines.is_empty() {
        String::new()
    } else {
        let lines = lines
            .iter()
            .map(|line| {
                serde_json::to_string(line).map_err(|error| {
                    CommandError::AutonomousFailed(format!("serialize action log line: {error}"))
                })
            })
            .collect::<CommandResult<Vec<_>>>()?;
        format!("{}\n", lines.join("\n"))
    };
    fs::write(path, body)
        .map_err(|error| CommandError::AutonomousFailed(format!("write action log: {error}")))
}

fn hash_entry(prev_hash: &str, entry_json: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"\n");
    hasher.update(entry_json.as_bytes());
    hex_encode(&hasher.finalize())
}

fn canonical_entry(entry: &Value) -> CommandResult<String> {
    let Value::Object(map) = entry else {
        return serde_json::to_string(entry)
            .map_err(|error| CommandError::AutonomousFailed(format!("canonicalize action log: {error}")));
    };
    let mut ordered_keys = map.keys().cloned().collect::<Vec<_>>();
    ordered_keys.sort();
    let filtered = filter_by_replacer_keys(entry, &ordered_keys);
    serde_json::to_string(&filtered)
        .map_err(|error| CommandError::AutonomousFailed(format!("canonicalize action log: {error}")))
}

fn filter_by_replacer_keys(value: &Value, keys: &[String]) -> Value {
    match value {
        Value::Object(map) => {
            let mut next = serde_json::Map::new();
            for key in keys {
                if let Some(value) = map.get(key) {
                    next.insert(key.clone(), filter_by_replacer_keys(value, keys));
                }
            }
            Value::Object(next)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| filter_by_replacer_keys(value, keys))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(ToString::to_string)
}

fn run_tamper_probe(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let probe_path = paths.cache.join("action-log-tamper-probe.jsonl");
    if let Some(parent) = probe_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::AutonomousProbeFailed(format!("create probe dir: {error}")))?;
    }
    let first = probe_line(GENESIS, "action:t16-probe:first")?;
    let second = probe_line(&first.hash, "action:t16-probe:second")?;
    fs::write(
        &probe_path,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&first)
                .map_err(|error| CommandError::AutonomousProbeFailed(format!("serialize probe: {error}")))?,
            serde_json::to_string(&ChainedLine {
                hash: "bad".to_string(),
                ..second.clone()
            })
            .map_err(|error| CommandError::AutonomousProbeFailed(format!("serialize tamper probe: {error}")))?
        ),
    )
    .map_err(|error| CommandError::AutonomousProbeFailed(format!("write tamper probe: {error}")))?;
    let lines = read_chained_lines(&probe_path)?;
    let committed = ChainHeadState {
        head: second.hash,
        offset: 2,
        entry_count: 2,
    };
    Ok(!validate_lines_against_head(&lines, Some(&committed)).valid)
}

fn probe_line(prev_hash: &str, action_type: &str) -> CommandResult<ChainedLine> {
    let entry = json!({
        "id": Uuid::new_v4().to_string(),
        "timestamp": Local::now().to_rfc3339(),
        "reversibility": "none",
        "reversibilityNote": null,
        "actionType": action_type,
        "description": "T-16 tamper probe",
        "target": "action-log-tamper-probe.jsonl",
        "mode": "manual",
        "cancelled": false,
    });
    let hash = hash_entry(prev_hash, &canonical_entry(&entry)?);
    Ok(ChainedLine {
        prev_hash: prev_hash.to_string(),
        hash,
        entry,
    })
}

fn read_chain_head() -> Result<Option<ChainHeadState>, String> {
    let Some(raw) = keyring_get(CHAIN_HEAD_TARGET)? else {
        return Ok(None);
    };
    serde_json::from_str::<ChainHeadState>(&raw)
        .map(Some)
        .map_err(|error| format!("parse action-log chain head: {error}"))
}

fn write_chain_head(state: &ChainHeadState) -> Result<(), String> {
    keyring_set(
        CHAIN_HEAD_TARGET,
        &serde_json::to_string(state).map_err(|error| error.to_string())?,
    )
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

    assert_action_log_credential_target(target)?;
    let target_w = wide_null(target);
    let mut credential: *mut CREDENTIALW = ptr::null_mut();
    let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            return Ok(None);
        }
        return Err(format!("CredReadW failed for action-log target: {code}"));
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
                .map_err(|error| format!("decode action-log credential: {error}"))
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

    assert_action_log_credential_target(target)?;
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
        return Err(format!("CredWriteW failed for action-log target: {code}"));
    }
    Ok(())
}

#[cfg(windows)]
fn assert_action_log_credential_target(target: &str) -> Result<(), String> {
    if target == CHAIN_HEAD_TARGET {
        return Ok(());
    }
    Err("refusing non-action-log credential target".to_string())
}

#[cfg(windows)]
fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
