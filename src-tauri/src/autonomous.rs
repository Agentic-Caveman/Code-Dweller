use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    permissions::PermissionBrokerState,
    secure_keyring,
};
use crate::permission_registry as registry;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

/// Legacy, pre-v2 global chain-head target. It was a single credential shared by
/// every Code Dweller data root under the same Windows user, which let one root's
/// chain head overwrite another's (the historical Electron/Tauri root collision).
/// It is retained read-only for one-time migration and is NEVER written, renamed,
/// or deleted — a historical build may still depend on it.
const CHAIN_HEAD_TARGET_LEGACY: &str = "CodeDweller_ActionLogChainHead";
/// Prefix for the data-root-scoped chain-head target (`..._v2_<root-id>`), where
/// `root-id` is a SHA-256 hex of the normalized data root. Scoping the anchor per
/// root removes the cross-root collision and makes a mismatch against an existing
/// scoped anchor authoritative.
const CHAIN_HEAD_PREFIX: &str = "CodeDweller_ActionLogChainHead_v2_";
/// Prefix for the data-root-scoped, durable action-log incident record. Holds the
/// single authoritative recovery/acknowledgement state plus preserved evidence of
/// the previous anchor; survives restart independently of current chain validity.
const INCIDENT_PREFIX: &str = "CodeDweller_ActionLogIncident_v2_";
const ROOT_MIGRATION_PREFIX: &str = "CodeDweller_ActionLogRootMigration_v1_";
const GENESIS: &str = "GENESIS";

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AutonomousMode {
    Manual,
    Autonomous,
    Fafo,
}

impl AutonomousMode {
    pub(crate) fn as_str(self) -> &'static str {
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
    /// The session the action belongs to. Its mode governs the decision; an
    /// action with no owner falls back to the default mode rather than to
    /// whichever session is displayed (§4.1).
    #[serde(default)]
    pub session_id: Option<String>,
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
    /// The effective mode this evaluation resolved to (after applying the
    /// backend state when the caller did not pin one). The protected-boundary
    /// policy layer (SEC-POLICY-001B) needs this to route protected actions.
    pub mode: AutonomousMode,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomousSecurityState {
    pub tamper_active: bool,
    pub source: Option<String>,
    pub detail: Option<String>,
    pub requires_acknowledgement: bool,
}

#[cfg(test)]
#[derive(Debug, Clone)]
struct ActionLogEntryView {
    description: Option<String>,
    cancelled: Option<bool>,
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

/// Crash-consistency stages for genuine tamper recovery. The incident record is
/// persisted before each destructive step, so a process that dies mid-recovery
/// resumes from the last durably recorded stage rather than starting over (which
/// could create a duplicate quarantine or lose the previous anchor).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum IncidentStage {
    /// An integrity invariant could not be read or proved. Preserve history and
    /// require successful authoritative verification before acknowledgement.
    VerificationRequired,
    /// Incident recorded; the suspect active log has not yet been quarantined.
    Detected,
    /// Suspect log renamed to its quarantine name; fresh chain not yet created.
    Quarantined,
    /// Fresh active chain created (recovery-genesis written); scoped head not yet
    /// committed to the fresh head.
    FreshChain,
    /// Scoped head now points at the fresh chain; incident not yet finalized.
    HeadCommitted,
    /// Recovery complete. The incident remains unresolved until acknowledged.
    Recovered,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum IncidentStatus {
    /// Recovery has run (or is running) but the user has not acknowledged it.
    Unresolved,
    /// The user acknowledged the incident on the fresh chain. Evidence is kept.
    Acknowledged,
}

/// The single authoritative, durable action-log incident record. Stored under the
/// root-scoped [`INCIDENT_PREFIX`] keyring target: its presence is the unresolved
/// banner's source of truth (it survives restart even though the fresh chain
/// validates), and it preserves the previous anchor evidence. No signing secrets,
/// credentials, or raw log contents are ever placed here.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActionLogIncident {
    incident_id: String,
    detected_at: String,
    root_id: String,
    reason_code: String,
    #[serde(default)]
    verification_error: Option<String>,
    /// `true` when the suspect chain was internally invalid; `false` when it was
    /// internally valid but disagreed with its root-scoped anchor.
    internally_invalid: bool,
    old_head: String,
    old_entry_count: u64,
    old_target: String,
    quarantine_file: String,
    quarantine_hash: Option<String>,
    stage: IncidentStage,
    status: IncidentStatus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLogRecoveryOptions {
    incident_id: String,
    recovery_required: bool,
}

/// Protected migration intent permits crash recovery; completion prevents an
/// old source anchor from being replayed after destination authority is lost.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActionLogRootMigration {
    root_id: String,
    previous_root_id: String,
    anchor: ChainHeadState,
    previous_incident: Option<ActionLogIncident>,
    completed: bool,
}

/// Abstraction over the credential store backing the chain head and incident
/// records. Production uses [`SystemKeyStore`] (the OS Credential Manager via
/// `secure_keyring`); tests inject an in-memory store so they never read, write,
/// or delete the user's real Credential Manager records.
pub(crate) trait ChainKeyStore: std::fmt::Debug + Send + Sync {
    fn get(&self, target: &str) -> Result<Option<String>, String>;
    fn set(&self, target: &str, value: &str) -> Result<(), String>;
}

#[derive(Debug)]
struct SystemKeyStore;

impl ChainKeyStore for SystemKeyStore {
    fn get(&self, target: &str) -> Result<Option<String>, String> {
        secure_keyring::get(target)
    }
    fn set(&self, target: &str, value: &str) -> Result<(), String> {
        secure_keyring::set(target, value)
    }
}

/// The three flags that make up a session's permission mode.
///
/// §5.1 makes mode session-owned; the action-log chain and tamper state below
/// stay global, because they are a property of the data root rather than of any
/// conversation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AutonomousModes {
    enabled: bool,
    paused: bool,
    fafo: bool,
}

impl AutonomousModes {
    /// §5.1 effective posture: FAFO wins, then enabled-and-not-paused, else
    /// Manual. The single mapping shared by `evaluate_action`'s fallback and
    /// B1's parent-posture derivation, so the two cannot diverge.
    fn effective_mode(self) -> AutonomousMode {
        if self.fafo {
            AutonomousMode::Fafo
        } else if self.enabled && !self.paused {
            AutonomousMode::Autonomous
        } else {
            AutonomousMode::Manual
        }
    }
}

#[derive(Debug)]
struct AutonomousInner {
    /// Runtime mirror of each session's durable permission mode. A session is
    /// inserted only from its stored state (create/load) or an explicit session
    /// mode change; missing sessions are always Ask.
    modes_by_session: HashMap<String, AutonomousModes>,
    /// Unscoped posture for callers that genuinely have no session. Settings no
    /// longer writes this value; its default for new sessions lives in app prefs.
    unscoped_modes: AutonomousModes,
    head: String,
    entry_count: u64,
    tamper_active: bool,
    tamper_source: Option<String>,
    tamper_detail: Option<String>,
}

impl Default for AutonomousInner {
    fn default() -> Self {
        Self {
            modes_by_session: HashMap::new(),
            unscoped_modes: AutonomousModes::default(),
            head: GENESIS.to_string(),
            entry_count: 0,
            tamper_active: false,
            tamper_source: None,
            tamper_detail: None,
        }
    }
}

impl AutonomousInner {
    /// Mutable runtime posture. A missing owned session starts from Ask, never
    /// from the app-wide new-session default; create/load seed the durable value.
    #[cfg(test)]
    fn modes_mut(&mut self, session_id: Option<&str>) -> &mut AutonomousModes {
        match session_id.filter(|id| !id.is_empty()) {
            Some(session_id) => self
                .modes_by_session
                .entry(session_id.to_string())
                .or_default(),
            None => &mut self.unscoped_modes,
        }
    }

    /// Read-only posture. Missing/legacy owned sessions fail closed to Ask.
    fn modes(&self, session_id: Option<&str>) -> AutonomousModes {
        match session_id.filter(|id| !id.is_empty()) {
            Some(session_id) => self
                .modes_by_session
                .get(session_id)
                .copied()
                .unwrap_or_default(),
            None => self.unscoped_modes,
        }
    }
}

#[derive(Debug)]
pub struct AutonomousState {
    inner: Mutex<AutonomousInner>,
    keystore: Box<dyn ChainKeyStore>,
    /// Data-root-scoped chain-head credential target.
    head_target: String,
    /// Data-root-scoped durable incident credential target.
    incident_target: String,
    /// SHA-256 hex identity of the active data root (recorded in incidents).
    root_id: String,
}

impl AutonomousState {
    pub fn initialize(app: &AppHandle, paths: &CodeDwellerPaths) -> Self {
        let state = Self::new(paths, Box::new(SystemKeyStore));
        if let Err(error) = state.initialize_chain(Some(app), paths) {
            state.set_tamper_state(
                "action-log",
                &format!("Action-log chain initialization failed: {error:?}"),
            );
        }
        state
    }

    /// Construct the state with an explicit keystore. Shared by production
    /// (`SystemKeyStore`) and tests (an in-memory store). Derives the root-scoped
    /// targets from the active data root; performs no I/O.
    fn new(paths: &CodeDwellerPaths, keystore: Box<dyn ChainKeyStore>) -> Self {
        let root_id = data_root_id(paths);
        Self {
            inner: Mutex::new(AutonomousInner::default()),
            keystore,
            head_target: format!("{CHAIN_HEAD_PREFIX}{root_id}"),
            incident_target: format!("{INCIDENT_PREFIX}{root_id}"),
            root_id,
        }
    }

    /// The permission posture for one session. `None` is reserved for callers
    /// that genuinely have no session; it is not the Settings new-session default.
    pub(crate) fn snapshot_for(&self, session_id: Option<&str>) -> AutonomousStateSnapshot {
        let modes = self.inner.lock().unwrap().modes(session_id);
        AutonomousStateSnapshot {
            enabled: modes.enabled,
            paused: modes.paused,
            fafo: modes.fafo,
        }
    }

    /// B1: the EFFECTIVE posture of one session - the same mapping
    /// `evaluate_action` applies when the caller does not pin a mode. This is
    /// what a delegated run derives from its parent session on every turn
    /// (never copied at spawn), so a posture change reaches already-running
    /// workers from their next turn.
    pub(crate) fn effective_mode_for_session(&self, session_id: &str) -> AutonomousMode {
        let modes = self.inner.lock().unwrap().modes(Some(session_id));
        modes.effective_mode()
    }

    /// PLAN-GATE-001: true when the user-facing permission mode is "ask" —
    /// the exact mirror of the frontend `deriveMode` (autonomousModeStore.ts).
    pub fn permission_mode_is_ask_for_session(&self, session_id: Option<&str>) -> bool {
        let snapshot = self.snapshot_for(session_id);
        !snapshot.fafo && !(snapshot.enabled && !snapshot.paused)
    }

    /// Hydrate the runtime mirror from one session's durable permission mode.
    /// This is an exact seed, not an ongoing link to Settings.
    pub(crate) fn seed_permission_mode(&self, session_id: &str, permission_mode: &str) {
        if session_id.trim().is_empty() {
            return;
        }
        let modes = match permission_mode {
            "autonomous" => AutonomousModes { enabled: true, paused: false, fafo: false },
            "fafo" => AutonomousModes { enabled: true, paused: false, fafo: true },
            _ => AutonomousModes::default(),
        };
        self.inner
            .lock()
            .unwrap()
            .modes_by_session
            .insert(session_id.to_string(), modes);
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

    // -- chain-head / incident persistence (keystore-backed) ----------------

    fn read_chain_head(&self, target: &str) -> Result<Option<ChainHeadState>, String> {
        let Some(raw) = self.keystore.get(target)? else {
            return Ok(None);
        };
        serde_json::from_str::<ChainHeadState>(&raw)
            .map(Some)
            .map_err(|error| format!("parse action-log chain head: {error}"))
    }

    fn write_chain_head(&self, target: &str, state: &ChainHeadState) -> Result<(), String> {
        let body = serde_json::to_string(state).map_err(|error| error.to_string())?;
        self.keystore.set(target, &body)
    }

    fn read_incident(&self) -> Result<Option<ActionLogIncident>, String> {
        let Some(raw) = self.keystore.get(&self.incident_target)? else {
            return Ok(None);
        };
        serde_json::from_str::<ActionLogIncident>(&raw)
            .map(Some)
            .map_err(|error| format!("parse action-log incident: {error}"))
    }

    fn persist_incident(&self, incident: &ActionLogIncident) -> CommandResult<()> {
        let body = serde_json::to_string(incident)
            .map_err(|error| CommandError::AutonomousFailed(error.to_string()))?;
        self.keystore
            .set(&self.incident_target, &body)
            .map_err(|error| {
                CommandError::AutonomousFailed(format!("record action-log incident: {error}"))
            })
    }

    /// Adopt a moved log only when its entire history matches the previous
    /// root's protected anchor. Existing destination authority is never replaced,
    /// and the previous root's credentials and evidence remain untouched.
    fn migrate_chain_head_from_root(
        &self,
        paths: &CodeDwellerPaths,
        previous_root: &Path,
    ) -> CommandResult<bool> {
        if !previous_root.is_absolute() || !paths.data_root.is_absolute() {
            return Err(CommandError::AutonomousFailed(
                "action-log migration requires absolute data-root paths".to_string(),
            ));
        }
        if normalized_root_identity(previous_root) == normalized_root_identity(&paths.data_root) {
            return Ok(false);
        }
        let destination_anchor = self.read_chain_head(&self.head_target).map_err(|error| {
            CommandError::AutonomousFailed(format!("read destination action-log anchor: {error}"))
        })?;
        let previous = CodeDwellerPaths::for_data_root(previous_root.to_path_buf());
        let previous_id = data_root_id(&previous);
        let migration_target = format!("{ROOT_MIGRATION_PREFIX}{}", self.root_id);
        let raw = self.keystore.get(&migration_target).map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log root migration: {error}"))
        })?;
        let existing: Option<ActionLogRootMigration> = raw.as_deref().map(serde_json::from_str)
            .transpose().map_err(|error| {
                CommandError::AutonomousFailed(format!("parse action-log root migration: {error}"))
            })?;
        if existing.as_ref().is_some_and(|migration|
            migration.root_id != self.root_id
                || (destination_anchor.is_none() && migration.previous_root_id != previous_id))
        {
            return Err(CommandError::AutonomousFailed(
                "action-log migration record belongs to different data roots".to_string(),
            ));
        }
        let persist_migration = |migration: &ActionLogRootMigration| -> CommandResult<()> {
            let body = serde_json::to_string(migration).map_err(|error| {
                CommandError::AutonomousFailed(format!("serialize action-log migration: {error}"))
            })?;
            self.keystore.set(&migration_target, &body).map_err(|error| {
                CommandError::AutonomousFailed(format!("persist action-log migration: {error}"))
            })
        };
        if destination_anchor.is_some() {
            if let Some(mut migration) = existing.filter(|migration| !migration.completed) {
                self.sync_head_from_fresh_chain(paths)?;
                migration.completed = true;
                persist_migration(&migration)?;
            }
            return Ok(false);
        }
        if existing.as_ref().is_some_and(|migration| migration.completed) {
            return Err(CommandError::AutonomousFailed(
                "previously migrated data root has lost its protected anchor; refusing to replay the old migration".to_string(),
            ));
        }
        let new_migration = existing.is_none();
        let mut migration = if let Some(migration) = existing {
            migration
        } else {
            let previous_target = format!("{CHAIN_HEAD_PREFIX}{previous_id}");
            let Some(anchor) = self.read_chain_head(&previous_target).map_err(|error| {
                CommandError::AutonomousFailed(format!("read previous data-root action-log anchor: {error}"))
            })? else {
                return Ok(false);
            };
            let target = format!("{INCIDENT_PREFIX}{previous_id}");
            let raw = self.keystore.get(&target).map_err(|error| {
                CommandError::AutonomousFailed(format!("read previous action-log incident: {error}"))
            })?;
            let previous_incident = raw.as_deref().map(serde_json::from_str).transpose()
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!("parse previous action-log incident: {error}"))
                })?;
            ActionLogRootMigration {
                root_id: self.root_id.clone(), previous_root_id: previous_id.clone(),
                anchor, previous_incident, completed: false,
            }
        };
        let lines = read_chained_lines(&action_log_path(paths))?;
        let validation = validate_lines_against_head(&lines, Some(&migration.anchor));
        if !validation.valid
            || validation.entry_count != lines.len() as u64
            || !validate_lines_against_head(&lines, None).valid
        {
            return Err(CommandError::AutonomousFailed(
                "moved action log does not exactly match the previous data-root protected anchor; migration refused".to_string(),
            ));
        }
        // Preserve an unresolved source incident as well as its chain anchor.
        // Persist it first so a failed head write cannot discard that obligation.
        let destination_incident = self.read_incident().map_err(|error| {
            CommandError::AutonomousFailed(format!("read destination action-log incident: {error}"))
        })?;
        if let Some(incident) = migration.previous_incident.as_ref() {
            if incident.root_id != previous_id {
                return Err(CommandError::AutonomousFailed(
                    "previous action-log incident belongs to another data root".to_string(),
                ));
            }
            if incident.status == IncidentStatus::Unresolved && destination_incident.as_ref()
                .is_some_and(|current| current.incident_id != incident.incident_id)
            {
                return Err(CommandError::AutonomousFailed(
                    "data roots have different unresolved incidents; complete previous-root recovery before migration".to_string(),
                ));
            }
        }
        // Record intent before either credential write. A failed write can resume
        // from this protected snapshot without trusting a newly changed source.
        if new_migration {
            persist_migration(&migration)?;
        }
        if destination_incident.is_none() {
            if let Some(mut incident) = migration.previous_incident.clone() {
                incident.root_id = self.root_id.clone();
                self.persist_incident(&incident)?;
            }
        }
        self.write_chain_head(&self.head_target, &migration.anchor).map_err(|error| {
            CommandError::AutonomousFailed(format!("migrate verified action-log anchor: {error}"))
        })?;
        self.sync_head_from_fresh_chain(paths)?;
        migration.completed = true;
        persist_migration(&migration)?;
        Ok(true)
    }

    /// Turn an integrity-verification failure into a durable unresolved
    /// obligation. A failed authoritative read is never treated as absence.
    fn record_integrity_failure(
        &self,
        error: CommandError,
        allow_migration: bool,
    ) -> CommandError {
        let detail = format!("Action-log integrity verification failed: {error:?}");
        self.set_tamper_state("action-log", &detail);
        let recorded = (|| -> CommandResult<()> {
            let previous = self.read_incident().map_err(|error| {
                CommandError::AutonomousFailed(format!("read action-log incident: {error}"))
            })?;
            if previous
                .as_ref()
                .is_some_and(|incident| incident.status == IncidentStatus::Unresolved)
            {
                return Ok(());
            }

            let (old_head, old_entry_count, old_target) =
                match self.read_chain_head(&self.head_target) {
                    Ok(Some(head)) => (head.head, head.entry_count, self.head_target.clone()),
                    Ok(None) if allow_migration && previous.is_none() => {
                        ("UNAVAILABLE".to_string(), 0, CHAIN_HEAD_TARGET_LEGACY.to_string())
                    }
                    Ok(None) | Err(_) => ("UNAVAILABLE".to_string(), 0, self.head_target.clone()),
                };

            self.persist_incident(&ActionLogIncident {
                incident_id: Uuid::new_v4().to_string(),
                detected_at: Utc::now().to_rfc3339(),
                root_id: self.root_id.clone(),
                reason_code: "action-log-verification-required".to_string(),
                verification_error: Some(detail.clone()),
                internally_invalid: false,
                old_head,
                old_entry_count,
                old_target,
                quarantine_file: String::new(),
                quarantine_hash: None,
                stage: IncidentStage::VerificationRequired,
                status: IncidentStatus::Unresolved,
            })
        })();

        match recorded {
            Ok(()) => error,
            Err(record_error) => CommandError::AutonomousFailed(format!(
                "{detail}; durable incident could not be recorded: {record_error:?}"
            )),
        }
    }

    // -- initialization / detection -----------------------------------------

    fn initialize_chain(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
    ) -> CommandResult<()> {
        self.initialize_chain_inner(app, paths)
            .map_err(|error| self.record_integrity_failure(error, false))
    }

    fn initialize_chain_inner(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
    ) -> CommandResult<()> {
        fs::create_dir_all(&paths.logs)
            .map_err(|error| CommandError::AutonomousFailed(format!("create logs dir: {error}")))?;

        // Fixed-root builds previously kept their data in the source workspace.
        // Moving that directory must move verified root-scoped authority too.
        // Other builds require an explicit source root through maintenance.
        if paths.source == "controller-hardcoded" {
            self.migrate_chain_head_from_root(paths, &paths.source_root.join(".codedweller"))?;
        }

        // 1) A durable incident takes precedence over chain re-detection. An
        //    unresolved one is resumed to completion (idempotently) and re-raises
        //    the banner WITHOUT a second quarantine; an acknowledged one falls
        //    through to ordinary validation of the fresh chain.
        let incident = self.read_incident().map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log incident: {error}"))
        })?;
        if let Some(incident) = incident.as_ref() {
            if incident.status == IncidentStatus::Unresolved {
                return self.drive_recovery(app, paths, incident.clone());
            }
        }

        // 2) Normal scoped-anchor validation (and legacy migration when absent).
        let lines = read_chained_lines(&action_log_path(paths))?;
        let scoped = self.read_chain_head(&self.head_target).map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log chain head: {error}"))
        })?;

        if let Some(genesis) = unresolved_recovery_genesis(&lines, scoped.as_ref()) {
            if validate_lines_against_head(&lines, None).valid {
                let reconciled = self.reconcile_recovery_genesis(genesis)?;
                self.persist_incident(&reconciled)?;
                return self.drive_recovery(app, paths, reconciled);
            }
        }

        if scoped.is_none() && incident.is_some() {
            return Err(CommandError::AutonomousFailed(
                "previously established scoped action-log anchor is missing".to_string(),
            ));
        }

        match scoped {
            Some(scoped) => {
                let validation = validate_lines_against_head(&lines, Some(&scoped));
                if validation.valid {
                    {
                        let mut inner = self.inner.lock().unwrap();
                        inner.head = scoped.head.clone();
                        inner.entry_count = scoped.entry_count;
                    }
                    self.recover_uncommitted_trailing(app, paths, &lines, &scoped)
                } else {
                    // An authoritative scoped anchor exists and the log does not
                    // reproduce it: genuine tamper (case A internally invalid, or
                    // case B internally valid but externally mismatched).
                    let internal = validate_lines_against_head(&lines, None);
                    let internally_invalid = !internal.valid;
                    let reason = if internally_invalid {
                        "action-log-internally-invalid"
                    } else {
                        "action-log-external-mismatch"
                    };
                    self.begin_recovery(app, paths, &scoped, reason, internally_invalid)
                }
            }
            None => self.migrate_or_initialize(app, paths, &lines),
        }
    }

    fn reconcile_recovery_genesis(&self, genesis: &Value) -> CommandResult<ActionLogIncident> {
        let field = |name: &str| -> CommandResult<String> {
            string_field(genesis, name).ok_or_else(|| {
                CommandError::AutonomousFailed(format!(
                    "recovery genesis missing {name}"
                ))
            })
        };
        let incident_id = field("incidentId")?;
        Uuid::parse_str(&incident_id).map_err(|error| {
            CommandError::AutonomousFailed(format!("invalid recovery incident ID: {error}"))
        })?;
        let quarantine_file = field("quarantineFile")?;
        if !quarantine_file.starts_with("action-log-quarantine-")
            || Path::new(&quarantine_file)
                .file_name()
                .and_then(|name| name.to_str())
                != Some(quarantine_file.as_str())
        {
            return Err(CommandError::AutonomousFailed(
                "invalid recovery quarantine name".to_string(),
            ));
        }
        let old_entry_count = genesis
            .get("previousEntryCount")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                CommandError::AutonomousFailed(
                    "recovery genesis missing previousEntryCount".to_string(),
                )
            })?;

        Ok(ActionLogIncident {
            incident_id,
            detected_at: field("timestamp")?,
            root_id: self.root_id.clone(),
            reason_code: "action-log-incident-missing".to_string(),
            verification_error: None,
            internally_invalid: false,
            old_head: field("previousHead")?,
            old_entry_count,
            old_target: self.head_target.clone(),
            quarantine_file,
            quarantine_hash: None,
            stage: IncidentStage::VerificationRequired,
            status: IncidentStatus::Unresolved,
        })
    }

    /// No root-scoped anchor exists yet. Distinguish a genuinely broken chain
    /// (case A) from the migration window (cases 1–3). A mismatch against the
    /// shared legacy key is NOT treated as malicious tampering because that key
    /// was shared across roots.
    fn migrate_or_initialize(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        lines: &[ChainedLine],
    ) -> CommandResult<()> {
        let allow_migration = !history_requires_scoped_anchor(lines);
        self.migrate_or_initialize_inner(app, paths, lines)
            .map_err(|error| self.record_integrity_failure(error, allow_migration))
    }

    fn migrate_or_initialize_inner(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        lines: &[ChainedLine],
    ) -> CommandResult<()> {
        if history_requires_scoped_anchor(lines) {
            return Err(CommandError::AutonomousFailed(
                "scoped action-log history has lost its authoritative anchor".to_string(),
            ));
        }

        let internal = validate_lines_against_head(lines, None);

        // Internally invalid log with no scoped anchor -> genuine tamper recovery.
        if !internal.valid {
            let anchor = ChainHeadState {
                head: internal.head.clone(),
                offset: internal.entry_count,
                entry_count: internal.entry_count,
            };
            return self.begin_recovery(app, paths, &anchor, "action-log-internally-invalid", true);
        }

        // Internally valid (possibly empty). Consider one-time legacy migration.
        let legacy = self.read_chain_head(CHAIN_HEAD_TARGET_LEGACY).map_err(|error| {
            CommandError::AutonomousFailed(format!(
                "read legacy action-log chain head: {error}"
            ))
        })?;
        let legacy_matches = legacy
            .as_ref()
            .map(|legacy| validate_lines_against_head(lines, Some(legacy)).valid)
            .unwrap_or(false);

        if legacy_matches {
            // Case 1: the legacy anchor belongs to this root's valid log. Copy the
            // verified state to the scoped key; the legacy key is left untouched.
            let legacy = legacy.expect("legacy_matches implies Some");
            {
                let mut inner = self.inner.lock().unwrap();
                inner.head = legacy.head.clone();
                inner.entry_count = legacy.entry_count;
            }
            self.write_chain_head(&self.head_target, &legacy)
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!(
                        "migrate action-log chain head: {error}"
                    ))
                })?;
            // Preserve crash-consistency for any valid trailing entries.
            self.recover_uncommitted_trailing(app, paths, lines, &legacy)?;
            self.record_migration_event(
                app,
                paths,
                "security:action-log:legacy-migration",
                "Migrated verified action-log anchor to a data-root-scoped credential.",
            )
        } else {
            // Case 2 (legacy present but mismatched, internally valid) or Case 3
            // (no legacy). Establish a scoped anchor from the current valid chain.
            let legacy_present = legacy.is_some();
            let anchor = ChainHeadState {
                head: internal.head.clone(),
                offset: internal.entry_count,
                entry_count: internal.entry_count,
            };
            {
                let mut inner = self.inner.lock().unwrap();
                inner.head = internal.head.clone();
                inner.entry_count = internal.entry_count;
            }
            self.write_chain_head(&self.head_target, &anchor)
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!(
                        "establish action-log chain head: {error}"
                    ))
                })?;
            if lines.is_empty() {
                // Case 3, empty: ordinary first-run initialization. No banner.
                Ok(())
            } else {
                let (action_type, detail) = if legacy_present {
                    (
                        "security:action-log:legacy-collision",
                        "Legacy global anchor did not match this data root; established a \
                         root-scoped anchor from the current valid chain. No tampering is claimed.",
                    )
                } else {
                    (
                        "security:action-log:scoped-bootstrap",
                        "Established a root-scoped action-log anchor from the existing valid chain.",
                    )
                };
                self.record_migration_event(app, paths, action_type, detail)
            }
        }
    }

    /// Existing crash-consistency path (case C): a valid committed prefix with
    /// valid trailing uncommitted entries. The trailing entries are quarantined
    /// and the active log is rewritten to the committed prefix. Not tampering.
    fn recover_uncommitted_trailing(
        &self,
        app: Option<&AppHandle>,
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
            Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ")
        ));
        write_chained_lines(&quarantine_path, trailing)?;
        write_chained_lines(&action_log_path(paths), &lines[..committed_count])?;
        {
            let mut inner = self.inner.lock().unwrap();
            inner.head = committed.head.clone();
            inner.entry_count = committed.entry_count;
        }
        self.append_internal(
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

    // -- genuine tamper recovery state machine ------------------------------

    /// Open a fresh genuine-tamper incident. The incident is recorded durably
    /// BEFORE any destructive filesystem action (so the planned quarantine name
    /// and previous anchor survive a crash), then driven to completion.
    fn begin_recovery(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        old_anchor: &ChainHeadState,
        reason_code: &str,
        internally_invalid: bool,
    ) -> CommandResult<()> {
        let incident_id = Uuid::new_v4().to_string();
        let quarantine_file = format!(
            "action-log-quarantine-{}-{}.jsonl",
            Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ"),
            &incident_id[..8]
        );
        let incident = ActionLogIncident {
            incident_id,
            detected_at: Utc::now().to_rfc3339(),
            root_id: self.root_id.clone(),
            reason_code: reason_code.to_string(),
            verification_error: None,
            internally_invalid,
            old_head: old_anchor.head.clone(),
            old_entry_count: old_anchor.entry_count,
            old_target: self.head_target.clone(),
            quarantine_file,
            quarantine_hash: None,
            stage: IncidentStage::Detected,
            status: IncidentStatus::Unresolved,
        };
        self.persist_incident(&incident)?;
        self.drive_recovery(app, paths, incident)
    }

    /// Idempotent recovery state machine. Advances the incident through each stage,
    /// persisting after every step so an interrupted run resumes from the last
    /// durable stage. Never deletes evidence, never overwrites an existing
    /// quarantine, never appends to the suspect chain, and finishes by raising the
    /// unresolved banner.
    fn drive_recovery(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        mut incident: ActionLogIncident,
    ) -> CommandResult<()> {
        loop {
            match incident.stage {
                IncidentStage::VerificationRequired => {
                    return self.raise_tamper(
                        app,
                        paths,
                        "action-log",
                        &format!(
                            "Action-log integrity incident {} requires verification before acknowledgement. {}",
                            incident.incident_id,
                            incident
                                .verification_error
                                .as_deref()
                                .unwrap_or(&incident.reason_code)
                        ),
                    );
                }
                IncidentStage::Detected => {
                    self.quarantine_active_log(paths, &mut incident)?;
                    incident.stage = IncidentStage::Quarantined;
                    self.persist_incident(&incident)?;
                }
                IncidentStage::Quarantined => {
                    self.establish_fresh_chain(paths, &incident)?;
                    incident.stage = IncidentStage::FreshChain;
                    self.persist_incident(&incident)?;
                }
                IncidentStage::FreshChain => {
                    // A restart has no trusted in-memory head yet; adopt the
                    // already-written recovery genesis before committing it.
                    self.establish_fresh_chain(paths, &incident)?;
                    let (head, count) = {
                        let inner = self.inner.lock().unwrap();
                        (inner.head.clone(), inner.entry_count)
                    };
                    self.write_chain_head(
                        &self.head_target,
                        &ChainHeadState {
                            head,
                            offset: count,
                            entry_count: count,
                        },
                    )
                    .map_err(|error| {
                        CommandError::AutonomousFailed(format!(
                            "commit fresh action-log chain head: {error}"
                        ))
                    })?;
                    incident.stage = IncidentStage::HeadCommitted;
                    self.persist_incident(&incident)?;
                }
                IncidentStage::HeadCommitted => {
                    incident.stage = IncidentStage::Recovered;
                    self.persist_incident(&incident)?;
                }
                IncidentStage::Recovered => break,
            }
        }
        // When resuming after a crash the in-memory head may still be GENESIS;
        // make sure it reflects the fresh chain so post-acknowledgement appends
        // continue the fresh chain rather than re-deriving from GENESIS.
        self.sync_head_from_fresh_chain(paths)?;
        let detail = format!(
            "Action-log integrity incident {} ({}). Suspect log quarantined to {}.",
            incident.incident_id, incident.reason_code, incident.quarantine_file
        );
        self.raise_tamper(app, paths, "action-log", &detail)
    }

    /// Rename the suspect active log to its (pre-planned) quarantine name. Atomic
    /// where supported, preserves bytes exactly, and refuses to overwrite existing
    /// evidence. Idempotent: a prior interrupted attempt that already renamed the
    /// file is detected and treated as done.
    fn quarantine_active_log(
        &self,
        paths: &CodeDwellerPaths,
        incident: &mut ActionLogIncident,
    ) -> CommandResult<()> {
        let active = action_log_path(paths);
        let quarantine = paths.logs.join(&incident.quarantine_file);
        let active_exists = active.exists();
        let quarantine_exists = quarantine.exists();

        if quarantine_exists {
            if active_exists {
                // Both present: a fresh active log reappeared next to preserved
                // evidence. Do not touch either; surface for inspection rather
                // than risk overwriting the quarantine.
                return Err(CommandError::AutonomousFailed(format!(
                    "quarantine target {} already exists alongside an active log; \
                     refusing to overwrite evidence",
                    incident.quarantine_file
                )));
            }
            // Already quarantined by a prior attempt; nothing to move.
        } else if active_exists {
            fs::rename(&active, &quarantine).map_err(|error| {
                CommandError::AutonomousFailed(format!("quarantine action log: {error}"))
            })?;
        }
        // else: no active log to quarantine (e.g. it was deleted). Nothing to move.

        // An explicitly approved recovery pins the exact suspect bytes BEFORE
        // any rename. Never establish a trusted replacement chain if another
        // actor swapped or modified those bytes between verification and move.
        if quarantine.exists() {
            let bytes = fs::read(&quarantine).map_err(|error| {
                CommandError::AutonomousFailed(format!("verify quarantined action log: {error}"))
            })?;
            let hash = hex_encode(&Sha256::digest(&bytes));
            if incident.quarantine_hash.as_ref().is_some_and(|expected| expected != &hash) {
                return Err(CommandError::AutonomousFailed(
                    "quarantined action-log evidence differs from its pre-recovery digest; refusing fresh chain".to_string(),
                ));
            }
            incident.quarantine_hash = Some(hash);
        } else if incident.quarantine_hash.is_some() {
            return Err(CommandError::AutonomousFailed(
                "pinned action-log evidence is missing; refusing fresh chain".to_string(),
            ));
        }
        Ok(())
    }

    /// Create the fresh active chain (or adopt an already-written one for this
    /// incident on resume). Writes a single recovery-genesis entry chained from
    /// `GENESIS` and sets the in-memory head/count to the fresh chain.
    fn establish_fresh_chain(
        &self,
        paths: &CodeDwellerPaths,
        incident: &ActionLogIncident,
    ) -> CommandResult<()> {
        let path = action_log_path(paths);
        let existing = read_chained_lines(&path)?;
        if let Some(first) = existing.first() {
            let is_recovery_genesis = first.entry.get("incidentId").and_then(Value::as_str)
                == Some(incident.incident_id.as_str())
                && first.entry.get("actionType").and_then(Value::as_str)
                    == Some("security:action-log:recovery-genesis");
            let internal = validate_lines_against_head(&existing, None);
            if is_recovery_genesis && internal.valid {
                let mut inner = self.inner.lock().unwrap();
                inner.head = internal.head;
                inner.entry_count = internal.entry_count;
                return Ok(());
            }
            // An active log exists that is NOT this incident's fresh chain. After a
            // successful quarantine the active log should be absent; refuse to
            // overwrite whatever is here rather than risk destroying evidence.
            return Err(CommandError::AutonomousFailed(
                "unexpected active action-log during recovery; refusing to overwrite".to_string(),
            ));
        }

        let entry = json!({
            "id": Uuid::new_v4().to_string(),
            "timestamp": Utc::now().to_rfc3339(),
            "reversibility": "none",
            "actionType": "security:action-log:recovery-genesis",
            "description": format!(
                "Action-log recovery genesis after integrity incident {} ({}).",
                incident.incident_id, incident.reason_code
            ),
            "target": "action-log.jsonl",
            "mode": AutonomousMode::Manual.as_str(),
            "cancelled": false,
            "incidentId": incident.incident_id,
            "previousHead": incident.old_head,
            "previousEntryCount": incident.old_entry_count,
            "quarantineFile": incident.quarantine_file,
        });
        let mut inner = self.inner.lock().unwrap();
        let prev_hash = GENESIS.to_string();
        let hash = hash_entry(&prev_hash, &canonical_entry(&entry)?);
        let line = ChainedLine {
            prev_hash,
            hash: hash.clone(),
            entry,
        };
        append_chained_line(&path, &line)?;
        inner.head = hash;
        inner.entry_count = 1;
        Ok(())
    }

    /// Re-derive the in-memory head/count from the current active log validated
    /// against the scoped anchor. Used after resuming recovery in a fresh process.
    fn sync_head_from_fresh_chain(&self, paths: &CodeDwellerPaths) -> CommandResult<()> {
        let lines = read_chained_lines(&action_log_path(paths))?;
        let scoped = self.read_chain_head(&self.head_target).map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log chain head: {error}"))
        })?;
        let Some(scoped) = scoped else {
            return Err(CommandError::AutonomousFailed(
                "scoped action-log chain head is missing".to_string(),
            ));
        };
        let validation = validate_lines_against_head(&lines, Some(&scoped));
        if !validation.valid || validation.entry_count != lines.len() as u64 {
            return Err(CommandError::AutonomousFailed(
                "fresh action-log chain failed verification".to_string(),
            ));
        }
        let mut inner = self.inner.lock().unwrap();
        inner.head = validation.head;
        inner.entry_count = validation.entry_count;
        Ok(())
    }

    fn record_migration_event(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        action_type: &str,
        detail: &str,
    ) -> CommandResult<()> {
        self.append_internal(
            app,
            paths,
            action_type,
            detail,
            "action-log.jsonl",
            AutonomousMode::Manual,
            false,
            action_type,
            None,
        )
    }

    fn update_state(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
        update: AutonomousStateUpdate,
        session_id: Option<&str>,
    ) -> CommandResult<AutonomousStateSnapshot> {
        let mut modes = self.inner.lock().unwrap().modes(session_id);
        if let Some(enabled) = update.enabled {
            modes.enabled = enabled;
            if !enabled {
                modes.paused = false;
                modes.fafo = false;
            }
        }
        if let Some(paused) = update.paused {
            modes.paused = paused;
        }
        if let Some(fafo) = update.fafo {
            modes.fafo = fafo;
            if fafo {
                modes.enabled = true;
                modes.paused = false;
            }
        }
        if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
            let permission_mode = match modes.effective_mode() {
                AutonomousMode::Manual => "ask",
                AutonomousMode::Autonomous => "autonomous",
                AutonomousMode::Fafo => "fafo",
            };
            crate::sessions::set_session_permission_mode(paths, session_id, permission_mode)?;
            self.inner
                .lock()
                .unwrap()
                .modes_by_session
                .insert(session_id.to_string(), modes);
        } else {
            self.inner.lock().unwrap().unscoped_modes = modes;
        }
        let snapshot = AutonomousStateSnapshot {
            enabled: modes.enabled,
            paused: modes.paused,
            fafo: modes.fafo,
        };
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::AutonomousStateChanged,
                payload: json!({
                    // §4.1 — the event names its owner, so a mode change in one
                    // session cannot be applied to whichever session is on screen.
                    "sessionId": session_id,
                    "enabled": snapshot.enabled,
                    "paused": snapshot.paused,
                    "fafo": snapshot.fafo,
                    "timestamp": Utc::now().to_rfc3339(),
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
            // The evaluated action belongs to a session, so the mode that
            // governs it is that session's.
            let modes = self.inner.lock().unwrap().modes(input.session_id.as_deref());
            modes.effective_mode()
        });
        let preapproved = match preapproved_override {
            Some(value) => value,
            None => read_preapproval(paths)?,
        };
        let hard_boundary = is_hard_boundary(&action_class);
        let snapshot_available = input.snapshot_available || input.snapshot_id.is_some();
        // SEC-BROKER-INTEGRITY-001: persisted broker authority (and therefore any
        // persisted autonomous pre-approval) may only authorize autonomous action
        // while the permission broker's integrity is trusted. This re-verifies the
        // signed store and emits the tamper notification on failure.
        let broker_trusted = broker_integrity_trusted(app, paths);

        let (decision, prompt_required, silent, reason) = resolve_autonomous_decision(
            hard_boundary,
            mode,
            &action_class,
            &preapproved,
            snapshot_available,
            broker_trusted,
        );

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
                        "timestamp": Utc::now().to_rfc3339(),
                    }),
                },
            )?;
            Some(request_id)
        } else {
            None
        };

        if write_log {
            // SEC-LEDGER-001: the action-log entry is written at evaluation time for
            // an action that is being allowed or routed to a prompt. Requiring a
            // prompt is NOT a cancellation — a prompted action is pending and, once
            // approved, executes successfully. Stamping `cancelled = prompt_required`
            // (the previous behavior) corrupted the audit trail by marking every
            // prompt-gated-but-executed action as cancelled. The evaluated action has
            // not been cancelled here, so it is recorded `cancelled = false`; a real
            // cancellation/denial is a distinct outcome owned by the permission layer.
            self.append_action_log(
                app,
                paths,
                &input.action_type,
                &input.description,
                input.target.as_deref().unwrap_or(&input.action_type),
                mode,
                false,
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
            mode,
        })
    }

    /// Ordinary action-log append. Blocked while a tamper incident is active so
    /// ordinary actions never write to a suspect (or frozen fresh) chain.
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
        self.append_internal(
            Some(app),
            paths,
            action_type,
            description,
            target,
            mode,
            cancelled,
            action_class,
            snapshot_id,
        )
    }

    /// Internal append used for both ordinary entries (via [`append_action_log`])
    /// and security entries (migration, recovery, acknowledgement). Does NOT honor
    /// the tamper gate, so security entries can be written to the fresh chain even
    /// while the banner is up; always targets the scoped chain head.
    #[allow(clippy::too_many_arguments)]
    fn append_internal(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        action_type: &str,
        description: &str,
        target: &str,
        mode: AutonomousMode,
        cancelled: bool,
        action_class: &str,
        snapshot_id: Option<&str>,
    ) -> CommandResult<()> {
        let entry = json!({
            "id": Uuid::new_v4().to_string(),
            "timestamp": Utc::now().to_rfc3339(),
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
        self.write_chain_head(
            &self.head_target,
            &ChainHeadState {
                head: hash.clone(),
                offset: next_count,
                entry_count: next_count,
            },
        )
        .map_err(|error| {
            CommandError::AutonomousFailed(format!("persist action-log chain head: {error}"))
        })?;
        if let Some(app) = app {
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
                        "timestamp": Utc::now().to_rfc3339(),
                    }),
                },
            )?;
        }
        Ok(())
    }

    /// Test-only read path over the chained action log. The production
    /// `autonomous_read_action_log` command that exposed this was removed as
    /// dead IPC surface; tests keep it to assert cancelled-stamp semantics.
    #[cfg(test)]
    fn read_entries(&self, paths: &CodeDwellerPaths) -> CommandResult<Vec<ActionLogEntryView>> {
        fn string_field(value: &Value, key: &str) -> Option<String> {
            value
                .get(key)
                .and_then(Value::as_str)
                .map(ToString::to_string)
        }
        let lines = read_chained_lines(&action_log_path(paths))?;
        let committed = self.read_chain_head(&self.head_target).ok().flatten();
        let validation = validate_lines_against_head(&lines, committed.as_ref());
        if !validation.valid {
            self.raise_tamper(
                None,
                paths,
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
                description: string_field(&line.entry, "description"),
                cancelled: line.entry.get("cancelled").and_then(Value::as_bool),
            })
            .collect())
    }

    fn raise_tamper(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        source: &str,
        detail: &str,
    ) -> CommandResult<()> {
        let should_emit = self.set_tamper_state(source, detail);
        if should_emit {
            if let Some(app) = app {
                emit_execution_event(
                    app,
                    paths,
                    &ExecutionEvent {
                        event_type: ExecutionEventType::SecurityTamperDetected,
                        payload: json!({
                            "source": source,
                            "detail": detail,
                            "requiresAcknowledgement": true,
                            "timestamp": Utc::now().to_rfc3339(),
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

    fn clear_tamper_state(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.tamper_active = false;
        inner.tamper_source = None;
        inner.tamper_detail = None;
    }

    fn recovery_options(&self) -> CommandResult<ActionLogRecoveryOptions> {
        let incident = self.read_incident()
            .map_err(|error| CommandError::AutonomousFailed(format!("read action-log incident: {error}")))?
            .ok_or_else(|| CommandError::AutonomousFailed("no action-log integrity incident exists".to_string()))?;
        if incident.status != IncidentStatus::Unresolved {
            return Err(CommandError::AutonomousFailed("action-log incident is already acknowledged".to_string()));
        }
        Ok(ActionLogRecoveryOptions {
            incident_id: incident.incident_id,
            recovery_required: incident.stage == IncidentStage::VerificationRequired,
        })
    }

    /// Explicitly resume a verification-only incident through the existing
    /// crash-resumable evidence-quarantine and fresh-genesis recovery machinery.
    /// The verified route proves the complete prefix against the protected
    /// root-scoped anchor; the user-authorized route retains the suspect bytes
    /// without making any claim that their contents are authentic.
    fn resolve_verification_incident(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
        expected_incident_id: &str,
        allow_unverified: bool,
    ) -> CommandResult<AutonomousSecurityState> {
        let mut incident = self.read_incident()
            .map_err(|error| CommandError::AutonomousFailed(format!("read action-log incident: {error}")))?
            .ok_or_else(|| CommandError::AutonomousFailed("no action-log integrity incident exists".to_string()))?;
        if incident.incident_id != expected_incident_id || incident.status != IncidentStatus::Unresolved {
            return Err(CommandError::AutonomousFailed("action-log incident changed; reload recovery options".to_string()));
        }
        if incident.stage != IncidentStage::VerificationRequired {
            return Err(CommandError::AutonomousFailed(
                "action-log incident is already recovering; complete recovery before acknowledging".to_string(),
            ));
        }
        let suspect = match fs::read(action_log_path(paths)) {
            Ok(bytes) => Some(bytes),
            Err(error) if allow_unverified && error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(CommandError::AutonomousFailed(format!("read suspect action log: {error}"))),
        };
        if !allow_unverified {
            let raw = suspect.as_deref().ok_or_else(|| {
                CommandError::AutonomousFailed("suspect action log is missing; verified recovery refused".to_string())
            })?;
            let prefix = verified_nul_tail_prefix(raw)?;
            let scoped = self.read_chain_head(&self.head_target)
                .map_err(|error| CommandError::AutonomousFailed(format!("read protected log anchor: {error}")))?
                .ok_or_else(|| CommandError::AutonomousFailed("protected log anchor unavailable; verified recovery refused".to_string()))?;
            let validated = validate_lines_against_head(&prefix, Some(&scoped));
            if !validated.valid || validated.entry_count != prefix.len() as u64
                || scoped.entry_count != prefix.len() as u64
            {
                return Err(CommandError::AutonomousFailed(
                    "valid log prefix does not exactly match the protected anchor; verified recovery refused".to_string(),
                ));
            }
            incident.old_head = scoped.head;
            incident.old_entry_count = scoped.entry_count;
            incident.old_target = self.head_target.clone();
            incident.reason_code = "action-log-verified-prefix-nul-tail".to_string();
        } else {
            incident.reason_code = "action-log-user-authorized-unverified-rollover".to_string();
        }
        // Bind the user decision to the bytes inspected at this instant. The
        // quarantining step rehashes the moved file and refuses a raced edit.
        incident.quarantine_hash = suspect.as_deref().map(|bytes| hex_encode(&Sha256::digest(bytes)));
        let parsed_id = Uuid::parse_str(&incident.incident_id).map_err(|_| {
            CommandError::AutonomousFailed("action-log incident ID is invalid; refusing recovery".to_string())
        })?;
        let canonical_id = parsed_id.to_string();
        incident.quarantine_file = format!(
            "action-log-quarantine-{}-{}.jsonl",
            Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ"),
            &canonical_id[..8],
        );
        incident.stage = IncidentStage::Detected;
        self.persist_incident(&incident)?;
        self.drive_recovery(app, paths, incident)?;
        Ok(self.security_state())
    }

    fn acknowledge_tamper(
        &self,
        app: &AppHandle,
        paths: &CodeDwellerPaths,
    ) -> CommandResult<AutonomousSecurityState> {
        self.acknowledge_tamper_core(Some(app), paths)
    }

    /// Acknowledge an action-log integrity incident. This records that the user
    /// has SEEN the incident; it never trusts the suspect chain. Acknowledgement
    /// is only finalized after recovery is complete and the fresh chain verifies,
    /// and it appends a durable acknowledgement entry to the FRESH chain. On any
    /// failure the incident stays unresolved and the banner remains.
    fn acknowledge_tamper_core(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
    ) -> CommandResult<AutonomousSecurityState> {
        self.acknowledge_tamper_inner(app, paths)
            .map_err(|error| self.record_integrity_failure(error, false))
    }

    fn acknowledge_tamper_inner(
        &self,
        app: Option<&AppHandle>,
        paths: &CodeDwellerPaths,
    ) -> CommandResult<AutonomousSecurityState> {
        // An active warning without an incident must first prove the current
        // chain and scoped authority; it may not fall through to migration.
        if self.security_state().tamper_active
            && self
                .read_incident()
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!(
                        "read action-log incident: {error}"
                    ))
                })?
                .is_none()
        {
            self.sync_head_from_fresh_chain(paths)?;
        }

        // Revalidate even an acknowledged/missing incident so a new failure or
        // orphaned recovery genesis cannot be cleared by an old acknowledgement.
        self.initialize_chain(app, paths)?;
        let incident = self.read_incident().map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log incident: {error}"))
        })?;
        let Some(mut incident) = incident else {
            self.clear_tamper_state();
            return Ok(self.security_state());
        };

        if incident.status == IncidentStatus::Acknowledged {
            // Idempotent: already acknowledged. Just ensure the banner is down.
            self.clear_tamper_state();
            return Ok(self.security_state());
        }

        // Recovery must be complete before acknowledgement. Verification-only
        // incidents may resume a legitimate first migration, but never recreate
        // a lost scoped anchor from ordinary history.
        if incident.stage == IncidentStage::VerificationRequired {
            let scoped = self.read_chain_head(&self.head_target).map_err(|error| {
                CommandError::AutonomousFailed(format!("read action-log chain head: {error}"))
            })?;
            if scoped.is_none() && incident.old_target == CHAIN_HEAD_TARGET_LEGACY {
                let lines = read_chained_lines(&action_log_path(paths))?;
                self.migrate_or_initialize(app, paths, &lines)?;
            }
        } else if incident.stage != IncidentStage::Recovered {
            self.drive_recovery(app, paths, incident.clone())?;
            incident = self
                .read_incident()
                .map_err(|error| {
                    CommandError::AutonomousFailed(format!("read action-log incident: {error}"))
                })?
                .ok_or_else(|| {
                    CommandError::AutonomousFailed(
                        "action-log incident vanished during recovery".to_string(),
                    )
                })?;
            if incident.stage != IncidentStage::Recovered {
                return Err(CommandError::AutonomousFailed(
                    "action-log recovery incomplete; not acknowledging".to_string(),
                ));
            }
        }

        // The fresh chain and its scoped anchor must verify before we acknowledge.
        let lines = read_chained_lines(&action_log_path(paths))?;
        let scoped = self.read_chain_head(&self.head_target).map_err(|error| {
            CommandError::AutonomousFailed(format!("read action-log chain head: {error}"))
        })?;
        let Some(scoped) = scoped else {
            return Err(CommandError::AutonomousFailed(
                "fresh action-log chain head is missing; not acknowledging".to_string(),
            ));
        };
        let validation = validate_lines_against_head(&lines, Some(&scoped));
        if !validation.valid
            || validation.entry_count != lines.len() as u64
            || !validate_lines_against_head(&lines, None).valid
        {
            return Err(CommandError::AutonomousFailed(
                "fresh action-log chain failed verification; not acknowledging".to_string(),
            ));
        }

        if let Some(genesis) = unresolved_recovery_genesis(&lines, Some(&scoped)) {
            if genesis.get("incidentId").and_then(Value::as_str)
                != Some(incident.incident_id.as_str())
            {
                return Err(CommandError::AutonomousFailed(
                    "unresolved recovery genesis belongs to another incident".to_string(),
                ));
            }
        }

        // Confirm the quarantine evidence; note its loss explicitly but do not
        // fabricate a recovery — acknowledgement still proceeds on the fresh chain.
        let quarantine_present = paths.logs.join(&incident.quarantine_file).exists();
        let loss_note = if quarantine_present {
            ""
        } else {
            " Quarantine evidence missing."
        };

        // Append the durable acknowledgement to the FRESH chain (never the suspect
        // chain). Sync the in-memory head to the committed prefix first.
        {
            let mut inner = self.inner.lock().unwrap();
            inner.head = validation.head.clone();
            inner.entry_count = validation.entry_count;
        }
        self.append_internal(
            app,
            paths,
            "security:action-log:incident-acknowledged",
            &format!(
                "User acknowledged action-log integrity incident {} ({}).{}",
                incident.incident_id, incident.reason_code, loss_note
            ),
            "action-log.jsonl",
            AutonomousMode::Manual,
            false,
            "security:action-log:incident-acknowledged",
            None,
        )?;

        // Only now mark the incident acknowledged and lower the banner.
        incident.stage = IncidentStage::Recovered;
        incident.status = IncidentStatus::Acknowledged;
        self.persist_incident(&incident)?;
        self.clear_tamper_state();

        if let Some(app) = app {
            emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::SecurityRecovery,
                    payload: json!({
                        "source": "action-log",
                        "detail": "Action-log integrity incident acknowledged by user.",
                        "incidentId": incident.incident_id,
                        "timestamp": Utc::now().to_rfc3339(),
                    }),
                },
            )?;
        }
        Ok(self.security_state())
    }
}

/// Verify an explicitly relocated action log against its previous protected
/// anchor, migrate its integrity state, and perform the requested acknowledgement.
/// This maintenance path does not start Tauri or read/write the previous log.
pub fn repair_action_log_data_root(
    previous_root: &Path,
    data_root: &Path,
) -> Result<AutonomousSecurityState, String> {
    let paths = CodeDwellerPaths::for_data_root(data_root.to_path_buf());
    let state = AutonomousState::new(&paths, Box::new(SystemKeyStore));
    let result = (|| {
        state.migrate_chain_head_from_root(&paths, previous_root)?;
        state.sync_head_from_fresh_chain(&paths)?;
        state.acknowledge_tamper_core(None, &paths)
    })();
    result.map_err(|error| format!("{:?}", state.record_integrity_failure(error, false)))
}

#[tauri::command]
pub fn autonomous_get_state(
    state: State<'_, AutonomousState>,
    session_id: Option<String>,
) -> CommandResult<AutonomousStateSnapshot> {
    Ok(state.snapshot_for(session_id.as_deref()))
}

#[tauri::command]
pub fn autonomous_set_state(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
    update: AutonomousStateUpdate,
    session_id: Option<String>,
) -> CommandResult<AutonomousStateSnapshot> {
    state.update_state(&app, paths.inner(), update, session_id.as_deref())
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
pub fn autonomous_get_action_log_recovery_options(
    state: State<'_, AutonomousState>,
) -> CommandResult<ActionLogRecoveryOptions> {
    state.recovery_options()
}

#[tauri::command]
pub fn autonomous_resolve_action_log_incident(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, AutonomousState>,
    expected_incident_id: String,
    allow_unverified: bool,
) -> CommandResult<AutonomousSecurityState> {
    state.resolve_verification_incident(
        Some(&app), paths.inner(), &expected_incident_id, allow_unverified,
    )
}

fn read_preapproval(paths: &CodeDwellerPaths) -> CommandResult<HashSet<String>> {
    let migrated = registry::load_preapprovals(&preapproval_path(paths))
        .map_err(CommandError::AutonomousFailed)?;
    let allowed = registry::CAPABILITY_KEYS.iter().copied().collect::<HashSet<_>>();
    Ok(migrated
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

/// SHA-256 hex identity of the active data root. Deterministic, stable across
/// restart, identical for equivalent spellings of the same path (slash form,
/// trailing separators, drive-letter case), distinct for distinct roots, and
/// non-revealing of the raw filesystem path. Derived from the authoritative
/// resolved `CodeDwellerPaths::data_root` — never the cwd, source repo, exe
/// location, branch, or build name.
fn data_root_id(paths: &CodeDwellerPaths) -> String {
    let normalized = normalized_root_identity(&paths.data_root);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    hex_encode(&hasher.finalize())
}

/// Lexical canonical form of a data root for identity hashing. Purely lexical
/// (no filesystem access) so the identity is deterministic even for roots that do
/// not yet exist: unify slash direction, drop trailing separators, and (on
/// Windows, whose paths are case-insensitive) lowercase.
fn normalized_root_identity(root: &Path) -> String {
    let mut value = root.to_string_lossy().replace('/', "\\");
    while value.ends_with('\\') {
        value.pop();
    }
    if cfg!(windows) {
        value = value.to_ascii_lowercase();
    }
    value
}

fn canonical_action_class(action_type: &str) -> String {
    if registry::capability(action_type).is_some() || registry::is_protected_action(action_type) {
        return action_type.to_string();
    }
    if let Some(migrated) = registry::migrate_legacy_capability(action_type) {
        return migrated.to_string();
    }
    if let Some(migrated) = registry::migrate_legacy_protected_action(action_type) {
        return migrated.to_string();
    }
    match action_type {
        "networkAccess" | "tool:network_access" | "tool:fetch" => {
            registry::NETWORK_ACCESS.to_string()
        }
        "tool:read_file" | "readFile" | "tool:read_around_match" => registry::READ.to_string(),
        "tool:write_file" | "writeFile" | "tool:edit_file" => registry::WRITE.to_string(),
        "tool:browser_navigate" | "browserNavigate" => registry::BROWSING.to_string(),
        "tool:browser_click" | "tool:browser_fill" | "browserAct" => {
            registry::BROWSING.to_string()
        }
        "tool:debug_attach"
        | "tool:debug_dom"
        | "tool:debug_console"
        | "tool:debug_network"
        | "tool:debug_screenshot"
        | "tool:debug_detach" => registry::BROWSING.to_string(),
        "tool:debug_drive" => registry::BROWSING.to_string(),
        "tool:debug_eval" => registry::ARBITRARY_CODE_EVALUATION.to_string(),
        _ => registry::WRITE.to_string(),
    }
}

/// B1 test support: posture seeding and derivation without AppHandle or
/// keystore I/O (`effective_mode_for_session` and `seed_posture` only touch
/// the in-memory mode table, so the keystore is never consulted). cfg(test):
/// compiled only into test builds, visible to orchestration tests.
#[cfg(test)]
impl AutonomousState {
    pub(crate) fn for_posture_tests(paths: &CodeDwellerPaths) -> Self {
        Self::new(paths, Box::new(SystemKeyStore))
    }

    /// Drive the same mode table `update_state` writes, minus the event
    /// emission: (enabled, paused, fafo).
    pub(crate) fn seed_posture(&self, session_id: &str, enabled: bool, paused: bool, fafo: bool) {
        let mut inner = self.inner.lock().unwrap();
        let modes = inner.modes_mut(Some(session_id));
        modes.enabled = enabled;
        modes.paused = paused;
        modes.fafo = fafo;
    }
}

fn is_hard_boundary(action_class: &str) -> bool {
    crate::protected_boundary::is_hard_boundary_action_class(action_class)
}

/// Whether the permission broker's persisted authority can currently be trusted.
/// Reads the single authoritative `integrity_status` flag (kept current by the
/// lifecycle gate and run-start verification) — no per-tool-call disk I/O. Fails
/// closed when the broker state is unavailable, so a missing broker can never
/// silently confer autonomous authority.
pub(crate) fn broker_integrity_trusted(app: &AppHandle, _paths: &CodeDwellerPaths) -> bool {
    match app.try_state::<PermissionBrokerState>() {
        Some(broker) => broker.integrity_status().is_trusted(),
        None => false,
    }
}

/// Pure autonomous-gate decision. Returns `(decision, prompt_required, silent,
/// reason)`. When the broker is untrusted, what would have been a silent
/// autonomous/FAFO auto-allow is downgraded to a live prompt (`broker-untrusted`)
/// — suspending autonomous authority without deleting the user's settings. Hard
/// boundaries and manual mode are unaffected (they already prompt).
fn resolve_autonomous_decision(
    hard_boundary: bool,
    mode: AutonomousMode,
    action_class: &str,
    preapproved: &HashSet<String>,
    _snapshot_available: bool,
    broker_trusted: bool,
) -> (&'static str, bool, bool, &'static str) {
    if hard_boundary {
        ("prompt", true, false, "hard-boundary")
    } else if mode == AutonomousMode::Manual {
        ("prompt", true, false, "manual-mode")
    } else if !broker_trusted {
        // Autonomous or FAFO would otherwise auto-allow, but persisted broker
        // integrity is untrusted: require a fresh live decision instead.
        ("prompt", true, false, "broker-untrusted")
    } else if mode == AutonomousMode::Fafo {
        ("allow", false, true, "fafo-non-hard")
    } else if !preapproved.contains(action_class) {
        ("prompt", true, false, "autonomous-off-list")
    } else {
        ("allow", false, true, "autonomous-preapproved")
    }
}

fn reversibility(action_class: &str) -> &'static str {
    match action_class {
        registry::READ | registry::SEARCH_LIST | registry::WRITE | registry::BROWSING => "snapshot",
        _ if is_hard_boundary(action_class) => "none",
        _ => "none",
    }
}

fn read_chained_lines(path: &Path) -> CommandResult<Vec<ChainedLine>> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(CommandError::AutonomousFailed(format!(
                "read action log: {error}"
            )))
        }
    };
    body.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str::<ChainedLine>(line).map_err(|error| {
                CommandError::AutonomousFailed(format!("parse action log line {}: {error}", index + 1))
            })
        })
        .collect()
}

/// A recoverable interrupted write is strictly a complete JSONL chain followed
/// by one or more NUL bytes beginning at the next line boundary. Even this
/// shape cannot be trusted without the separate protected-anchor check.
fn verified_nul_tail_prefix(raw: &[u8]) -> CommandResult<Vec<ChainedLine>> {
    let cut = raw.iter().position(|byte| *byte == 0)
        .ok_or_else(|| CommandError::AutonomousFailed("no NUL-damaged tail to recover".to_string()))?;
    if cut == 0 || raw[cut - 1] != b'\n' || raw[cut..].iter().any(|byte| *byte != 0) {
        return Err(CommandError::AutonomousFailed(
            "damaged action-log tail is not exclusively NUL bytes after a complete line".to_string(),
        ));
    }
    let content = std::str::from_utf8(&raw[..cut])
        .map_err(|error| CommandError::AutonomousFailed(format!("valid-prefix UTF-8 error: {error}")))?;
    let mut lines = Vec::new();
    for (index, line) in content.lines().enumerate() {
        if line.is_empty() {
            return Err(CommandError::AutonomousFailed(format!("blank action-log prefix line {}", index + 1)));
        }
        lines.push(serde_json::from_str::<ChainedLine>(line).map_err(|error| {
            CommandError::AutonomousFailed(format!("parse action-log prefix line {}: {error}", index + 1))
        })?);
    }
    if !validate_lines_against_head(&lines, None).valid {
        return Err(CommandError::AutonomousFailed("action-log prefix chain is invalid".to_string()));
    }
    Ok(lines)
}

fn validate_lines_against_head(
    lines: &[ChainedLine],
    committed: Option<&ChainHeadState>,
) -> ValidationState {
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

/// These entries prove that the root-scoped implementation has already managed
/// this log. If its scoped anchor later disappears, ordinary migration is no
/// longer a safe interpretation.
fn history_requires_scoped_anchor(lines: &[ChainedLine]) -> bool {
    lines.iter().any(|line| {
        matches!(
            line.entry.get("actionType").and_then(Value::as_str),
            Some(
                "security:action-log:legacy-migration"
                    | "security:action-log:legacy-collision"
                    | "security:action-log:scoped-bootstrap"
                    | "security:action-log:recovery-genesis"
                    | "security:action-log:incident-acknowledged"
            )
        )
    })
}

/// A recovery genesis remains unresolved until a committed acknowledgement
/// names the same incident. A missing/invalid anchor therefore cannot make it
/// disappear merely because the active chain is internally valid.
fn unresolved_recovery_genesis<'a>(
    lines: &'a [ChainedLine],
    committed: Option<&ChainHeadState>,
) -> Option<&'a Value> {
    let genesis = &lines.first()?.entry;
    if genesis.get("actionType").and_then(Value::as_str)
        != Some("security:action-log:recovery-genesis")
    {
        return None;
    }

    if let (Some(incident_id), Some(committed)) = (
        genesis.get("incidentId").and_then(Value::as_str),
        committed,
    ) {
        if validate_lines_against_head(lines, Some(committed)).valid {
            let prefix = format!(
                "User acknowledged action-log integrity incident {incident_id} ("
            );
            if lines
                .iter()
                .take(committed.entry_count as usize)
                .any(|line| {
                    line.entry.get("actionType").and_then(Value::as_str)
                        == Some("security:action-log:incident-acknowledged")
                        && line
                            .entry
                            .get("description")
                            .and_then(Value::as_str)
                            .is_some_and(|detail| detail.starts_with(&prefix))
                })
            {
                return None;
            }
        }
    }

    Some(genesis)
}

fn append_chained_line(path: &Path, line: &ChainedLine) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::AutonomousFailed(format!("create action log dir: {error}"))
        })?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CommandError::AutonomousFailed(format!("open action log: {error}")))?;
    let body = serde_json::to_string(line).map_err(|error| {
        CommandError::AutonomousFailed(format!("serialize action log line: {error}"))
    })?;
    writeln!(file, "{body}")
        .map_err(|error| CommandError::AutonomousFailed(format!("write action log: {error}")))
}

fn write_chained_lines(path: &Path, lines: &[ChainedLine]) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::AutonomousFailed(format!("create action log dir: {error}"))
        })?;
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
        return serde_json::to_string(entry).map_err(|error| {
            CommandError::AutonomousFailed(format!("canonicalize action log: {error}"))
        });
    };
    let mut ordered_keys = map.keys().cloned().collect::<Vec<_>>();
    ordered_keys.sort();
    let filtered = filter_by_replacer_keys(entry, &ordered_keys);
    serde_json::to_string(&filtered).map_err(|error| {
        CommandError::AutonomousFailed(format!("canonicalize action log: {error}"))
    })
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
    value
        .get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn preapproved(items: &[&str]) -> HashSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[cfg(windows)]
    #[test]
    fn preapproval_consumers_reject_corruption_and_keep_valid_settings_working() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tauri::Listener;

        let paths = temp_paths("preapproval-corruption");
        let path = preapproval_path(&paths);
        let mut context = tauri::generate_context!();
        context.config_mut().app.windows.clear();
        let app = tauri::Builder::default()
            .any_thread()
            .manage(paths.clone())
            .build(context)
            .unwrap();
        let event_count = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&event_count);
        let _listener = app.listen(crate::execution_stream::EXECUTION_EVENT_NAME, move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        });
        let state = AutonomousState::with_store(&paths, MemoryKeyStore::default());
        let log_path = action_log_path(&paths);
        let assert_consumers_reject = |stage: &str| {
            for mode in [
                AutonomousMode::Autonomous,
                AutonomousMode::Fafo,
                AutonomousMode::Manual,
            ] {
                let result = state.evaluate_action(
                    app.handle(),
                    &paths,
                    AutonomousEvaluationInput {
                        action_type: registry::WRITE.to_string(),
                        description: "test persisted preapproval failure".to_string(),
                        target: None,
                        mode: Some(mode),
                        session_id: None,
                        snapshot_available: false,
                        snapshot_id: None,
                    },
                    None,
                    true,
                    true,
                );
                assert!(matches!(
                    result,
                    Err(CommandError::AutonomousFailed(error))
                        if error.starts_with(stage)
                ));
            }
            assert!(matches!(
                crate::permissions::autonomous_get_pre_approval(
                    app.state::<CodeDwellerPaths>()
                ),
                Err(CommandError::PermissionFailed(error)) if error.starts_with(stage)
            ));
            assert!(matches!(
                crate::permissions::autonomous_set_pre_approval(
                    app.state::<CodeDwellerPaths>(),
                    vec![registry::READ.to_string()],
                ),
                Err(CommandError::PermissionFailed(error)) if error.starts_with(stage)
            ));
            assert_eq!(event_count.load(Ordering::SeqCst), 0);
            assert!(!log_path.exists());
            assert!(!path.with_extension("json.tmp").exists());
        };

        let corrupt = b"{malformed preapproval";
        fs::write(&path, corrupt).unwrap();
        assert_consumers_reject("parse preapproval:");
        assert_eq!(fs::read(&path).unwrap(), corrupt);

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let evidence = path.join("evidence");
        fs::write(&evidence, b"preserve unreadable state").unwrap();
        assert_consumers_reject("read preapproval:");
        assert_eq!(fs::read(&evidence).unwrap(), b"preserve unreadable state");
        fs::remove_file(&evidence).unwrap();
        fs::remove_dir(&path).unwrap();

        let missing = crate::permissions::autonomous_get_pre_approval(
            app.state::<CodeDwellerPaths>(),
        )
        .unwrap();
        assert!(missing.pre_approved.is_empty());
        assert!(!path.exists());
        let created = crate::permissions::autonomous_set_pre_approval(
            app.state::<CodeDwellerPaths>(),
            vec![registry::READ.to_string()],
        )
        .unwrap();
        assert_eq!(created.pre_approved, vec![registry::READ.to_string()]);

        let updated = crate::permissions::autonomous_set_pre_approval(
            app.state::<CodeDwellerPaths>(),
            vec![
                registry::WRITE.to_string(),
                registry::WRITE.to_string(),
                "unsupported".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(updated.pre_approved, vec![registry::WRITE.to_string()]);
        assert_eq!(
            crate::permissions::autonomous_get_pre_approval(
                app.state::<CodeDwellerPaths>()
            )
            .unwrap()
            .pre_approved,
            vec![registry::WRITE.to_string()]
        );

        fs::write(
            &path,
            br#"{"preApproved":["action:read-file","action:read-agent"]}"#,
        )
        .unwrap();
        let legacy_set = crate::permissions::autonomous_set_pre_approval(
            app.state::<CodeDwellerPaths>(),
            vec!["action:read-file".to_string(), "action:read-agent".to_string()],
        )
        .unwrap();
        assert_eq!(legacy_set.pre_approved, vec![registry::READ.to_string()]);

        fs::write(
            &path,
            br#"{"preApproved":["action:reversible-local","action:destructive-local","action:write-file","action:knowledge-write"]}"#,
        )
        .unwrap();
        let migrated = crate::permissions::autonomous_get_pre_approval(
            app.state::<CodeDwellerPaths>(),
        )
        .unwrap();
        assert_eq!(migrated.pre_approved, vec![registry::WRITE.to_string()]);
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored, serde_json::json!({"preApproved": ["write"]}));
    }

    #[test]
    fn switching_sessions_reads_each_sessions_seeded_mode() {
        let paths = temp_paths("permission-switch");
        let state = AutonomousState::with_store(&paths, MemoryKeyStore::default());
        state.seed_permission_mode("session-a", "autonomous");
        state.seed_permission_mode("session-b", "fafo");

        assert_eq!(state.effective_mode_for_session("session-a"), AutonomousMode::Autonomous);
        assert_eq!(state.effective_mode_for_session("session-b"), AutonomousMode::Fafo);
        assert_eq!(state.effective_mode_for_session("session-a"), AutonomousMode::Autonomous);
    }

    #[test]
    fn missing_session_never_inherits_unscoped_default_authority() {
        let mut inner = AutonomousInner::default();
        inner.unscoped_modes = AutonomousModes {
            enabled: true,
            paused: false,
            fafo: true,
        };

        assert_eq!(inner.modes(Some("legacy-session")), AutonomousModes::default());
    }

    // Read-only delegated-run inspection must have intentional permission
    // semantics: `read_agent`/`list_agents` classify as `action:read-agent`,
    // and that class is a first-class member of the ONE authoritative
    // pre-approvable set shared by the evaluator and the settings model. It
    // used to exist in neither duplicate list, so an Autonomous parent with
    // read-oriented pre-approvals enabled was prompted for a plain read.
    #[test]
    fn delegated_run_inspection_auto_allows_when_pre_approved_under_autonomous() {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            std::path::PathBuf::from("C:\\cd-test-readagent\\appdata"),
            "test".to_string(),
            std::path::PathBuf::from("C:\\cd-test-readagent\\project"),
        );
        let canonical: HashSet<String> = registry::CAPABILITY_KEYS
            .iter()
            .map(|item| item.to_string())
            .collect();
        for tool in ["read_agent", "list_agents"] {
            let classified = crate::protected_boundary::classify_action(
                tool,
                &std::collections::BTreeMap::new(),
                &paths,
            );
            let expected = if tool == "list_agents" { registry::SEARCH_LIST } else { registry::READ };
            assert_eq!(classified.action_class, expected);
            assert!(classified.is_read, "{tool} is read-only");
            assert!(!classified.protected_boundary);
            assert!(!classified.hard_deny);

            // The exact Autonomous path the tool gate runs: evaluator with the
            // user's persisted pre-approval set (which now can contain the
            // class), broker trusted, no snapshot requirement for a read.
            let (decision, prompt_required, silent, reason) = resolve_autonomous_decision(
                is_hard_boundary(&classified.action_class),
                AutonomousMode::Autonomous,
                &classified.action_class,
                &canonical,
                false,
                true,
            );
            assert_eq!(decision, "allow", "{tool} (reason: {reason})");
            assert!(!prompt_required, "{tool} must not prompt in Autonomous mode");
            assert!(silent);
            assert_eq!(reason, "autonomous-preapproved");
        }
    }

    // Drift guard for the old duplicate-list failure mode: the evaluator's
    // pre-approvable set and the settings model's set are the same shared
    // constant, so the settings UI can never offer a class the evaluator
    // silently drops (or vice versa). Knowledge query/write were configurable
    // but never honored; this pins the converged authority.
    #[test]
    fn evaluator_and_settings_authority_are_the_same_set() {
        assert_eq!(
            registry::CAPABILITY_KEYS,
            crate::permissions::settings_pre_approvable_classes()
        );
        assert_eq!(crate::permissions::settings_pre_approvable_classes(), registry::CAPABILITY_KEYS);
        // Hard boundaries stay binding: none of them is ever pre-approvable.
        for boundary in registry::PROTECTED_ACTION_KEYS {
            assert!(
                !registry::CAPABILITY_KEYS.contains(boundary),
                "{boundary} must never be pre-approvable"
            );
        }
    }

    // WS-PERM architecture test: commands Flint semantically understands must
    // arrive at the autonomous gate as NORMAL action classes (so autonomous
    // policy applies to them), and `action:unknown-effect` must remain
    // deliberately outside the pre-approvable set. This keeps the gate
    // consuming classifications rather than special-casing Flint.
    #[test]
    fn flint_classified_run_commands_follow_normal_autonomous_policy() {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            std::path::PathBuf::from("C:\\cd-test\\appdata"),
            "test".to_string(),
            std::path::PathBuf::from("C:\\cd-test\\project"),
        );
        let base: HashSet<String> = registry::CAPABILITY_KEYS.iter().map(|item| item.to_string()).collect();
        for command in [
            "printf 'a\\nb\\n' | grep -C 1 b",
            "sed -n '1,10p;20,30p' file.txt",
            "awk '{ total += $2 } END { print total }' file.txt",
            "find src -maxdepth 2 -type f",
            "rustfmt --edition 2021 --check src/foo.rs",
            "cargo test",
            "git status",
            "rm src/foo.rs",
            "git restore -- src/foo.rs",
        ] {
            let mut args = std::collections::BTreeMap::new();
            args.insert("command".to_string(), serde_json::json!(command));
            let classified =
                crate::protected_boundary::classify_action("run_command", &args, &paths);
            for permission in &classified.required_permissions {
                let (decision, prompt, _silent, reason) = resolve_autonomous_decision(
                    is_hard_boundary(permission), AutonomousMode::Autonomous, permission,
                    &base, false, true,
                );
                assert_eq!(decision, "allow", "{command} permission {permission} must be autonomous-eligible (reason: {reason})");
                assert!(!prompt, "{command}");
            }
        }
        // A genuinely unknown command is never auto-approvable — the point is
        // to classify understood commands correctly, not to trust unknowns.
        let (decision, prompt, _silent, reason) = resolve_autonomous_decision(
            is_hard_boundary(crate::protected_boundary::ACTION_UNKNOWN_EFFECT),
            AutonomousMode::Autonomous,
            crate::protected_boundary::ACTION_UNKNOWN_EFFECT,
            &base,
            false,
            true,
        );
        assert_eq!(decision, "prompt");
        assert!(prompt);
        assert_eq!(reason, "hard-boundary");
    }

    // Trusted broker: a pre-approved autonomous action auto-allows silently.
    #[test]
    fn run_and_write_are_independent_compound_autonomous_authorities() {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            std::path::PathBuf::from("C:\\cd-test-run-write\\appdata"),
            "test".to_string(),
            std::path::PathBuf::from("C:\\cd-test-run-write\\project"),
        );
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), serde_json::json!("cargo test"));
        let classified = crate::protected_boundary::classify_action("run_command", &args, &paths);
        assert_eq!(
            classified.required_permissions,
            vec![registry::RUN.to_string(), registry::WRITE.to_string()]
        );

        for (approved, missing) in [
            (preapproved(&[registry::RUN]), registry::WRITE),
            (preapproved(&[registry::WRITE]), registry::RUN),
        ] {
            let decisions = classified.required_permissions.iter().map(|permission| {
                (permission.as_str(), resolve_autonomous_decision(
                    false,
                    AutonomousMode::Autonomous,
                    permission,
                    &approved,
                    false,
                    true,
                ))
            }).collect::<Vec<_>>();
            assert!(
                decisions.iter().any(|(permission, result)| *permission == missing && result.1),
                "missing {missing} must force a prompt: {decisions:?}"
            );
        }

        let all = preapproved(&[registry::RUN, registry::WRITE]);
        for permission in &classified.required_permissions {
            let decision = resolve_autonomous_decision(
                false,
                AutonomousMode::Autonomous,
                permission,
                &all,
                false,
                true,
            );
            assert_eq!(decision.0, "allow", "{permission}");
            assert!(!decision.1, "{permission}");
        }
    }

    #[test]
    fn fafo_auto_allows_every_ordinary_run_facet_without_preapproval() {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            std::path::PathBuf::from("C:\\cd-test-fafo-run\\appdata"),
            "test".to_string(),
            std::path::PathBuf::from("C:\\cd-test-fafo-run\\project"),
        );
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), serde_json::json!("git fetch"));
        let classified = crate::protected_boundary::classify_action("run_command", &args, &paths);
        assert_eq!(
            classified.required_permissions,
            vec![
                registry::RUN.to_string(),
                registry::WRITE.to_string(),
                registry::NETWORK_ACCESS.to_string(),
            ]
        );
        for permission in &classified.required_permissions {
            let decision = resolve_autonomous_decision(
                false,
                AutonomousMode::Fafo,
                permission,
                &preapproved(&[]),
                false,
                true,
            );
            assert_eq!(decision.0, "allow", "{permission}");
            assert!(!decision.1, "{permission}");
            assert_eq!(decision.3, "fafo-non-hard", "{permission}");
        }
    }
    #[test]
    fn autonomous_preapproved_allows_when_broker_trusted() {
        let (decision, prompt, silent, reason) = resolve_autonomous_decision(
            false,
            AutonomousMode::Autonomous,
            "action:write-file",
            &preapproved(&["action:write-file"]),
            true,
            true,
        );
        assert_eq!(decision, "allow");
        assert!(!prompt);
        assert!(silent);
        assert_eq!(reason, "autonomous-preapproved");
    }

    // Untrusted broker: the same pre-approved action is downgraded to a prompt and
    // the persisted pre-approval is NOT honored.
    #[test]
    fn autonomous_preapproved_is_suspended_when_broker_untrusted() {
        let (decision, prompt, silent, reason) = resolve_autonomous_decision(
            false,
            AutonomousMode::Autonomous,
            "action:write-file",
            &preapproved(&["action:write-file"]),
            true,
            false,
        );
        assert_eq!(decision, "prompt");
        assert!(prompt);
        assert!(!silent);
        assert_eq!(reason, "broker-untrusted");
    }

    // FAFO cannot bypass the suspension while the broker is untrusted.
    #[test]
    fn fafo_cannot_bypass_suspension() {
        let trusted = resolve_autonomous_decision(
            false,
            AutonomousMode::Fafo,
            "action:write-file",
            &preapproved(&[]),
            false,
            true,
        );
        assert_eq!(trusted.0, "allow");
        assert_eq!(trusted.3, "fafo-non-hard");

        let untrusted = resolve_autonomous_decision(
            false,
            AutonomousMode::Fafo,
            "action:write-file",
            &preapproved(&[]),
            false,
            false,
        );
        assert_eq!(untrusted.0, "prompt");
        assert_eq!(untrusted.3, "broker-untrusted");
    }

    // Hard boundaries always prompt, regardless of broker trust.
    #[test]
    fn hard_boundary_always_prompts() {
        for trusted in [true, false] {
            let (decision, _, _, reason) = resolve_autonomous_decision(
                true,
                AutonomousMode::Fafo,
                registry::EXTERNAL_IRREVERSIBLE,
                &preapproved(&[]),
                false,
                trusted,
            );
            assert_eq!(decision, "prompt");
            assert_eq!(reason, "hard-boundary");
        }
    }

    // Manual mode prompts and is unaffected by broker trust (no autonomous
    // authority to suspend); its reason stays stable so manual UX is unchanged.
    #[test]
    fn manual_mode_prompts_with_manual_reason() {
        for trusted in [true, false] {
            let (decision, _, _, reason) = resolve_autonomous_decision(
                false,
                AutonomousMode::Manual,
                "action:write-file",
                &preapproved(&["action:write-file"]),
                true,
                trusted,
            );
            assert_eq!(decision, "prompt");
            assert_eq!(reason, "manual-mode");
        }
    }

    // Delete is ordinary Write in the user-facing model; protected locations
    // and OS-destructive actions are enforced by their separate policy layer.
    #[test]
    fn destructive_local_requires_snapshot() {
        let (decision, _, _, reason) = resolve_autonomous_decision(
            false,
            AutonomousMode::Autonomous,
            registry::WRITE,
            &preapproved(&[registry::WRITE]),
            false,
            true,
        );
        assert_eq!(decision, "allow");
        assert_eq!(reason, "autonomous-preapproved");
    }

    // -- action-log chain isolation & recovery -----------------------------

    /// In-memory keystore so tests never touch the real Credential Manager.
    /// Cloneable (shared map) so a "restart" can be simulated by constructing a
    /// new [`AutonomousState`] over the same store and paths.
    #[derive(Debug, Clone, Default)]
    struct MemoryKeyStore {
        map: Arc<Mutex<HashMap<String, String>>>,
    }

    impl ChainKeyStore for MemoryKeyStore {
        fn get(&self, target: &str) -> Result<Option<String>, String> {
            secure_keyring::validate_target(target)?;
            Ok(self.map.lock().unwrap().get(target).cloned())
        }
        fn set(&self, target: &str, value: &str) -> Result<(), String> {
            secure_keyring::validate_target(target)?;
            self.map
                .lock()
                .unwrap()
                .insert(target.to_string(), value.to_string());
            Ok(())
        }
    }

    impl MemoryKeyStore {
        fn raw_get(&self, target: &str) -> Option<String> {
            self.map.lock().unwrap().get(target).cloned()
        }
        fn raw_set(&self, target: &str, value: &str) {
            self.map
                .lock()
                .unwrap()
                .insert(target.to_string(), value.to_string());
        }
        fn raw_remove(&self, target: &str) {
            self.map.lock().unwrap().remove(target);
        }
    }

    #[cfg(test)]
    impl AutonomousState {
        fn with_store(paths: &CodeDwellerPaths, store: MemoryKeyStore) -> Self {
            Self::new(paths, Box::new(store))
        }
        fn init_for_test(&self, paths: &CodeDwellerPaths) -> CommandResult<()> {
            self.initialize_chain(None, paths)
        }
        fn append_for_test(
            &self,
            paths: &CodeDwellerPaths,
            action_type: &str,
        ) -> CommandResult<()> {
            self.append_internal(
                None,
                paths,
                action_type,
                "test entry",
                action_type,
                AutonomousMode::Manual,
                false,
                action_type,
                None,
            )
        }
        fn tamper_active_for_test(&self) -> bool {
            self.inner.lock().unwrap().tamper_active
        }
        fn entry_count_for_test(&self) -> u64 {
            self.inner.lock().unwrap().entry_count
        }
        fn scoped_head_for_test(&self) -> Option<ChainHeadState> {
            self.read_chain_head(&self.head_target).ok().flatten()
        }
        fn incident_for_test(&self) -> Option<ActionLogIncident> {
            self.read_incident().ok().flatten()
        }
    }

    fn temp_paths(label: &str) -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-autolog-{label}-{}", Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root);
        fs::create_dir_all(&paths.logs).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        paths
    }

    fn paths_for_root(root: PathBuf) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root)
    }

    fn quarantine_files(paths: &CodeDwellerPaths) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&paths.logs)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with("action-log-quarantine-"))
            .collect();
        names.sort();
        names
    }

    fn active_line_count(paths: &CodeDwellerPaths) -> usize {
        read_chained_lines(&action_log_path(paths)).unwrap().len()
    }

    fn scoped_target_for(paths: &CodeDwellerPaths) -> String {
        format!("{CHAIN_HEAD_PREFIX}{}", data_root_id(paths))
    }

    // ---- Root isolation --------------------------------------------------

    #[test]
    fn distinct_roots_derive_distinct_targets() {
        let a = paths_for_root(PathBuf::from(r"C:\Users\x\.codedweller"));
        let b = paths_for_root(PathBuf::from(r"E:\.codedweller"));
        assert_ne!(data_root_id(&a), data_root_id(&b));
        assert_ne!(scoped_target_for(&a), scoped_target_for(&b));
        // Targets must be valid keyring names.
        secure_keyring::validate_target(&scoped_target_for(&a)).unwrap();
        secure_keyring::validate_target(&scoped_target_for(&b)).unwrap();
    }

    #[test]
    fn equivalent_spellings_derive_the_same_target() {
        let base = data_root_id(&paths_for_root(PathBuf::from(
            r"C:\Users\x\.codedweller",
        )));
        // Forward slashes.
        assert_eq!(
            base,
            data_root_id(&paths_for_root(PathBuf::from(
                r"C:/Users/x/.codedweller"
            )))
        );
        // Trailing separator.
        assert_eq!(
            base,
            data_root_id(&paths_for_root(PathBuf::from(
                r"C:\Users\x\.codedweller\"
            )))
        );
        // Drive-letter / path case (Windows is case-insensitive).
        if cfg!(windows) {
            assert_eq!(
                base,
                data_root_id(&paths_for_root(PathBuf::from(
                    r"c:\users\x\.codedweller"
                )))
            );
        }
    }

    // The scoped target is a hashed opaque identifier — it must not contain the
    // raw filesystem path so Credential Manager entries are not path-readable.
    #[test]
    fn raw_path_not_in_scoped_target() {
        let raw = r"C:\Users\x\.codedweller";
        let paths = paths_for_root(PathBuf::from(raw));
        let target = scoped_target_for(&paths);
        let raw_lower = raw.to_ascii_lowercase().replace('\\', "/");
        assert!(
            !target.contains(raw) && !target.to_ascii_lowercase().contains(&raw_lower),
            "scoped target must not expose the raw filesystem path"
        );
        secure_keyring::validate_target(&target).unwrap();
    }

    #[test]
    fn writing_one_root_does_not_alter_another_roots_anchor() {
        let store = MemoryKeyStore::default();
        let a = temp_paths("iso-a");
        let b = temp_paths("iso-b");

        let state_a = AutonomousState::with_store(&a, store.clone());
        state_a.append_for_test(&a, "tool:write_file").unwrap();
        let anchor_a = store.raw_get(&scoped_target_for(&a)).unwrap();

        // A second root sharing the same credential store writes its own anchor.
        let state_b = AutonomousState::with_store(&b, store.clone());
        state_b.init_for_test(&b).unwrap();
        state_b.append_for_test(&b, "tool:write_file").unwrap();

        // Root A's anchor is untouched and A still validates on restart.
        assert_eq!(
            store.raw_get(&scoped_target_for(&a)).as_deref(),
            Some(anchor_a.as_str())
        );
        let restart_a = AutonomousState::with_store(&a, store.clone());
        restart_a.init_for_test(&a).unwrap();
        assert!(!restart_a.tamper_active_for_test());
    }

    #[test]
    fn restart_validates_against_own_scoped_state() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("restart");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(!restart.tamper_active_for_test());
        assert!(restart.incident_for_test().is_none());
    }

    // SEC-LEDGER-001 regression: the action ledger records the cancellation flag
    // faithfully and never invents a cancellation for an executed/prompted action.
    // The evaluation path previously stamped `cancelled = prompt_required`, marking
    // every prompt-gated-but-executed action as cancelled; it now passes `false`.
    #[test]
    fn ledger_records_cancellation_flag_without_inventing_one() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("cancel-flag");
        let state = AutonomousState::with_store(&paths, store);

        // Executed/prompted action: the fixed caller passes cancelled = false.
        state
            .append_internal(
                None,
                &paths,
                "action:write-file",
                "executed",
                "target",
                AutonomousMode::Manual,
                false,
                "action:write-file",
                None,
            )
            .unwrap();
        // A genuinely cancelled action remains distinguishable.
        state
            .append_internal(
                None,
                &paths,
                "action:write-file",
                "really-cancelled",
                "target",
                AutonomousMode::Manual,
                true,
                "action:write-file",
                None,
            )
            .unwrap();

        let entries = state.read_entries(&paths).unwrap();
        let executed = entries
            .iter()
            .find(|e| e.description.as_deref() == Some("executed"))
            .expect("executed entry present");
        let cancelled = entries
            .iter()
            .find(|e| e.description.as_deref() == Some("really-cancelled"))
            .expect("cancelled entry present");
        assert_eq!(
            executed.cancelled,
            Some(false),
            "an executed/prompted action must not be stamped cancelled"
        );
        assert_eq!(
            cancelled.cancelled,
            Some(true),
            "a genuine cancellation must remain recorded as cancelled"
        );
    }

    // When both a scoped target and a legacy target exist, the scoped target wins.
    // The legacy target must never be consulted for authorization and must be
    // left unchanged.
    #[test]
    fn scoped_target_takes_precedence_over_legacy_when_both_present() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("scoped-over-legacy");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();
        let scoped_anchor = store.raw_get(&scoped_target_for(&paths)).unwrap();

        // Install a foreign value as the legacy global target.
        let foreign = serde_json::to_string(&ChainHeadState {
            head: "d".repeat(64),
            offset: 99,
            entry_count: 99,
        })
        .unwrap();
        store.raw_set(CHAIN_HEAD_TARGET_LEGACY, &foreign);

        // Restart: scoped wins; no tamper, no incident, legacy unchanged.
        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(
            !restart.tamper_active_for_test(),
            "scoped target must win over legacy"
        );
        assert!(restart.incident_for_test().is_none());
        assert_eq!(
            store.raw_get(CHAIN_HEAD_TARGET_LEGACY).as_deref(),
            Some(foreign.as_str())
        );
        assert_eq!(
            store.raw_get(&scoped_target_for(&paths)).as_deref(),
            Some(scoped_anchor.as_str()),
        );
    }

    // ---- Legacy migration ------------------------------------------------

    /// Build a valid chain + scoped anchor, then relocate the scoped anchor into
    /// the legacy global key and remove the scoped key — reproducing a pre-v2
    /// install whose only anchor is the shared legacy credential.
    fn seed_legacy_from_scoped(store: &MemoryKeyStore, paths: &CodeDwellerPaths, entries: usize) {
        let state = AutonomousState::with_store(paths, store.clone());
        for index in 0..entries {
            state
                .append_for_test(paths, &format!("tool:write_file-{index}"))
                .unwrap();
        }
        let scoped = scoped_target_for(paths);
        let anchor = store.raw_get(&scoped).unwrap();
        store.raw_set(CHAIN_HEAD_TARGET_LEGACY, &anchor);
        store.raw_remove(&scoped);
    }

    #[test]
    fn legacy_match_migrates_to_scoped_key_and_leaves_legacy_unchanged() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("legacy-match");
        seed_legacy_from_scoped(&store, &paths, 2);
        let legacy_before = store.raw_get(CHAIN_HEAD_TARGET_LEGACY).unwrap();

        let state = AutonomousState::with_store(&paths, store.clone());
        state.init_for_test(&paths).unwrap();

        // Scoped key now established; no tamper; legacy untouched.
        assert!(store.raw_get(&scoped_target_for(&paths)).is_some());
        assert!(!state.tamper_active_for_test());
        assert!(state.incident_for_test().is_none());
        assert_eq!(
            store.raw_get(CHAIN_HEAD_TARGET_LEGACY).as_deref(),
            Some(legacy_before.as_str())
        );
        // A durable migration entry was appended.
        let last = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(
            last.last()
                .unwrap()
                .entry
                .get("actionType")
                .and_then(Value::as_str),
            Some("security:action-log:legacy-migration")
        );
    }

    #[test]
    fn legacy_mismatch_with_valid_log_is_collision_not_tamper() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("legacy-collision");
        // Build a valid scoped chain, then move scoped aside and install a
        // DIFFERENT (foreign root) legacy anchor.
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();
        store.raw_remove(&scoped_target_for(&paths));
        let foreign = serde_json::to_string(&ChainHeadState {
            head: "deadbeefdeadbeef".to_string(),
            offset: 99,
            entry_count: 99,
        })
        .unwrap();
        store.raw_set(CHAIN_HEAD_TARGET_LEGACY, &foreign);

        let fresh = AutonomousState::with_store(&paths, store.clone());
        fresh.init_for_test(&paths).unwrap();

        // No tamper banner, no incident; scoped anchor established from the valid
        // chain; legacy left as-is.
        assert!(!fresh.tamper_active_for_test());
        assert!(fresh.incident_for_test().is_none());
        assert!(store.raw_get(&scoped_target_for(&paths)).is_some());
        assert_eq!(
            store.raw_get(CHAIN_HEAD_TARGET_LEGACY).as_deref(),
            Some(foreign.as_str())
        );
        let lines = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(
            lines
                .last()
                .unwrap()
                .entry
                .get("actionType")
                .and_then(Value::as_str),
            Some("security:action-log:legacy-collision")
        );
    }

    #[test]
    fn after_scoped_exists_mismatch_is_genuine_tamper() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("scoped-then-tamper");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();

        // Corrupt the active log (forge a description) without re-signing.
        corrupt_first_entry(&paths);

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(restart.tamper_active_for_test());
        let incident = restart.incident_for_test().unwrap();
        assert_eq!(incident.reason_code, "action-log-internally-invalid");
        assert_eq!(quarantine_files(&paths).len(), 1);
    }

    #[test]
    fn no_legacy_empty_log_initializes_clean() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("empty-init");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.init_for_test(&paths).unwrap();
        let scoped = state.scoped_head_for_test().unwrap();
        assert_eq!(scoped.head, GENESIS);
        assert_eq!(scoped.entry_count, 0);
        assert!(!state.tamper_active_for_test());
        assert!(state.incident_for_test().is_none());
    }

    #[test]
    fn no_legacy_valid_nonempty_log_bootstraps_scoped_anchor() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("bootstrap");
        // Hand-write a valid 1-entry chain with NO anchor at all.
        write_valid_chain(&paths, 1);

        let state = AutonomousState::with_store(&paths, store.clone());
        state.init_for_test(&paths).unwrap();
        assert!(!state.tamper_active_for_test());
        assert!(state.incident_for_test().is_none());
        assert!(state.scoped_head_for_test().is_some());
        let lines = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(
            lines
                .last()
                .unwrap()
                .entry
                .get("actionType")
                .and_then(Value::as_str),
            Some("security:action-log:scoped-bootstrap")
        );
    }

    #[test]
    fn no_legacy_internally_invalid_log_recovers() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("invalid-noanchor");
        write_valid_chain(&paths, 2);
        corrupt_first_entry(&paths);

        let state = AutonomousState::with_store(&paths, store.clone());
        state.init_for_test(&paths).unwrap();
        assert!(state.tamper_active_for_test());
        let incident = state.incident_for_test().unwrap();
        assert!(incident.internally_invalid);
        assert_eq!(quarantine_files(&paths).len(), 1);
    }

    // ---- Genuine mismatch recovery ---------------------------------------

    #[test]
    fn external_mismatch_quarantines_and_preserves_bytes() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ext-mismatch");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();

        let original_bytes = fs::read(action_log_path(&paths)).unwrap();
        let scoped = state.scoped_head_for_test().unwrap();
        // Forge the scoped head to a different head at the same count: the chain is
        // internally valid but cannot reproduce the (authoritative) anchor.
        store.raw_set(
            &scoped_target_for(&paths),
            &serde_json::to_string(&ChainHeadState {
                head: "0".repeat(64),
                offset: scoped.entry_count,
                entry_count: scoped.entry_count,
            })
            .unwrap(),
        );

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();

        let incident = restart.incident_for_test().unwrap();
        assert_eq!(incident.reason_code, "action-log-external-mismatch");
        assert!(!incident.internally_invalid);
        // Previous head/count evidence preserved.
        assert_eq!(incident.old_head, "0".repeat(64));
        assert_eq!(incident.old_entry_count, scoped.entry_count);
        // Quarantine bytes are exactly the original active log.
        let quarantine = quarantine_files(&paths);
        assert_eq!(quarantine.len(), 1);
        let q_bytes = fs::read(paths.logs.join(&quarantine[0])).unwrap();
        assert_eq!(q_bytes, original_bytes);
        // Fresh active chain begins at GENESIS with a recovery genesis.
        let fresh = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].prev_hash, GENESIS);
        assert_eq!(
            fresh[0].entry.get("actionType").and_then(Value::as_str),
            Some("security:action-log:recovery-genesis")
        );
        // Fresh head validates against the freshly committed scoped anchor.
        let new_scoped = restart.scoped_head_for_test().unwrap();
        assert!(validate_lines_against_head(&fresh, Some(&new_scoped)).valid);
    }

    #[test]
    fn two_incidents_produce_two_distinct_quarantines() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("two-incidents");
        // Incident 1.
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();
        r1.acknowledge_tamper_core(None, &paths).unwrap();
        assert_eq!(quarantine_files(&paths).len(), 1);

        // Incident 2 on the now-acknowledged fresh chain.
        corrupt_first_entry(&paths);
        let r2 = AutonomousState::with_store(&paths, store.clone());
        r2.init_for_test(&paths).unwrap();
        assert!(r2.tamper_active_for_test());
        assert_eq!(quarantine_files(&paths).len(), 2);
    }

    // ---- Durable incident ------------------------------------------------

    #[test]
    fn unresolved_incident_survives_restart_without_requarantine() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("durable");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();
        let incident_id = r1.incident_for_test().unwrap().incident_id;
        assert_eq!(quarantine_files(&paths).len(), 1);
        let active_after_recovery = active_line_count(&paths);

        // Restart before acknowledgement: same incident, banner remains, NO new
        // quarantine, fresh chain unchanged.
        let r2 = AutonomousState::with_store(&paths, store.clone());
        r2.init_for_test(&paths).unwrap();
        assert!(r2.tamper_active_for_test());
        assert_eq!(r2.incident_for_test().unwrap().incident_id, incident_id);
        assert_eq!(quarantine_files(&paths).len(), 1);
        assert_eq!(active_line_count(&paths), active_after_recovery);
    }

    // ---- Acknowledgement -------------------------------------------------

    #[test]
    fn acknowledge_writes_durable_event_and_updates_scoped_head() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ack");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();

        let quarantine_before = quarantine_files(&paths);
        let q_bytes_before = fs::read(paths.logs.join(&quarantine_before[0])).unwrap();

        let result = r1.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(!result.tamper_active);
        assert!(!r1.tamper_active_for_test());

        // Durable acknowledgement appended to the FRESH chain (genesis + ack = 2).
        let lines = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines
                .last()
                .unwrap()
                .entry
                .get("actionType")
                .and_then(Value::as_str),
            Some("security:action-log:incident-acknowledged")
        );
        // Scoped head advanced to the ack entry and validates.
        let scoped = r1.scoped_head_for_test().unwrap();
        assert_eq!(scoped.entry_count, 2);
        assert!(validate_lines_against_head(&lines, Some(&scoped)).valid);
        // Incident marked acknowledged; quarantine untouched.
        assert_eq!(
            r1.incident_for_test().unwrap().status,
            IncidentStatus::Acknowledged
        );
        assert_eq!(quarantine_files(&paths), quarantine_before);
        assert_eq!(
            fs::read(paths.logs.join(&quarantine_before[0])).unwrap(),
            q_bytes_before
        );
    }

    #[test]
    fn failed_acknowledge_leaves_incident_unresolved() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ack-fail");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();

        // Corrupt the FRESH chain so acknowledgement's verification fails.
        corrupt_first_entry(&paths);
        let err = r1.acknowledge_tamper_core(None, &paths);
        assert!(err.is_err());
        assert!(r1.tamper_active_for_test());
        assert_eq!(
            r1.incident_for_test().unwrap().status,
            IncidentStatus::Unresolved
        );
    }

    #[test]
    fn repeated_acknowledge_is_safe() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ack-twice");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();
        r1.acknowledge_tamper_core(None, &paths).unwrap();
        let after_first = active_line_count(&paths);
        // Second acknowledgement is a no-op: no extra entry, banner stays down.
        r1.acknowledge_tamper_core(None, &paths).unwrap();
        assert_eq!(active_line_count(&paths), after_first);
        assert!(!r1.tamper_active_for_test());
    }

    #[test]
    fn acknowledge_without_incident_is_safe() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ack-none");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.init_for_test(&paths).unwrap();
        let result = state.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(!result.tamper_active);
        assert!(state.incident_for_test().is_none());
    }

    #[test]
    fn acknowledged_incident_does_not_reraise_banner_on_restart() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ack-restart");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();
        r1.acknowledge_tamper_core(None, &paths).unwrap();

        let r2 = AutonomousState::with_store(&paths, store.clone());
        r2.init_for_test(&paths).unwrap();
        assert!(!r2.tamper_active_for_test());
        // The acknowledged incident record remains as evidence.
        assert_eq!(
            r2.incident_for_test().unwrap().status,
            IncidentStatus::Acknowledged
        );
        assert_eq!(quarantine_files(&paths).len(), 1);
    }

    // ---- Crash consistency (resume from each stage) ----------------------

    /// Arrange an interrupted incident at `stage` with the filesystem in the
    /// matching partial state, then resume via init and assert convergence.
    fn run_crash_resume(
        stage: IncidentStage,
        arrange: impl Fn(&AutonomousState, &CodeDwellerPaths, &mut ActionLogIncident),
    ) {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("crash");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        let scoped = state.scoped_head_for_test().unwrap();

        let mut incident = ActionLogIncident {
            incident_id: Uuid::new_v4().to_string(),
            detected_at: Utc::now().to_rfc3339(),
            root_id: data_root_id(&paths),
            reason_code: "action-log-external-mismatch".to_string(),
            verification_error: None,
            internally_invalid: false,
            old_head: scoped.head.clone(),
            old_entry_count: scoped.entry_count,
            old_target: scoped_target_for(&paths),
            quarantine_file: format!("action-log-quarantine-crashtest-{}.jsonl", Uuid::new_v4()),
            quarantine_hash: None,
            stage,
            status: IncidentStatus::Unresolved,
        };
        arrange(&state, &paths, &mut incident);
        state.persist_incident(&incident).unwrap();

        // Resume.
        let resumed = AutonomousState::with_store(&paths, store.clone());
        resumed.init_for_test(&paths).unwrap();

        // Convergence invariants.
        assert!(resumed.tamper_active_for_test(), "banner must be raised");
        let final_incident = resumed.incident_for_test().unwrap();
        assert_eq!(final_incident.stage, IncidentStage::Recovered);
        assert_eq!(final_incident.status, IncidentStatus::Unresolved);
        // Exactly one quarantine, fresh chain is a single recovery genesis.
        assert_eq!(quarantine_files(&paths).len(), 1, "no duplicate quarantine");
        let fresh = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(
            fresh[0].entry.get("actionType").and_then(Value::as_str),
            Some("security:action-log:recovery-genesis")
        );
        let new_scoped = resumed.scoped_head_for_test().unwrap();
        assert!(validate_lines_against_head(&fresh, Some(&new_scoped)).valid);

        // Idempotent: a second resume changes nothing.
        let resumed2 = AutonomousState::with_store(&paths, store.clone());
        resumed2.init_for_test(&paths).unwrap();
        assert_eq!(quarantine_files(&paths).len(), 1);
        assert_eq!(active_line_count(&paths), 1);
    }

    #[test]
    fn crash_resume_before_rename() {
        // stage=Detected, active log still present (rename not yet done).
        run_crash_resume(IncidentStage::Detected, |_state, _paths, _incident| {});
    }

    #[test]
    fn crash_resume_after_rename_before_stage_write() {
        // stage=Detected, but the rename already happened (active gone, quarantine
        // present). Resume must treat quarantine as done, not duplicate it.
        run_crash_resume(IncidentStage::Detected, |_state, paths, incident| {
            fs::rename(
                action_log_path(paths),
                paths.logs.join(&incident.quarantine_file),
            )
            .unwrap();
        });
    }

    #[test]
    fn crash_resume_after_quarantine_before_fresh_log() {
        // stage=Quarantined, active log absent (fresh log not yet created).
        run_crash_resume(IncidentStage::Quarantined, |_state, paths, incident| {
            fs::rename(
                action_log_path(paths),
                paths.logs.join(&incident.quarantine_file),
            )
            .unwrap();
        });
    }

    #[test]
    fn crash_resume_after_fresh_log_before_head_commit() {
        // stage=Quarantined, fresh log already written (idempotent adopt path).
        run_crash_resume(IncidentStage::Quarantined, |state, paths, incident| {
            fs::rename(
                action_log_path(paths),
                paths.logs.join(&incident.quarantine_file),
            )
            .unwrap();
            state.establish_fresh_chain(paths, incident).unwrap();
        });
    }

    #[test]
    fn crash_resume_after_head_commit_before_finalize() {
        // stage=HeadCommitted, fresh chain + scoped head already in place.
        run_crash_resume(IncidentStage::HeadCommitted, |state, paths, incident| {
            fs::rename(
                action_log_path(paths),
                paths.logs.join(&incident.quarantine_file),
            )
            .unwrap();
            state.establish_fresh_chain(paths, incident).unwrap();
            let (head, count) = {
                let inner = state.inner.lock().unwrap();
                (inner.head.clone(), inner.entry_count)
            };
            state
                .write_chain_head(
                    &state.head_target,
                    &ChainHeadState {
                        head,
                        offset: count,
                        entry_count: count,
                    },
                )
                .unwrap();
        });
    }

    // ---- Existing behavior preserved -------------------------------------

    #[test]
    fn valid_trailing_entries_use_crash_recovery_not_tamper() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("trailing");
        let state = AutonomousState::with_store(&paths, store.clone());
        // 3 committed entries; capture the count-3 head.
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();
        state
            .append_for_test(&paths, "tool:network_access")
            .unwrap();
        let head3 = state.scoped_head_for_test().unwrap();
        // Two more (uncommitted) trailing entries, then roll the anchor back.
        state.append_for_test(&paths, "tool:write_file").unwrap();
        state.append_for_test(&paths, "tool:read_file").unwrap();
        store.raw_set(
            &scoped_target_for(&paths),
            &serde_json::to_string(&head3).unwrap(),
        );

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        // Crash-recovery path: not tamper, no incident.
        assert!(!restart.tamper_active_for_test());
        assert!(restart.incident_for_test().is_none());
        // Trailing entries quarantined; active rewritten to prefix + a recovery note.
        assert_eq!(quarantine_files(&paths).len(), 1);
        let lines = read_chained_lines(&action_log_path(&paths)).unwrap();
        assert_eq!(
            lines
                .last()
                .unwrap()
                .entry
                .get("actionType")
                .and_then(Value::as_str),
            Some("security:action-log:crash-recovery")
        );
    }

    #[test]
    fn verified_nul_tail_recovery_preserves_evidence_and_requires_acknowledgement() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("nul-crash-tail");
        let original = AutonomousState::with_store(&paths, store.clone());
        original.append_for_test(&paths, "tool:write_file").unwrap();
        original.append_for_test(&paths, "tool:read_file").unwrap();
        let mut damaged_bytes = fs::read(action_log_path(&paths)).unwrap();
        damaged_bytes.extend_from_slice(&[0; 1024]);
        fs::write(action_log_path(&paths), &damaged_bytes).unwrap();

        let restart = AutonomousState::with_store(&paths, store.clone());
        assert!(restart.init_for_test(&paths).is_err());
        let options = restart.recovery_options().unwrap();
        assert!(options.recovery_required);
        assert!(restart.acknowledge_tamper_core(None, &paths).is_err());
        let after_recovery = restart.resolve_verification_incident(
            None, &paths, &options.incident_id, false,
        ).unwrap();
        assert!(after_recovery.tamper_active, "recovery is not acknowledgement");
        assert_eq!(quarantine_files(&paths).len(), 1);
        assert_eq!(
            fs::read(paths.logs.join(&quarantine_files(&paths)[0])).unwrap(),
            damaged_bytes,
        );
        assert_eq!(restart.incident_for_test().unwrap().reason_code, "action-log-verified-prefix-nul-tail");
        assert_eq!(active_line_count(&paths), 1);
        restart.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(!restart.tamper_active_for_test());
        let after_restart = AutonomousState::with_store(&paths, store.clone());
        after_restart.init_for_test(&paths).unwrap();
        assert!(!after_restart.tamper_active_for_test());
        assert_eq!(quarantine_files(&paths).len(), 1);
    }

    #[test]
    fn recovery_requires_matching_incident_and_protected_prefix_or_explicit_unverified_choice() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("unverified-manual");
        let original = AutonomousState::with_store(&paths, store.clone());
        original.append_for_test(&paths, "tool:write_file").unwrap();
        let mut damaged_bytes = fs::read(action_log_path(&paths)).unwrap();
        damaged_bytes.extend_from_slice(&[0; 16]);
        fs::write(action_log_path(&paths), &damaged_bytes).unwrap();
        let old_head = original.scoped_head_for_test().unwrap();
        store.raw_set(&scoped_target_for(&paths), &serde_json::to_string(&ChainHeadState {
            head: "f".repeat(64), ..old_head
        }).unwrap());

        let restart = AutonomousState::with_store(&paths, store.clone());
        assert!(restart.init_for_test(&paths).is_err());
        let options = restart.recovery_options().unwrap();
        assert!(restart.resolve_verification_incident(None, &paths, "other-incident", true).is_err());
        assert!(restart.resolve_verification_incident(None, &paths, &options.incident_id, false).is_err());
        assert_eq!(fs::read(action_log_path(&paths)).unwrap(), damaged_bytes);
        assert!(quarantine_files(&paths).is_empty());
        assert_eq!(restart.incident_for_test().unwrap().stage, IncidentStage::VerificationRequired);

        restart.resolve_verification_incident(None, &paths, &options.incident_id, true).unwrap();
        assert_eq!(restart.incident_for_test().unwrap().reason_code, "action-log-user-authorized-unverified-rollover");
        assert_eq!(fs::read(paths.logs.join(&quarantine_files(&paths)[0])).unwrap(), damaged_bytes);
        assert!(restart.resolve_verification_incident(None, &paths, &options.incident_id, true).is_err());
        restart.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(!restart.tamper_active_for_test());
    }

    #[test]
    fn verified_nul_tail_rejects_nonzero_trailing_data_and_midline_damage() {
        assert!(verified_nul_tail_prefix(b"{}\n\0tamper").is_err());
        assert!(verified_nul_tail_prefix(b"{}\0\0").is_err());
        assert!(verified_nul_tail_prefix(b"{}\n").is_err());
    }

    #[test]
    fn pinned_recovery_evidence_refuses_a_file_changed_before_quarantine() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("pinned-quarantine");
        let original = AutonomousState::with_store(&paths, store.clone());
        original.append_for_test(&paths, "tool:read_file").unwrap();
        let mut damaged = fs::read(action_log_path(&paths)).unwrap();
        damaged.extend_from_slice(&[0; 8]);
        fs::write(action_log_path(&paths), &damaged).unwrap();

        let restart = AutonomousState::with_store(&paths, store.clone());
        assert!(restart.init_for_test(&paths).is_err());
        let mut incident = restart.incident_for_test().unwrap();
        incident.stage = IncidentStage::Detected;
        incident.quarantine_file = format!("action-log-quarantine-{}.jsonl", incident.incident_id);
        incident.quarantine_hash = Some(hex_encode(&Sha256::digest(&damaged)));
        restart.persist_incident(&incident).unwrap();
        damaged.push(0);
        fs::write(action_log_path(&paths), &damaged).unwrap();

        let error = restart.drive_recovery(None, &paths, incident).unwrap_err();
        assert!(format!("{error:?}").contains("differs from its pre-recovery digest"));
        assert_eq!(fs::read(paths.logs.join(&quarantine_files(&paths)[0])).unwrap(), damaged);
        assert_eq!(restart.incident_for_test().unwrap().stage, IncidentStage::Detected);
        assert_eq!(restart.incident_for_test().unwrap().status, IncidentStatus::Unresolved);
    }

    #[test]
    fn normal_append_and_restart_validates() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("normal");
        let state = AutonomousState::with_store(&paths, store.clone());
        for index in 0..3 {
            state
                .append_for_test(&paths, &format!("tool:write_file-{index}"))
                .unwrap();
        }
        assert_eq!(state.entry_count_for_test(), 3);
        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(!restart.tamper_active_for_test());
        assert_eq!(restart.entry_count_for_test(), 3);
    }

    // ---- Failure paths ---------------------------------------------------

    /// A keystore that succeeds on all reads and on writes to any target except
    /// one, which always fails. Used to test that a CM commit failure at the
    /// `FreshChain` stage leaves the incident durable and tamper active.
    #[derive(Debug, Clone)]
    struct FailOnSetKeyStore {
        inner: MemoryKeyStore,
        fail_target: String,
    }

    impl ChainKeyStore for FailOnSetKeyStore {
        fn get(&self, target: &str) -> Result<Option<String>, String> {
            self.inner.get(target)
        }
        fn set(&self, target: &str, value: &str) -> Result<(), String> {
            if target == self.fail_target.as_str() {
                return Err(format!("injected CM failure for target {target}"));
            }
            self.inner.set(target, value)
        }
    }

    #[derive(Debug, Clone)]
    struct FailOnGetKeyStore {
        inner: MemoryKeyStore,
        fail_target: String,
    }

    impl ChainKeyStore for FailOnGetKeyStore {
        fn get(&self, target: &str) -> Result<Option<String>, String> {
            if target == self.fail_target {
                return Err(format!("injected credential read failure for {target}"));
            }
            self.inner.get(target)
        }

        fn set(&self, target: &str, value: &str) -> Result<(), String> {
            self.inner.set(target, value)
        }
    }

    #[cfg(test)]
    impl AutonomousState {
        fn with_failing_head_store(paths: &CodeDwellerPaths, inner: MemoryKeyStore) -> Self {
            let root_id = data_root_id(paths);
            let head_target = format!("{CHAIN_HEAD_PREFIX}{root_id}");
            Self::new(
                paths,
                Box::new(FailOnSetKeyStore {
                    inner,
                    fail_target: head_target,
                }),
            )
        }
    }

    // When the Credential Manager head-commit write fails at the FreshChain
    // stage, `initialize_chain` must return an error (tamper set by the caller
    // in production via `initialize`). The incident record remains at stage
    // FreshChain, the quarantine evidence is preserved, and the prior
    // (corrupt) anchor is never overwritten with the new head.
    #[test]
    fn credential_manager_commit_failure_leaves_evidence_intact() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("cm-fail");

        // Build a valid chain, then corrupt it so recovery is triggered.
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        let old_anchor = store.raw_get(&scoped_target_for(&paths)).unwrap();
        corrupt_first_entry(&paths);

        // Re-init with a store that blocks writes to the head target.
        let failing = AutonomousState::with_failing_head_store(&paths, store.clone());
        let err = failing.init_for_test(&paths);

        // The error must propagate (fail-closed).
        assert!(err.is_err(), "CM commit failure must surface as an error");

        // The incident record was persisted (INCIDENT_PREFIX target is writable)
        // and is at stage FreshChain, not yet HeadCommitted.
        let incident = failing
            .incident_for_test()
            .expect("incident must be durable");
        assert_eq!(
            incident.stage,
            IncidentStage::FreshChain,
            "incident must not advance past the failed stage"
        );
        assert_eq!(incident.status, IncidentStatus::Unresolved);

        // The quarantine evidence exists and the original anchor is untouched.
        assert_eq!(quarantine_files(&paths).len(), 1);
        assert_eq!(
            store.raw_get(&scoped_target_for(&paths)).as_deref(),
            Some(old_anchor.as_str()),
            "prior anchor must not be overwritten on CM commit failure",
        );
    }

    #[test]
    fn scoped_head_read_error_is_durable_and_not_missing() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("scoped-read-error");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        let target = state.head_target.clone();

        let failing = AutonomousState::new(
            &paths,
            Box::new(FailOnGetKeyStore {
                inner: store.clone(),
                fail_target: target,
            }),
        );
        assert!(failing.init_for_test(&paths).is_err());
        let incident = failing
            .incident_for_test()
            .expect("head read failure must create a durable incident");

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(restart.tamper_active_for_test());
        assert_eq!(
            restart.incident_for_test().unwrap().incident_id,
            incident.incident_id
        );
        restart.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(!restart.tamper_active_for_test());
    }

    #[test]
    fn legacy_head_read_error_is_not_missing() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("legacy-read-error");
        seed_legacy_from_scoped(&store, &paths, 2);
        let active_before = fs::read(action_log_path(&paths)).unwrap();

        let failing = AutonomousState::new(
            &paths,
            Box::new(FailOnGetKeyStore {
                inner: store.clone(),
                fail_target: CHAIN_HEAD_TARGET_LEGACY.to_string(),
            }),
        );
        assert!(failing.init_for_test(&paths).is_err());
        assert!(failing.incident_for_test().is_some());
        assert!(store.raw_get(&scoped_target_for(&paths)).is_none());
        assert_eq!(fs::read(action_log_path(&paths)).unwrap(), active_before);

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(restart.tamper_active_for_test());
        restart.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(store.raw_get(&scoped_target_for(&paths)).is_some());
        assert!(!restart.tamper_active_for_test());
    }

    #[test]
    fn initialization_integrity_failure_survives_restart_until_repaired() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("malformed-init");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        let valid_bytes = fs::read(action_log_path(&paths)).unwrap();
        fs::write(action_log_path(&paths), b"{malformed\n").unwrap();

        let failing = AutonomousState::with_store(&paths, store.clone());
        assert!(failing.init_for_test(&paths).is_err());
        let incident = failing
            .incident_for_test()
            .expect("malformed log must create a durable incident");

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(restart.tamper_active_for_test());
        assert_eq!(
            restart.incident_for_test().unwrap().incident_id,
            incident.incident_id
        );
        assert!(restart.acknowledge_tamper_core(None, &paths).is_err());
        assert!(restart.tamper_active_for_test());

        fs::write(action_log_path(&paths), valid_bytes).unwrap();
        restart.acknowledge_tamper_core(None, &paths).unwrap();
        assert!(!restart.tamper_active_for_test());
    }

    #[test]
    fn acknowledgement_without_incident_cannot_clear_active_warning() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("ack-no-incident");
        write_valid_chain(&paths, 1);
        let state = AutonomousState::with_store(&paths, store.clone());
        state.set_tamper_state("action-log", "initialization failed");

        assert!(state.acknowledge_tamper_core(None, &paths).is_err());
        assert!(state.tamper_active_for_test());
        assert!(state.incident_for_test().is_some());
    }

    #[test]
    fn orphaned_recovery_genesis_rehydrates_incident_without_requarantine() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("orphaned-genesis");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);
        state.init_for_test(&paths).unwrap();
        let incident = state.incident_for_test().unwrap();
        let active_bytes = fs::read(action_log_path(&paths)).unwrap();
        store.raw_remove(&state.incident_target);

        let restart = AutonomousState::with_store(&paths, store.clone());
        restart.init_for_test(&paths).unwrap();
        assert!(restart.tamper_active_for_test());
        assert_eq!(
            restart.incident_for_test().unwrap().incident_id,
            incident.incident_id
        );
        assert_eq!(fs::read(action_log_path(&paths)).unwrap(), active_bytes);
        assert_eq!(quarantine_files(&paths).len(), 1);
    }

    #[test]
    fn relocated_data_root_can_acknowledge_against_the_previous_protected_anchor() {
        let store = MemoryKeyStore::default();
        let base = temp_paths("relocated-root");
        let workspace = base.data_root.join("workspace");
        let previous = CodeDwellerPaths::for_data_root(workspace.join(".codedweller"));
        let moved = CodeDwellerPaths::from_roots(
            base.data_root.join("moved-data"),
            "controller-hardcoded".to_string(),
            workspace,
        );
        let original = AutonomousState::with_store(&previous, store.clone());
        original.append_for_test(&previous, "tool:write_file").unwrap();
        corrupt_first_entry(&previous);
        original.init_for_test(&previous).unwrap();
        original.acknowledge_tamper_core(None, &previous).unwrap();
        // The original incident was already acknowledged; the copied log still
        // contains its recovery genesis, as in the experimental data-root move.
        store.raw_remove(&original.incident_target);
        let old_anchor = store.raw_get(&original.head_target).unwrap();
        let old_log = fs::read(action_log_path(&previous)).unwrap();
        fs::create_dir_all(&moved.logs).unwrap();
        fs::write(action_log_path(&moved), &old_log).unwrap();
        for file in quarantine_files(&previous) {
            fs::copy(previous.logs.join(&file), moved.logs.join(&file)).unwrap();
        }

        let state = AutonomousState::with_store(&moved, store.clone());
        // Model the verification-required record created by the broken build.
        let lines = read_chained_lines(&action_log_path(&moved)).unwrap();
        let pending = state.reconcile_recovery_genesis(&lines[0].entry).unwrap();
        state.persist_incident(&pending).unwrap();
        state.init_for_test(&moved).unwrap();
        assert!(state.tamper_active_for_test());
        let result = state.acknowledge_tamper_core(None, &moved).unwrap();
        assert!(!result.tamper_active);
        assert_eq!(store.raw_get(&original.head_target).unwrap(), old_anchor);
        assert_eq!(fs::read(action_log_path(&previous)).unwrap(), old_log);
        assert_eq!(quarantine_files(&moved), quarantine_files(&previous));
        let restarted = AutonomousState::with_store(&moved, store);
        restarted.init_for_test(&moved).unwrap();
        assert!(!restarted.tamper_active_for_test());
    }

    fn relocation_fixture(label: &str) -> (MemoryKeyStore, CodeDwellerPaths, CodeDwellerPaths) {
        let store = MemoryKeyStore::default();
        let base = temp_paths(label);
        let workspace = base.data_root.join("workspace");
        let previous = CodeDwellerPaths::for_data_root(workspace.join(".codedweller"));
        write_valid_chain(&previous, 1);
        AutonomousState::with_store(&previous, store.clone()).init_for_test(&previous).unwrap();
        let moved = CodeDwellerPaths::from_roots(
            base.data_root.join("moved"), "controller-hardcoded".to_string(), workspace,
        );
        fs::create_dir_all(&moved.logs).unwrap();
        fs::copy(action_log_path(&previous), action_log_path(&moved)).unwrap();
        (store, previous, moved)
    }

    #[test]
    fn relocation_rejects_changed_or_truncated_history_without_reanchoring() {
        for truncated in [false, true] {
            let (store, previous, moved) = relocation_fixture("relocation-mismatch");
            let state = AutonomousState::with_store(&moved, store.clone());
            let old_anchor = store.raw_get(&scoped_target_for(&previous)).unwrap();
            if truncated {
                let lines = read_chained_lines(&action_log_path(&moved)).unwrap();
                write_chained_lines(&action_log_path(&moved), &lines[..1]).unwrap();
            } else {
                corrupt_first_entry(&moved);
            }
            let evidence = fs::read(action_log_path(&moved)).unwrap();
            assert!(state.migrate_chain_head_from_root(&moved, &previous.data_root).is_err());
            assert!(store.raw_get(&state.head_target).is_none());
            assert_eq!(store.raw_get(&scoped_target_for(&previous)).unwrap(), old_anchor);
            assert_eq!(fs::read(action_log_path(&moved)).unwrap(), evidence);
            assert!(quarantine_files(&moved).is_empty());
        }
    }

    #[test]
    fn relocation_rejects_valid_but_uncommitted_trailing_history() {
        let (store, previous, moved) = relocation_fixture("relocation-trailing");
        let target = scoped_target_for(&previous);
        let anchor = store.raw_get(&target).unwrap();
        let source = AutonomousState::with_store(&previous, store.clone());
        source.init_for_test(&previous).unwrap();
        source.append_for_test(&previous, "tool:write_file").unwrap();
        store.raw_set(&target, &anchor);
        fs::copy(action_log_path(&previous), action_log_path(&moved)).unwrap();
        let state = AutonomousState::with_store(&moved, store.clone());
        assert!(state.migrate_chain_head_from_root(&moved, &previous.data_root).is_err());
        assert!(store.raw_get(&state.head_target).is_none());
    }

    #[test]
    fn relocation_does_not_recreate_missing_previous_authority() {
        let (store, previous, moved) = relocation_fixture("relocation-missing");
        store.raw_remove(&scoped_target_for(&previous));
        let state = AutonomousState::with_store(&moved, store.clone());
        assert!(state.init_for_test(&moved).is_err());
        assert!(state.tamper_active_for_test());
        assert!(store.raw_get(&state.head_target).is_none());
    }

    #[test]
    fn relocation_preserves_an_existing_destination_anchor() {
        let (store, previous, moved) = relocation_fixture("relocation-existing");
        let state = AutonomousState::with_store(&moved, store.clone());
        state.write_chain_head(&state.head_target, &ChainHeadState {
            head: "different-protected-history".to_string(), offset: 1, entry_count: 1,
        }).unwrap();
        let anchor = store.raw_get(&state.head_target).unwrap();
        assert!(!state.migrate_chain_head_from_root(&moved, &previous.data_root).unwrap());
        assert_eq!(store.raw_get(&state.head_target).unwrap(), anchor);
    }

    #[test]
    fn completed_relocation_cannot_rebootstrap_a_rolled_back_log() {
        let (store, previous, moved) = relocation_fixture("relocation-replay");
        let state = AutonomousState::with_store(&moved, store.clone());
        assert!(state.migrate_chain_head_from_root(&moved, &previous.data_root).unwrap());
        state.append_for_test(&moved, "tool:write_file").unwrap();
        store.raw_remove(&state.head_target);
        fs::copy(action_log_path(&previous), action_log_path(&moved)).unwrap();
        assert!(state.migrate_chain_head_from_root(&moved, &previous.data_root).is_err());
        assert!(store.raw_get(&state.head_target).is_none());
    }

    #[test]
    fn interrupted_relocation_resumes_from_its_protected_migration_record() {
        let (store, previous, moved) = relocation_fixture("relocation-resume");
        let failing = AutonomousState::new(&moved, Box::new(FailOnSetKeyStore {
            inner: store.clone(), fail_target: scoped_target_for(&moved),
        }));
        assert!(failing.migrate_chain_head_from_root(&moved, &previous.data_root).is_err());
        store.raw_remove(&scoped_target_for(&previous));
        let restarted = AutonomousState::with_store(&moved, store.clone());
        assert!(restarted.migrate_chain_head_from_root(&moved, &previous.data_root).unwrap());
        restarted.sync_head_from_fresh_chain(&moved).unwrap();
    }

    #[test]
    fn relocation_preserves_unresolved_source_incident() {
        let (store, previous, moved) = relocation_fixture("relocation-incident");
        let original = AutonomousState::with_store(&previous, store.clone());
        corrupt_first_entry(&previous);
        original.init_for_test(&previous).unwrap();
        let source_incident = original.incident_for_test().unwrap();
        let source_record = store.raw_get(&original.incident_target).unwrap();
        fs::copy(action_log_path(&previous), action_log_path(&moved)).unwrap();
        let state = AutonomousState::with_store(&moved, store.clone());
        state.init_for_test(&moved).unwrap();
        let incident = state.incident_for_test().unwrap();
        assert_eq!(incident.incident_id, source_incident.incident_id);
        assert_eq!(incident.root_id, state.root_id);
        assert_eq!(incident.status, IncidentStatus::Unresolved);
        assert!(state.tamper_active_for_test());
        assert_eq!(store.raw_get(&original.incident_target).unwrap(), source_record);
    }

    #[test]
    fn relocation_propagates_previous_read_and_destination_write_failures() {
        for read_failure in [false, true] {
            let (store, previous, moved) = relocation_fixture("relocation-keystore-failure");
            let state = AutonomousState::new(&moved, if read_failure {
                Box::new(FailOnGetKeyStore { inner: store.clone(), fail_target: scoped_target_for(&previous) })
            } else {
                Box::new(FailOnSetKeyStore { inner: store.clone(), fail_target: scoped_target_for(&moved) })
            });
            assert!(state.migrate_chain_head_from_root(&moved, &previous.data_root).is_err());
            assert!(store.raw_get(&state.head_target).is_none());
            assert!(store.raw_get(&scoped_target_for(&previous)).is_some());
        }
    }

    #[test]
    fn relocation_refuses_malformed_source_incident_before_committing_anchor() {
        let (store, previous, moved) = relocation_fixture("relocation-bad-incident");
        let source = AutonomousState::with_store(&previous, store.clone());
        store.raw_set(&source.incident_target, "{malformed");
        let state = AutonomousState::with_store(&moved, store.clone());
        assert!(state.migrate_chain_head_from_root(&moved, &previous.data_root).is_err());
        assert!(store.raw_get(&state.head_target).is_none());
    }

    #[test]
    fn relocation_is_not_guessed_for_other_data_root_configurations() {
        let (store, _, mut moved) = relocation_fixture("relocation-explicit-origin");
        moved.source = "env:CODE_DWELLER_APP_DATA_ROOT".to_string();
        let state = AutonomousState::with_store(&moved, store.clone());
        assert!(state.init_for_test(&moved).is_err());
        assert!(store.raw_get(&state.head_target).is_none());
    }

    #[test]
    fn verified_relocated_root_remains_valid_when_source_workspace_changes() {
        let (store, previous, mut moved) = relocation_fixture("relocation-workspace-change");
        let state = AutonomousState::with_store(&moved, store);
        state.migrate_chain_head_from_root(&moved, &previous.data_root).unwrap();
        moved.source_root = moved.data_root.join("another-project");
        state.init_for_test(&moved).unwrap();
        assert!(!state.tamper_active_for_test());
    }

    #[test]
    fn managed_history_with_missing_scoped_anchor_does_not_bootstrap() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("lost-scoped");
        write_valid_chain(&paths, 1);
        let state = AutonomousState::with_store(&paths, store.clone());
        state.init_for_test(&paths).unwrap();
        let active_bytes = fs::read(action_log_path(&paths)).unwrap();
        store.raw_remove(&state.head_target);

        let restart = AutonomousState::with_store(&paths, store.clone());
        assert!(restart.init_for_test(&paths).is_err());
        assert!(restart.tamper_active_for_test());
        assert!(restart.incident_for_test().is_some());
        assert!(store.raw_get(&restart.head_target).is_none());
        assert_eq!(fs::read(action_log_path(&paths)).unwrap(), active_bytes);
    }

    #[test]
    fn fresh_chain_sync_propagates_scoped_read_error() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("sync-read-error");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();

        let failing = AutonomousState::new(
            &paths,
            Box::new(FailOnGetKeyStore {
                inner: store,
                fail_target: state.head_target.clone(),
            }),
        );
        assert!(failing.sync_head_from_fresh_chain(&paths).is_err());
    }

    #[test]
    fn crash_resume_after_fresh_chain_before_head_commit() {
        run_crash_resume(IncidentStage::FreshChain, |state, paths, incident| {
            fs::rename(
                action_log_path(paths),
                paths.logs.join(&incident.quarantine_file),
            )
            .unwrap();
            state.establish_fresh_chain(paths, incident).unwrap();
        });
    }

    // When the quarantine already exists alongside a fresh active log (the
    // "both present" edge case), `quarantine_active_log` must refuse to
    // overwrite evidence and return an error. The incident stays Unresolved.
    #[test]
    fn quarantine_collision_does_not_overwrite_evidence() {
        let store = MemoryKeyStore::default();
        let paths = temp_paths("q-collision");
        let state = AutonomousState::with_store(&paths, store.clone());
        state.append_for_test(&paths, "tool:write_file").unwrap();
        corrupt_first_entry(&paths);

        // First init: quarantine created, fresh chain established, head committed.
        let r1 = AutonomousState::with_store(&paths, store.clone());
        r1.init_for_test(&paths).unwrap();
        let incident = r1.incident_for_test().unwrap();
        let quarantine_name = incident.quarantine_file.clone();
        let q_bytes = fs::read(paths.logs.join(&quarantine_name)).unwrap();

        // Simulate a new active log appearing alongside the existing quarantine
        // (e.g. a concurrent process wrote a new log while we were mid-recovery).
        fs::write(action_log_path(&paths), b"unexpected-active-log\n").unwrap();

        // drive_recovery called from AutonomousState init would hit the collision.
        // Use acknowledge_tamper_core (which calls drive_recovery to finish) as the
        // proxy surface: it must return an error.
        let collision_err = r1.acknowledge_tamper_core(None, &paths);
        assert!(collision_err.is_err(), "collision must surface as an error");

        // Quarantine bytes must be untouched.
        assert_eq!(
            fs::read(paths.logs.join(&quarantine_name)).unwrap(),
            q_bytes,
            "quarantine evidence must not be overwritten",
        );
    }

    // ---- test helpers ----------------------------------------------------

    /// Write a valid N-entry chain to the active log with no anchor of any kind.
    fn write_valid_chain(paths: &CodeDwellerPaths, count: usize) {
        let mut head = GENESIS.to_string();
        let mut lines = Vec::new();
        for index in 0..count {
            let entry = json!({
                "id": Uuid::new_v4().to_string(),
                "timestamp": Utc::now().to_rfc3339(),
                "reversibility": "snapshot",
                "actionType": format!("tool:write_file-{index}"),
                "description": "seed",
                "target": "t",
                "mode": "manual",
                "cancelled": false,
            });
            let hash = hash_entry(&head, &canonical_entry(&entry).unwrap());
            lines.push(ChainedLine {
                prev_hash: head.clone(),
                hash: hash.clone(),
                entry,
            });
            head = hash;
        }
        write_chained_lines(&action_log_path(paths), &lines).unwrap();
    }

    /// Forge the first entry's description in place without re-signing, breaking
    /// the internal hash chain (simulates after-the-fact tampering).
    fn corrupt_first_entry(paths: &CodeDwellerPaths) {
        let path = action_log_path(paths);
        let mut lines = read_chained_lines(&path).unwrap();
        assert!(!lines.is_empty());
        if let Some(object) = lines[0].entry.as_object_mut() {
            object.insert(
                "description".to_string(),
                Value::from(format!("forged-{}", Uuid::new_v4())),
            );
        }
        write_chained_lines(&path, &lines).unwrap();
    }
    // Containment bypass must be an ordinary protected permission: every
    // existing authority source applies to it, exactly like any other action.
    #[test]
    fn uncontained_execution_follows_normal_autonomous_policy() {
        // Explicit allowlist/preapproval: no prompt.
        let pre = resolve_autonomous_decision(
            is_hard_boundary(registry::UNCONTAINED_EXECUTION),
            AutonomousMode::Autonomous,
            registry::UNCONTAINED_EXECUTION,
            &preapproved(&[registry::UNCONTAINED_EXECUTION]),
            false,
            true,
        );
        assert_eq!(pre.0, "allow");
        assert!(!pre.1, "an allowlisted containment bypass must not prompt");
        assert_eq!(pre.3, "autonomous-preapproved");

        // FAFO semantics apply too.
        let fafo = resolve_autonomous_decision(
            is_hard_boundary(registry::UNCONTAINED_EXECUTION),
            AutonomousMode::Fafo,
            registry::UNCONTAINED_EXECUTION,
            &preapproved(&[]),
            false,
            true,
        );
        assert_eq!(fafo.0, "allow");
        assert!(!fafo.1);
        assert_eq!(fafo.3, "fafo-non-hard");

        // Nothing granted: it prompts instead of being silently allowed.
        let manual = resolve_autonomous_decision(
            is_hard_boundary(registry::UNCONTAINED_EXECUTION),
            AutonomousMode::Autonomous,
            registry::UNCONTAINED_EXECUTION,
            &preapproved(&[]),
            false,
            true,
        );
        assert_eq!(manual.0, "prompt");
        assert!(manual.1);
    }

    #[test]
    fn uncontained_execution_is_never_silently_allowed_without_authority() {
        // With no preapproval and no FAFO the containment bypass must reach the
        // user. Denial then stops the action; approval lets it run on the host.
        let decision = resolve_autonomous_decision(
            false,
            AutonomousMode::Autonomous,
            registry::UNCONTAINED_EXECUTION,
            &preapproved(&[]),
            false,
            true,
        );
        assert_eq!(decision.0, "prompt");
        assert!(decision.1);
        assert_eq!(decision.3, "autonomous-off-list");
    }
}
