//! Run evidence projection (E1–E3).
//!
//! One authoritative source — the durable execution log for the run's own
//! session — feeding three consumers:
//!
//! - E1 (human): the parent thread's evidence artifact carries exact per-file
//!   diffs for everything this run edited, attributed to this run's tool calls.
//! - E3 (model): a BOUNDED projection (inline caps, deterministic overflow,
//!   evidence references for everything omitted) is what reaches model-facing
//!   history and wake/review payloads.
//! - E2 (run pane): the committed turn's tool timeline (with file-edit
//!   semantics) is rebuilt from the same events and persisted on the message,
//!   so a reloaded run pane replays tools and diffs, not just prose.
//!
//! No second diff authority: every diff here is the `FileEditView` the
//! executor computed at tool-execution time (`file_edit_view`), read back from
//! the durable `toolExecuted` records. Provenance (run session, tool call id,
//! request id, timestamp) rides on every item.

use crate::{
    paths::CodeDwellerPaths,
    sessions::{AgentRun, RunStatus},
    tool_semantics::ToolSemanticsView,
    tool_timeline::{ToolCall, ToolCallStatus, ToolCorrelation, ToolTargetView, ToolTimeline,
                    ToolTimelineHost, ToolTimelineItem, ToolTimelineSource, TOOL_TIMELINE_SCHEMA_VERSION},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) const COMMAND_EFFECT_POLICY_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CommandEffectClass {
    ReadOnly,
    BoundedCleanupContained,
    UnknownOrConsequential,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CommandEffectLifetime {
    Foreground,
    Background,
}

/// Small, non-secret policy persisted on the authoritative initial
/// `toolExecuted` event for every `run_command`. It deliberately carries no
/// command, environment, output, preview, or resolved path list.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CommandEffectPolicy {
    pub(crate) schema_version: u32,
    pub(crate) class: CommandEffectClass,
    pub(crate) lifetime: CommandEffectLifetime,
}

impl CommandEffectPolicy {
    pub(crate) fn new(
        class: CommandEffectClass,
        lifetime: CommandEffectLifetime,
    ) -> Self {
        Self {
            schema_version: COMMAND_EFFECT_POLICY_SCHEMA_VERSION,
            class,
            lifetime,
        }
    }
}

/// Worst-case result of all command calls in one evidence scope. The two
/// booleans are independent so disposition can refuse while any background
/// process is active, while publication still treats any unresolved
/// assessment as manual fallout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CommandEffectAssessment {
    pub(crate) unresolved: bool,
    pub(crate) active_background: bool,
}

impl CommandEffectAssessment {
    fn absorb(&mut self, other: Self) {
        self.unresolved |= other.unresolved;
        self.active_background |= other.active_background;
    }
}

const COMMAND_EFFECT_STATE_SCHEMA_VERSION: u32 = 1;
const COMMAND_EFFECT_STATE_DIR: &str = ".command-effects";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActiveBackgroundCommand {
    request_id: String,
    class: CommandEffectClass,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingBackgroundTerminal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
}

/// Compact durable index for command effects. The execution log remains the
/// evidence authority; this file is the O(1) projection used by hot UI and
/// result-publication paths so they never rescan every historical log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunCommandEffectState {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    unresolved_requests: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    active_background: BTreeMap<String, ActiveBackgroundCommand>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_background_terminal: BTreeMap<String, PendingBackgroundTerminal>,
}

impl Default for RunCommandEffectState {
    fn default() -> Self {
        Self {
            schema_version: COMMAND_EFFECT_STATE_SCHEMA_VERSION,
            unresolved_requests: std::collections::BTreeSet::new(),
            active_background: BTreeMap::new(),
            pending_background_terminal: BTreeMap::new(),
        }
    }
}

fn command_effect_state_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn command_effect_state_id_valid(run_session_id: &str) -> bool {
    let run_session_id = run_session_id.trim();
    run_session_id.len() >= 6
        && run_session_id.len() <= 120
        && run_session_id.starts_with("sess-")
        && run_session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn command_effect_state_path(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<std::path::PathBuf, String> {
    let run_session_id = run_session_id.trim();
    if !command_effect_state_id_valid(run_session_id) {
        return Err(format!("invalid session id: {run_session_id}"));
    }
    Ok(paths
        .sessions
        .join(COMMAND_EFFECT_STATE_DIR)
        .join(format!("{run_session_id}.json")))
}

fn load_command_effect_state(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<Option<RunCommandEffectState>, String> {
    if !command_effect_state_id_valid(run_session_id) {
        return Ok(None);
    }
    let path = command_effect_state_path(paths, run_session_id)?;
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path)
        .map_err(|error| format!("read command-effect state {}: {error}", path.display()))?;
    let state: RunCommandEffectState = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse command-effect state {}: {error}", path.display()))?;
    if state.schema_version != COMMAND_EFFECT_STATE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported command-effect state schema {} for run {run_session_id}",
            state.schema_version
        ));
    }
    Ok(Some(state))
}

fn save_command_effect_state(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    state: &RunCommandEffectState,
) -> Result<(), String> {
    let path = command_effect_state_path(paths, run_session_id)?;
    let bytes = serde_json::to_vec(state)
        .map_err(|error| format!("serialize command-effect state: {error}"))?;
    match crate::soul_defaults::atomic_write(&path, &bytes) {
        Ok(()) => Ok(()),
        Err(error) => {
            // A stale projection is worse than no projection: absence forces
            // the bounded legacy/raw-log recovery path instead of trusting old
            // active-background state.
            let _ = std::fs::remove_file(&path);
            Err(format!(
                "persist command-effect state {}: {error:?}",
                path.display()
            ))
        }
    }
}

/// Create the empty projection before a delegated run can execute its first
/// command. Presence means the index is complete from this run's birth; absence
/// identifies legacy runs that may require one bounded raw-log recovery scan.
pub(crate) fn initialize_run_command_effect_state(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    let _guard = command_effect_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if load_command_effect_state(paths, run_session_id)?.is_some() {
        return Ok(());
    }
    save_command_effect_state(paths, run_session_id, &RunCommandEffectState::default())
}

/// Remove the compact projection when the delegated run itself is permanently
/// deleted. The execution log remains the historical evidence authority.
pub(crate) fn remove_run_command_effect_state(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    let _guard = command_effect_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !command_effect_state_id_valid(run_session_id) {
        return Ok(());
    }
    let path = command_effect_state_path(paths, run_session_id)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "remove command-effect state {}: {error}",
            path.display()
        )),
    }
}

fn assessment_from_state(
    state: &RunCommandEffectState,
    request_id: Option<&str>,
) -> CommandEffectAssessment {
    let active: Vec<_> = state
        .active_background
        .values()
        .filter(|entry| request_id.map_or(true, |request_id| entry.request_id == request_id))
        .collect();
    let pending_terminal = state.pending_background_terminal.values().any(|entry| {
        request_id.map_or(true, |request_id| {
            entry.request_id.as_deref().map_or(true, |pending| pending == request_id)
        })
    });
    let unresolved = request_id.map_or_else(
        || !state.unresolved_requests.is_empty(),
        |request_id| state.unresolved_requests.contains(request_id),
    ) || pending_terminal
        || active
            .iter()
            .any(|entry| entry.class != CommandEffectClass::ReadOnly);
    CommandEffectAssessment {
        unresolved,
        active_background: !active.is_empty(),
    }
}

/// Cheap projection for UI/action availability. It never falls back to the raw
/// execution logs: missing state means a legacy run, not permission to put a
/// full-log scan back on a render/catalog path.
pub(crate) fn cached_run_command_effects(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<Option<CommandEffectAssessment>, String> {
    let _guard = command_effect_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(load_command_effect_state(paths, run_session_id)?
        .as_ref()
        .map(|state| assessment_from_state(state, None)))
}

/// Historical uncertainty is not a live command. Check the durable lifetime
/// projection independently before removing a private checkout; an unmatched
/// terminal event is incomplete evidence, not a proof of quiescence. Legacy
/// runs with unresolved fallout must use their original execution log.
pub(crate) fn verify_private_workspace_command_quiescence(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    unresolved_fallout: bool,
) -> Result<(), String> {
    {
        let _guard = command_effect_state_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = load_command_effect_state(paths, run_session_id)? {
            if !state.active_background.is_empty() || !state.pending_background_terminal.is_empty() {
                return Err("background command lifetime evidence is not settled".to_string());
            }
            return Ok(());
        }
    }
    if unresolved_fallout && assess_run_command_effects(paths, run_session_id)?.active_background {
        return Err("background command is still active".to_string());
    }
    // Pre-index runs without unresolved fallout retain the existing durable
    // execution-owner settlement gate. No historical state is rewritten.
    Ok(())
}

/// Increment the compact projection from the same durable toolExecuted event
/// that is appended to the execution log. Returns false for unrelated events
/// and for legacy runs with no initialized state.
pub(crate) fn record_command_effect_event(
    paths: &CodeDwellerPaths,
    value: &Value,
) -> Result<bool, String> {
    let record_type = value
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| value.get("eventType").and_then(Value::as_str));
    if record_type != Some("toolExecuted") {
        return Ok(false);
    }
    let payload = value.get("payload").unwrap_or(value);
    if payload.get("toolName").and_then(Value::as_str) != Some("run_command") {
        return Ok(false);
    }
    let run_session_id = payload
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "run_command effect event has no sessionId".to_string())?;
    let tool_call_id = payload
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("run_command effect event for {run_session_id} has no toolCallId"))?;
    let status = payload
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!("run_command {tool_call_id} for run {run_session_id} has no terminal status")
        })?;
    validate_command_status(tool_call_id, status)?;

    let _guard = command_effect_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(mut state) = load_command_effect_state(paths, run_session_id)? else {
        return Ok(false);
    };

    if let Some(raw_policy) = payload.get("commandEffectPolicy") {
        let policy = parse_command_effect_policy(raw_policy, tool_call_id)?;
        if policy.lifetime == CommandEffectLifetime::Foreground && status == "running" {
            return Err(format!(
                "foreground run_command {tool_call_id} cannot be running"
            ));
        }
        let request_id = payload
            .get("hostRequestId")
            .or_else(|| payload.get("requestId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!(
                    "run_command {tool_call_id} for run {run_session_id} has no request identity"
                )
            })?
            .to_string();
        let not_executed = matches!(
            status,
            "denied"
                | "blocked"
                | "not_executed"
                | "cancelled"
                | "review"
                | "redirect"
                | "repairing"
        );
        if !not_executed && policy.class == CommandEffectClass::UnknownOrConsequential {
            state.unresolved_requests.insert(request_id.clone());
        }
        if !not_executed
            && policy.lifetime == CommandEffectLifetime::Background
            && status == "running"
        {
            if let Some(pending) = state.pending_background_terminal.remove(tool_call_id) {
                if pending
                    .request_id
                    .as_deref()
                    .is_some_and(|pending_request_id| pending_request_id != request_id)
                {
                    return Err(format!(
                        "background terminal event for run_command {tool_call_id} has conflicting request identity"
                    ));
                }
                save_command_effect_state(paths, run_session_id, &state)?;
                return Ok(true);
            }
            let next = ActiveBackgroundCommand {
                request_id,
                class: policy.class,
            };
            if let Some(existing) = state.active_background.get(tool_call_id) {
                if existing != &next {
                    return Err(format!(
                        "run_command {tool_call_id} has conflicting active background effect state"
                    ));
                }
            } else {
                state
                    .active_background
                    .insert(tool_call_id.to_string(), next);
            }
        }
    } else {
        if payload.get("background").and_then(Value::as_bool) != Some(true)
            || status == "running"
        {
            return Err(format!(
                "run_command {tool_call_id} is missing its command effect policy"
            ));
        }
        let terminal_request_id = payload
            .get("hostRequestId")
            .or_else(|| payload.get("requestId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if let Some(active) = state.active_background.remove(tool_call_id) {
            if let Some(request_id) = terminal_request_id.as_deref() {
                if request_id != active.request_id {
                    return Err(format!(
                        "background terminal event for run_command {tool_call_id} has conflicting request identity"
                    ));
                }
            }
        } else {
            state.pending_background_terminal.insert(
                tool_call_id.to_string(),
                PendingBackgroundTerminal {
                    request_id: terminal_request_id,
                },
            );
        }
    }

    save_command_effect_state(paths, run_session_id, &state)?;
    Ok(true)
}

/// E3 caps, in code so tests can pin them. Deterministic overflow: a file's
/// diff is either fully inline or fully referred — never truncated mid-hunk.
pub(crate) const MAX_INLINE_FILES: usize = 4;
pub(crate) const MAX_INLINE_DIFF_CHARS: usize = 6_000;
/// Cap for the model-facing evidence text as a whole (defense in depth over
/// the per-file caps).
pub(crate) const MAX_EVIDENCE_TEXT_CHARS: usize = 12_000;

/// One exact file edit this run performed, read back from its durable
/// `toolExecuted` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileEditEvidence {
    pub tool_call_id: String,
    pub request_id: Option<String>,
    pub path: String,
    /// "created" | "modified"
    pub op: String,
    pub added: u32,
    pub removed: u32,
    /// The exact diff body the executor computed at execution time.
    pub diff: Option<String>,
    pub truncated: bool,
    pub recorded_at: Option<String>,
}

/// E3: the bounded model-facing projection of one run's edit evidence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RunEvidenceProjection {
    pub run_session_id: String,
    pub display_name: String,
    pub correction_round: u32,
    /// Every edited file, in first-touched order (deduped by path: the latest
    /// edit per path carries its final recorded diff).
    pub files: Vec<FileEditEvidence>,
    /// Files whose exact diff is inlined in the model-facing projection.
    pub inline_tool_call_ids: Vec<String>,
    /// Files over the inline caps: summary line + evidence reference only.
    pub omitted: Vec<OmittedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OmittedFile {
    pub path: String,
    pub tool_call_id: String,
    pub added: u32,
    pub removed: u32,
}

/// Scan the durable execution log for this run session's file-edit evidence.
/// Attribution is by the stamped session id — a sibling worker's edits on the
/// same paths are different sessions and can never appear here.
pub(crate) fn file_edit_evidence_for_run(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<Vec<FileEditEvidence>, String> {
    let run_session_id = run_session_id.trim();
    if run_session_id.is_empty() {
        return Err("invalid session id".to_string());
    }
    let wanted = HashSet::from([run_session_id.to_string()]);
    Ok(file_edit_evidence_for_runs(paths, &wanted)?
        .remove(run_session_id)
        .unwrap_or_default())
}

/// One historical-log pass for ALL missing reports in a boot recovery batch,
/// rather than one full JSON parse of the same logs per actionable run.
pub(crate) fn file_edit_evidence_for_runs(
    paths: &CodeDwellerPaths,
    wanted: &HashSet<String>,
) -> Result<HashMap<String, Vec<FileEditEvidence>>, String> {
    if wanted.is_empty() {
        return Ok(HashMap::new());
    }
    let mut log_files: Vec<std::path::PathBuf> = std::fs::read_dir(&paths.logs)
        .map_err(|error| format!("read logs dir: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    log_files.sort();
    // Newest first; the dedupe below keeps the LATEST edit per tool call.
    log_files.reverse();

    // toolCallId -> (evidence, sort key). Deduped: one row per tool call.
    let mut by_run: HashMap<String, BTreeMap<String, (FileEditEvidence, String)>> = HashMap::new();
    for path in &log_files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in content.lines().rev() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let candidate_sessions = [
                value.get("sessionId").and_then(Value::as_str),
                value.get("provenance").and_then(|v| v.get("sessionId")).and_then(Value::as_str),
                value.get("payload").and_then(|v| v.get("sessionId")).and_then(Value::as_str),
                value.get("result").and_then(|v| v.get("sessionId")).and_then(Value::as_str),
            ];
            if !candidate_sessions.iter().flatten().any(|id| wanted.contains(*id)) {
                continue;
            }
            let Some(edit) = file_edit_from_record(&value) else {
                continue;
            };
            let sort_key = edit
                .recorded_at
                .clone()
                .unwrap_or_else(|| String::new());
            for session_id in candidate_sessions.into_iter().flatten().filter(|id| wanted.contains(*id)) {
                by_run.entry(session_id.to_owned()).or_default()
                    .entry(edit.tool_call_id.clone())
                    .and_modify(|(existing, existing_key)| {
                        if sort_key >= *existing_key {
                            *existing = edit.clone();
                            *existing_key = sort_key.clone();
                        }
                    })
                    .or_insert((edit.clone(), sort_key.clone()));
            }
        }
    }
    Ok(by_run.into_iter().map(|(id, calls)| {
        let mut edits: Vec<FileEditEvidence> = calls.into_values().map(|(edit, _)| edit).collect();
        edits.sort_by(|a, b| {
            a.recorded_at.cmp(&b.recorded_at)
                .then_with(|| a.tool_call_id.cmp(&b.tool_call_id))
        });
        (id, edits)
    }).collect())
}

/// Session attribution, mirroring `tool_evidence_for_session`: the stamped
/// top-level id, the provenance block, or the payload/result block.
fn belongs_to_session(value: &Value, run_session_id: &str) -> bool {
    value.get("sessionId").and_then(Value::as_str) == Some(run_session_id)
        || value
            .get("provenance")
            .and_then(|provenance| provenance.get("sessionId"))
            .and_then(Value::as_str)
            == Some(run_session_id)
        || value
            .get("payload")
            .and_then(|payload| payload.get("sessionId"))
            .and_then(Value::as_str)
            == Some(run_session_id)
        || value
            .get("result")
            .and_then(|result| result.get("sessionId"))
            .and_then(Value::as_str)
            == Some(run_session_id)
}

/// Pull one file-edit evidence item out of a durable record, if it is one.
/// Handles both durable shapes: the `toolExecuted` runtime event (payload
/// fields FLATTENED to the top level — `ExecutionEvent` serializes the enum as
/// `type` and flattens the payload) and the `toolEvidenceRecorded` substrate
/// (under `result`).
fn file_edit_from_record(value: &Value) -> Option<FileEditEvidence> {
    // Runtime events and the durable substrate both serialize their record
    // type as `type`; `eventType` is kept as a defensive fallback.
    let record_type = value
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| value.get("eventType").and_then(Value::as_str))?;
    // A flattened event IS its own payload; a nested one (if any emitter ever
    // writes one) still reads through `payload`.
    fn flattened(value: &Value) -> &Value {
        value.get("payload").unwrap_or(value)
    }
    let (semantics, tool_call_id, request_id, recorded_at) = match record_type {
        "toolExecuted" => {
            let payload = flattened(value);
            (
                payload.get("semanticsView")?,
                payload.get("toolCallId").and_then(Value::as_str)?,
                payload
                    .get("hostRequestId")
                    .or_else(|| payload.get("requestId"))
                    .and_then(Value::as_str),
                value.get("timestamp").and_then(Value::as_str),
            )
        }
        "toolEvidenceRecorded" => {
            let result = value.get("result")?;
            (
                result.get("semanticsView")?,
                value.get("toolCallId").and_then(Value::as_str)?,
                value
                    .get("provenance")
                    .and_then(|provenance| provenance.get("requestId"))
                    .and_then(Value::as_str),
                value.get("recordedAt").and_then(Value::as_str),
            )
        }
        _ => return None,
    };
    let view: ToolSemanticsView = serde_json::from_value(semantics.clone()).ok()?;
    let ToolSemanticsView::FileEdit(edit) = view else {
        return None;
    };
    Some(FileEditEvidence {
        tool_call_id: tool_call_id.to_string(),
        request_id: request_id.map(str::to_string),
        path: edit.path,
        op: match edit.op {
            crate::tool_semantics::FileEditOp::Created => "created".to_string(),
            crate::tool_semantics::FileEditOp::Modified => "modified".to_string(),
        },
        added: edit.added,
        removed: edit.removed,
        diff: edit.diff,
        truncated: edit.truncated,
        recorded_at: recorded_at.map(str::to_string),
    })
}

/// E3 inline eligibility - the SINGLE predicate both consumers
/// (project_run_evidence's referral classification and bounded_evidence_text's
/// inline selection) use, so the projection and the model-facing text cannot
/// diverge: the diff must exist and not be truncated, and the file/character
/// caps must have room.
fn inline_eligible(
    file: &FileEditEvidence,
    inline_count: usize,
    inline_chars: usize,
) -> bool {
    file.diff.is_some()
        && !file.truncated
        && inline_count < MAX_INLINE_FILES
        && inline_chars
            + file.diff.as_ref().map(|diff| diff.chars().count()).unwrap_or(0)
            <= MAX_INLINE_DIFF_CHARS
}

/// Project a run's edit evidence into the E1/E3 split.
pub(crate) fn project_run_evidence(
    paths: &CodeDwellerPaths,
    run: &AgentRun,
    run_session_id: &str,
) -> RunEvidenceProjection {
    let files = file_edit_evidence_for_run(paths, run_session_id).unwrap_or_default();
    project_run_evidence_from_files(run, run_session_id, files)
}

/// Use a pre-scanned per-run evidence set when recovery has multiple reports.
pub(crate) fn project_run_evidence_from_files(
    run: &AgentRun,
    run_session_id: &str,
    files: Vec<FileEditEvidence>,
) -> RunEvidenceProjection {
    let mut projection = RunEvidenceProjection {
        run_session_id: run_session_id.to_string(),
        display_name: run.display_name.clone(),
        correction_round: run.correction_round,
        files: files.clone(),
        ..Default::default()
    };

    // Deterministic inline selection: recorded order, bounded by both caps,
    // never a truncated diff (its evidence reference still resolves).
    let mut inline_chars = 0usize;
    for file in &files {
        let eligible = inline_eligible(
            file,
            projection.inline_tool_call_ids.len(),
            inline_chars,
        );
        if eligible {
            inline_chars += file
                .diff
                .as_ref()
                .map(|diff| diff.chars().count())
                .unwrap_or(0);
            projection.inline_tool_call_ids.push(file.tool_call_id.clone());
        } else {
            projection.omitted.push(OmittedFile {
                path: file.path.clone(),
                tool_call_id: file.tool_call_id.clone(),
                added: file.added,
                removed: file.removed,
            });
        }
    }
    projection
}

/// E3: the bounded model-facing evidence text, built as measured sections -
/// never one large string with lines deleted afterward.
///
/// Sections, each appended only while the running total fits the global cap:
/// header, a bounded per-file summary prefix, an aggregate evidence-index
/// line for everything not individually listed, and whole inline diffs for
/// the listed files that fit. A diff is inlined whole or referred whole -
/// never cut mid-hunk. The aggregate names the existing enumeration path
/// (read_agent on the run lists every tool call; read_tool_output resolves
/// any toolCallId to the exact durable record), so omitted evidence stays
/// recoverable without a second evidence store.
pub(crate) fn bounded_evidence_text(projection: &RunEvidenceProjection) -> String {
    const AGGREGATE_RESERVE: usize = 512;
    const INLINE_STATE: &str = "exact diff inlined below";
    const REF_STATE_PREFIX: &str = "evidenceRef: toolCallId ";

    let summary_line = |path: &str, added: u32, removed: u32, op: &str, state: &str| -> String {
        format!("- {path} (+{added} -{removed}, {op}) - {state}")
    };
    let ref_state = |tool_call_id: &str| -> String {
        format!("{REF_STATE_PREFIX}{tool_call_id} (exact diff via read_tool_output)")
    };
    let aggregate_line = |listed: usize| -> String {
        let more = projection.files.len() - listed;
        format!("...and {more} more edited files. Full evidence index: `read_agent` on run {} enumerates every tool call of this run; retrieve any file's exact diff with `read_tool_output` by its toolCallId.",
            projection.run_session_id)
    };

    let mut out: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut inline_selected: Vec<(usize, FileEditEvidence)> = Vec::new();
    let mut inline_chars = 0usize;
    // Exact section measurement: every appended piece's real rendered length,
    // so the running total can never under-count.
    let section_len = |file: &FileEditEvidence| -> usize {
        "
Exact diff for ".chars().count()
            + file.path.chars().count()
            + " (toolCallId ".chars().count()
            + file.tool_call_id.chars().count()
            + "):
".chars().count()
            + file.diff.as_ref().map(|diff| diff.chars().count()).unwrap_or(0)
            + "
".chars().count()
    };

    let header = format!(
        "Changed files ({} file{} edited by {} round {}):",
        projection.files.len(),
        if projection.files.len() == 1 { "" } else { "s" },
        projection.display_name,
        projection.correction_round,
    );
    out.push(header.clone());
    used += header.chars().count() + 1;

    // Pass 1: summary lines, in recorded order, while they fit (reserving the
    // aggregate line). Inline candidacy is re-measured here against the
    // global budget - the projection's candidate set only orders the attempt.
    let mut listed: Vec<(usize, String)> = Vec::new();
    let mut aggregate = false;
    for (index, file) in projection.files.iter().enumerate() {
        let wants_inline =
            inline_eligible(file, inline_selected.len(), inline_chars);
        let state = if wants_inline {
            INLINE_STATE
        } else {
            &ref_state(&file.tool_call_id)[..]
        };
        let line = summary_line(&file.path, file.added, file.removed, &file.op, state);
        let line_len = line.chars().count() + 1;
        let diff_len = if wants_inline { section_len(file) } else { 0 };
        if used + line_len + diff_len + AGGREGATE_RESERVE > MAX_EVIDENCE_TEXT_CHARS {
            aggregate = true;
            break;
        }
        if wants_inline {
            inline_chars += file.diff.as_ref().map(|diff| diff.chars().count()).unwrap_or(0);
            inline_selected.push((index, file.clone()));
        }
        listed.push((index, line));
        // The inline section was measured (section_len) in the fit check and
        // must be added to the running total here - forgetting it was the
        // under-count that let the assembled text blow past the cap.
        used += line_len + diff_len;
    }

    // Pass 2: aggregate line for everything not individually listed.
    if aggregate {
        let line = aggregate_line(listed.len());
        out.push(line);
    }
    for (_, line) in &listed {
        out.push(line.clone());
    }

    // Pass 3: whole inline diffs, already measured into the budget above
    // (section_len counted the exact rendered length, including these
    // separators - nothing is added here that was not budgeted).
    for (_, file) in &inline_selected {
        if let Some(diff) = &file.diff {
            let section = format!(
                "
Exact diff for {} (toolCallId {}):
{}
",
                file.path, file.tool_call_id, diff
            );
            out.push(section);
        }
    }

    let text = out.join("
");
    debug_assert!(
        text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS,
        "bounded evidence text exceeded the global cap: {} chars",
        text.chars().count()
    );
    text
}

/// E1 payload schema: the exact-evidence serialization for the parent
/// thread's card. The UI consumer is unbounded by the model caps (the bounded
/// projection above is the OTHER consumer of the same evidence). Serialization
/// only — the rendering that consumes it lands with the E1 UI commit.
pub(crate) fn evidence_artifact(projection: &RunEvidenceProjection) -> Value {
    json!({
        "kind": "agentRunEvidence",
        "runSessionId": projection.run_session_id,
        "runDisplayName": projection.display_name,
        "correctionRound": projection.correction_round,
        "totalFiles": projection.files.len(),
        "files": projection.files.iter().map(|file| json!({
            "path": file.path,
            "op": file.op,
            "added": file.added,
            "removed": file.removed,
            "diff": file.diff,
            "truncated": file.truncated,
            "toolCallId": file.tool_call_id,
            "recordedAt": file.recorded_at,
        })).collect::<Vec<_>>(),
    })
}

/// E2: rebuild the committed turn's tool timeline from the run's durable
/// `toolExecuted` events for THIS request, so a reloaded run pane replays its
/// tool calls and diffs instead of only the final prose. The rows carry the
/// executor's own semantics views — no re-derivation.
pub(crate) fn timeline_for_request(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    request_id: &str,
    assistant_message_id: &str,
) -> Option<ToolTimeline> {
    let mut rows: Vec<ToolCall> = Vec::new();
    collect_request_tool_rows(paths, run_session_id, request_id, &mut rows);
    if rows.is_empty() {
        return None;
    }
    let timeline = ToolTimeline {
        schema_version: TOOL_TIMELINE_SCHEMA_VERSION,
        host: ToolTimelineHost {
            message_id: assistant_message_id.to_string(),
            source: ToolTimelineSource::Chat,
            request_id: Some(request_id.to_string()),
        },
        items: vec![ToolTimelineItem::ToolGroup {
            id: format!("run-tools:{request_id}"),
            title: "Tool work".to_string(),
            tools: rows,
        }],
    };
    crate::tool_timeline::validate_timeline(&timeline).ok()?;
    Some(timeline)
}

#[derive(Clone, Copy)]
enum CommandEvidenceScope<'a> {
    Run,
    Request(&'a str),
}

impl<'a> CommandEvidenceScope<'a> {
    fn request_id(self) -> Option<&'a str> {
        match self {
            Self::Run => None,
            Self::Request(request_id) => Some(request_id),
        }
    }

    fn malformed_line_is_scoped(self, line: &str, run_session_id: &str) -> bool {
        line.contains(run_session_id)
            && match self.request_id() {
                Some(request_id) => line.contains(&format!("\"{request_id}\"")),
                None => true,
            }
    }
}

#[derive(Debug, Default)]
struct CommandCallEvidence {
    policy: Option<CommandEffectPolicy>,
    initial_status: Option<String>,
    terminal_status: Option<String>,
}

/// Assess command fallout for one request. New runs use the compact durable
/// projection; legacy runs without one fall back to the raw-log authority.
pub(crate) fn assess_request_command_effects(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    request_id: &str,
) -> Result<CommandEffectAssessment, String> {
    let request_id = request_id.trim();
    if request_id.is_empty() {
        return Err("invalid request id".to_string());
    }
    {
        let _guard = command_effect_state_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = load_command_effect_state(paths, run_session_id)? {
            return Ok(assessment_from_state(&state, Some(request_id)));
        }
    }
    assess_command_effects(paths, run_session_id, CommandEvidenceScope::Request(request_id))
}

/// Assess command fallout across one delegated run. New runs use the compact
/// durable projection; legacy runs without one fall back to raw-log recovery.
pub(crate) fn assess_run_command_effects(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<CommandEffectAssessment, String> {
    {
        let _guard = command_effect_state_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = load_command_effect_state(paths, run_session_id)? {
            return Ok(assessment_from_state(&state, None));
        }
    }
    assess_command_effects(paths, run_session_id, CommandEvidenceScope::Run)
}

fn assess_command_effects(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    scope: CommandEvidenceScope<'_>,
) -> Result<CommandEffectAssessment, String> {
    let run_session_id = run_session_id.trim();
    if run_session_id.is_empty() {
        return Err("invalid session id".to_string());
    }
    if let Some(request_id) = scope.request_id() {
        if request_id.trim().is_empty() {
            return Err("invalid request id".to_string());
        }
    }

    let entries = std::fs::read_dir(&paths.logs)
        .map_err(|error| format!("read logs dir: {error}"))?;
    let mut log_files: Vec<std::path::PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("read logs directory entry: {error}"))?;
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
            .unwrap_or(false)
        {
            log_files.push(path);
        }
    }
    log_files.sort();
    let mut calls: BTreeMap<String, CommandCallEvidence> = BTreeMap::new();

    for path in &log_files {
        let content = std::fs::read_to_string(path)
            .map_err(|error| format!("read execution log {}: {error}", path.display()))?;
        for line in content.lines() {
            // Malformed unrelated history is ignored. Once a malformed line
            // visibly names this run/request, however, it is scoped evidence
            // and must not be treated as absence of a command.
            if scope.malformed_line_is_scoped(line, run_session_id)
                && serde_json::from_str::<Value>(line).is_err()
            {
                return Err(format!(
                    "malformed execution evidence for run {run_session_id}"
                ));
            }
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if !belongs_to_session(&value, run_session_id) {
                continue;
            }
            let record_type = value
                .get("type")
                .and_then(Value::as_str)
                .or_else(|| value.get("eventType").and_then(Value::as_str));
            if record_type != Some("toolExecuted") {
                continue;
            }
            let payload = value.get("payload").unwrap_or(&value);
            if payload.get("toolName").and_then(Value::as_str) != Some("run_command") {
                continue;
            }
            let event_request_id = payload
                .get("hostRequestId")
                .or_else(|| payload.get("requestId"))
                .and_then(Value::as_str);
            match (scope.request_id(), event_request_id) {
                (None, _) => {}
                (Some(expected), Some(actual)) if expected == actual => {}
                (Some(_), Some(_)) => continue,
                (Some(expected), None) => {
                    return Err(format!(
                        "run_command evidence for run {run_session_id} has no request identity for scoped request {expected}"
                    ));
                }
            }

            let tool_call_id = payload
                .get("toolCallId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    format!(
                        "run_command evidence for run {run_session_id} has no toolCallId"
                    )
                })?
                .to_string();
            let status = payload
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    format!(
                        "run_command {tool_call_id} for run {run_session_id} has no terminal status"
                    )
                })?
                .to_string();
            validate_command_status(&tool_call_id, &status)?;

            let call = calls.entry(tool_call_id.clone()).or_default();
            if let Some(raw_policy) = payload.get("commandEffectPolicy") {
                let policy = parse_command_effect_policy(raw_policy, &tool_call_id)?;
                if call
                    .policy
                    .is_some_and(|existing| existing != policy)
                {
                    return Err(format!(
                        "run_command {tool_call_id} has conflicting command effect policies"
                    ));
                }
                if call
                    .initial_status
                    .as_ref()
                    .is_some_and(|existing| existing != &status)
                {
                    return Err(format!(
                        "run_command {tool_call_id} has conflicting initial statuses"
                    ));
                }
                if policy.lifetime == CommandEffectLifetime::Foreground
                    && status == "running"
                {
                    return Err(format!(
                        "foreground run_command {tool_call_id} cannot be running"
                    ));
                }
                call.policy = Some(policy);
                call.initial_status = Some(status);
            } else {
                // The later background completion is intentionally sparse. It
                // inherits policy from the initial event, grouped by the exact
                // toolCallId, and is never interpreted as a fresh command.
                if payload.get("background").and_then(Value::as_bool) != Some(true)
                    || status == "running"
                {
                    return Err(format!(
                        "run_command {tool_call_id} is missing its command effect policy"
                    ));
                }
                if call
                    .policy
                    .is_some_and(|policy| policy.lifetime != CommandEffectLifetime::Background)
                {
                    return Err(format!(
                        "background terminal event conflicts with foreground policy for run_command {tool_call_id}"
                    ));
                }
                if call
                    .terminal_status
                    .as_ref()
                    .is_some_and(|existing| existing != &status)
                {
                    return Err(format!(
                        "run_command {tool_call_id} has conflicting background terminal statuses"
                    ));
                }
                call.terminal_status = Some(status);
            }
        }
    }

    let mut aggregate = CommandEffectAssessment::default();
    for (tool_call_id, call) in calls {
        let policy = call.policy.ok_or_else(|| {
            format!(
                "run_command {tool_call_id} has terminal evidence but no initial command effect policy"
            )
        })?;
        let initial_status = call.initial_status.as_deref().ok_or_else(|| {
            format!(
                "run_command {tool_call_id} has terminal evidence but no authoritative initial event"
            )
        })?;
        aggregate.absorb(assess_command_call(
            policy,
            initial_status,
            call.terminal_status.is_some(),
        ));
    }
    Ok(aggregate)
}

fn parse_command_effect_policy(
    value: &Value,
    tool_call_id: &str,
) -> Result<CommandEffectPolicy, String> {
    let schema_version = value
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            format!(
                "run_command {tool_call_id} has a malformed command effect policy schema"
            )
        })?;
    if schema_version > COMMAND_EFFECT_POLICY_SCHEMA_VERSION as u64 {
        return Err(format!(
            "run_command {tool_call_id} uses future command effect policy schema {schema_version}"
        ));
    }
    if schema_version != COMMAND_EFFECT_POLICY_SCHEMA_VERSION as u64 {
        return Err(format!(
            "run_command {tool_call_id} has unsupported command effect policy schema {schema_version}"
        ));
    }
    serde_json::from_value::<CommandEffectPolicy>(value.clone()).map_err(|error| {
        format!(
            "run_command {tool_call_id} has a malformed command effect policy: {error}"
        )
    })
}

fn validate_command_status(tool_call_id: &str, status: &str) -> Result<(), String> {
    if matches!(
        status,
        "running"
            | "success"
            | "failed"
            | "lost"
            | "timeout"
            | "cancelled"
            | "denied"
            | "blocked"
            | "not_executed"
            | "review"
            | "redirect"
            | "repairing"
    ) {
        Ok(())
    } else {
        Err(format!(
            "run_command {tool_call_id} has an unknown lifecycle status {status}"
        ))
    }
}

fn assess_command_call(
    policy: CommandEffectPolicy,
    initial_status: &str,
    has_background_terminal: bool,
) -> CommandEffectAssessment {
    if matches!(
        initial_status,
        "denied" | "blocked" | "not_executed" | "cancelled" | "review" | "redirect" | "repairing"
    ) {
        return CommandEffectAssessment::default();
    }
    let active_background = policy.lifetime == CommandEffectLifetime::Background
        && initial_status == "running"
        && !has_background_terminal;
    let unresolved = match policy.class {
        CommandEffectClass::ReadOnly => false,
        CommandEffectClass::UnknownOrConsequential => true,
        CommandEffectClass::BoundedCleanupContained => {
            policy.lifetime == CommandEffectLifetime::Background
                && initial_status == "running"
                && !has_background_terminal
        }
    };
    CommandEffectAssessment {
        unresolved,
        active_background,
    }
}

fn collect_request_tool_rows(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    request_id: &str,
    rows: &mut Vec<ToolCall>,
) {
    let requests = std::collections::HashSet::from([request_id.to_string()]);
    match tool_rows_for_session_requests(paths, run_session_id, &requests) {
        Ok(mut by_request) => rows.extend(by_request.remove(request_id).unwrap_or_default()),
        Err(error) => eprintln!("[run-evidence] tool timeline replay failed for {run_session_id}: {error}"),
    }
}

/// Reconstruct terminal tool calls in ONE pass over the append-only execution
/// logs. Chat session restoration uses this for all request IDs at once; doing
/// a separate full log scan for each message made restoring long chats slow.
/// Every row comes from a real toolExecuted record, not a guessed outcome.
pub(crate) fn tool_rows_for_session_requests(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_ids: &std::collections::HashSet<String>,
) -> Result<std::collections::HashMap<String, Vec<ToolCall>>, String> {
    tool_and_capture_rows_for_session_requests(paths, session_id, request_ids)
        .map(|(tools, _)| tools)
}

/// Single-pass replay of tool results and their separately recorded browser
/// images. Captures are keyed by the exact request AND assistant host; a
/// successful screenshot tool row alone is not proof of a delivered image.
pub(crate) fn tool_and_capture_rows_for_session_requests(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_ids: &std::collections::HashSet<String>,
) -> Result<(
    std::collections::HashMap<String, Vec<ToolCall>>,
    std::collections::HashMap<String, Vec<(String, crate::tool_timeline::ToolTimelineItem)>>,
), String> {
    use std::io::{BufRead, BufReader};
    if request_ids.is_empty() {
        return Ok(Default::default());
    }
    let mut log_files: Vec<std::path::PathBuf> = match std::fs::read_dir(&paths.logs) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                    .unwrap_or(false)
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(format!("list execution log files: {error}")),
    };
    log_files.sort();
    let mut by_tool_call: BTreeMap<(String, String), (ToolCall, String, u64)> = BTreeMap::new();
    let mut captures: std::collections::HashMap<String, Vec<(String, crate::tool_timeline::ToolTimelineItem)>> = Default::default();
    for path in &log_files {
        let file = std::fs::File::open(path)
            .map_err(|error| format!("open execution log {}: {error}", path.display()))?;
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|error| format!("read execution log {}: {error}", path.display()))?;
            // Keep unrelated log entries out of JSON decoding. A malformed
            // (e.g. crash-truncated) line cannot invent a missing tool call.
            if !line.contains(session_id) ||
                !(line.contains("toolExecuted") || line.contains("browserScreenshotCaptured")) { continue; }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if !belongs_to_session(&value, session_id) {
                continue;
            }
            // The production ExecutionEvent serialization puts the record type
            // in `type` and FLATTENS the payload onto the top-level object —
            // there is no nested payload object on disk. Read that shape
            // (with a defensive nested-payload fallback), or skip.
            let record_type = value
                .get("type")
                .and_then(Value::as_str)
                .or_else(|| value.get("eventType").and_then(Value::as_str));
            if record_type != Some("toolExecuted") && record_type != Some("browserScreenshotCaptured") {
                continue;
            }
            let payload = value.get("payload").unwrap_or(&value);
            let payload_request = payload
                .get("hostRequestId")
                .or_else(|| payload.get("requestId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !request_ids.contains(payload_request) {
                continue;
            }
            if record_type == Some("browserScreenshotCaptured") {
                let Some(host_id) = payload.get("hostMessageId").and_then(Value::as_str) else { continue };
                let Some(asset_id) = payload.get("assetId").and_then(Value::as_str) else { continue };
                let Some(sha256) = payload.get("sha256").and_then(Value::as_str) else { continue };
                if asset_id.is_empty() || sha256.is_empty() { continue; }
                let item = crate::tool_timeline::ToolTimelineItem::BrowserCapture {
                    id: format!("browser-capture:{asset_id}"),
                    session_id: session_id.to_string(), asset_id: asset_id.to_string(),
                    sha256: sha256.to_string(),
                    width: payload.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
                    height: payload.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
                    captured_at: payload.get("timestamp").and_then(Value::as_str).unwrap_or("").to_string(),
                    tool_name: payload.get("toolName").and_then(Value::as_str).map(str::to_string),
                    url: payload.get("url").and_then(Value::as_str).map(str::to_string),
                };
                captures.entry(payload_request.to_string()).or_default().push((host_id.to_string(), item));
                continue;
            }
            let Some(tool_call_id) = payload.get("toolCallId").and_then(Value::as_str) else {
                continue;
            };
            let status = match payload.get("status").and_then(Value::as_str) {
                Some("success") => ToolCallStatus::Success,
                Some("failed") => ToolCallStatus::Failed,
                Some("lost") => ToolCallStatus::Lost,
                Some("denied") => ToolCallStatus::Denied,
                Some("cancelled") => ToolCallStatus::Cancelled,
                Some("running") => ToolCallStatus::Running,
                Some("blocked") => ToolCallStatus::Blocked,
                Some("review") => ToolCallStatus::Review,
                Some("redirect") => ToolCallStatus::Redirect,
                Some("repaired") => ToolCallStatus::Repaired,
                Some("repairing") => ToolCallStatus::Repairing,
                Some("pending") => ToolCallStatus::Pending,
                _ => continue, // Never turn an unknown status into a success.
            };
            let target = serde_json::from_value::<ToolTargetView>(
                payload.get("targetView").cloned().unwrap_or(json!({})),
            )
            .unwrap_or_else(|_| ToolTargetView {
                summary: "tool call".to_string(),
                ..Default::default()
            });
            let output = payload
                .get("outputView")
                .cloned()
                .and_then(|view| serde_json::from_value::<crate::tool_timeline::ToolOutputView>(view).ok());
            let semantics = payload
                .get("semanticsView")
                .cloned()
                .and_then(|view| serde_json::from_value::<ToolSemanticsView>(view).ok());
            let updated_at = value.get("timestamp").and_then(Value::as_str).map(str::to_string);
            let sort_key = updated_at.clone().unwrap_or_default();
            let sequence = value.get("seq").and_then(Value::as_u64).unwrap_or_default();
            let row = ToolCall {
                tool_call_id: tool_call_id.to_string(),
                tool_name: payload
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string(),
                status,
                target,
                correlation: ToolCorrelation {
                    tool_call_id: tool_call_id.to_string(),
                    request_id: Some(payload_request.to_string()),
                    host_message_id: payload
                        .get("hostMessageId")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
                runtime: None,
                output,
                semantics,
                error: None,
                permission: None,
                started_at: None,
                updated_at,
                detail_pruned: None,
            };
            by_tool_call
                .entry((payload_request.to_string(), tool_call_id.to_string()))
                .and_modify(|(existing, existing_key, existing_seq)| {
                    if (sort_key.as_str(), sequence) >= (existing_key.as_str(), *existing_seq) {
                        *existing = row.clone();
                        *existing_key = sort_key.clone();
                        *existing_seq = sequence;
                    }
                })
                .or_insert((row, sort_key, sequence));
        }
    }
    let mut grouped: std::collections::HashMap<String, Vec<(ToolCall, String, u64)>> = Default::default();
    for ((request_id, _), row) in by_tool_call {
        grouped.entry(request_id).or_default().push(row);
    }
    let tools = grouped.into_iter().map(|(request_id, mut rows)| {
        rows.sort_by(|left, right| (left.1.as_str(), left.2, left.0.tool_call_id.as_str())
            .cmp(&(right.1.as_str(), right.2, right.0.tool_call_id.as_str())));
        (request_id, rows.into_iter().map(|(row, _, _)| row).collect())
    }).collect();
    Ok((tools, captures))
}

pub(crate) fn status_publishes_evidence(status: RunStatus) -> bool {
    match status {
        RunStatus::ReadyForReview
        | RunStatus::Failed
        | RunStatus::WaitingForParent
        | RunStatus::TakenOver
        | RunStatus::Stopped => true,
        RunStatus::Working | RunStatus::Correcting | RunStatus::WaitingCapacity | RunStatus::Completed => false,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;

    fn paths_with_logs(label: &str) -> CodeDwellerPaths {
        let root = tempfile::tempdir().unwrap().keep();
        let paths = CodeDwellerPaths::from_roots(
            root.join("data"),
            label.to_string(),
            root.join("source"),
        );
        std::fs::create_dir_all(&paths.logs).unwrap();
        paths
    }

    fn run_fixture(paths: &CodeDwellerPaths, parent: &str) -> (AgentRun, String) {
        crate::sessions::ensure_session(paths, parent, "Parent").unwrap();
        let run = crate::sessions::create_legacy_run_session_fixture(paths, parent, "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        crate::sessions::mark_run_working(paths, &run_session_id, "req-a1", "answer-1").unwrap();
        let run = crate::sessions::read_agent_run(paths, &run_session_id)
            .unwrap()
            .unwrap();
        (run, run_session_id)
    }

    /// Build the REAL production terminal lifecycle event for a tool call —
    /// the same `ExecutionEvent` type `build_tool_executed_event` constructs
    /// and `emit_execution_event` serializes. This is the production shape:
    /// `ExecutionEvent` serializes the enum as `"type"` and FLATTENS the
    /// payload, so the on-disk line has no nested payload object.
    fn tool_executed_event(
        run_session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        path: &str,
        diff_body: Option<&str>,
        truncated: bool,
    ) -> crate::execution_stream::ExecutionEvent {
        let mut semantics = json!({
            "kind": "fileEdit",
            "path": path,
            "op": "modified",
            "added": 3,
            "removed": 1,
            "truncated": truncated,
        });
        if let Some(diff_body) = diff_body {
            semantics["diff"] = json!(diff_body);
        }
        crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": tool_call_id,
                "toolName": "edit_file",
                "ok": true,
                "status": "success",
                "requestId": request_id,
                "hostMessageId": "answer-1",
                // The run registry stamps this at top level for in-flight
                // requests; background emitters carry it in the payload. Either
                // way the final log line has a top-level sessionId.
                "sessionId": run_session_id,
                "timestamp": "2026-08-28T00:00:00Z",
                "targetView": { "summary": format!("Edit {path}"), "path": path },
                "outputView": { "text": "ok" },
                "semanticsView": semantics,
            }),
        }
    }

    /// Serialize the event the way `emit_execution_event` does — the same
    /// serde serializer that produces the durable execution log line — and
    /// append it through the same disk writer.
    fn append_execution_event(
        paths: &CodeDwellerPaths,
        event: &crate::execution_stream::ExecutionEvent,
    ) {
        let value = serde_json::to_value(event).expect("real ExecutionEvent serializes");
        crate::execution_stream::append_daily_log_line(paths, &value)
            .expect("execution log append");
    }

    fn command_effect_event(
        run_session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        class: CommandEffectClass,
        lifetime: CommandEffectLifetime,
        status: &str,
    ) -> crate::execution_stream::ExecutionEvent {
        let running = status == "running";
        crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": tool_call_id,
                "toolName": "run_command",
                "sessionId": run_session_id,
                "requestId": request_id,
                "hostMessageId": "answer-effect",
                "ok": status == "success" || running,
                "status": status,
                "background": lifetime == CommandEffectLifetime::Background,
                "commandEffectPolicy": CommandEffectPolicy::new(class, lifetime),
                "commandPreview": "cargo test",
                "output": "successful transport is not effect evidence",
                "outputView": { "text": "ok" },
                "timestamp": "2026-09-25T00:00:00Z",
            }),
        }
    }

    fn background_terminal_event(
        run_session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        status: &str,
    ) -> crate::execution_stream::ExecutionEvent {
        crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": tool_call_id,
                "toolName": "run_command",
                "sessionId": run_session_id,
                "requestId": request_id,
                "hostMessageId": "answer-effect",
                "ok": status == "success",
                "status": status,
                "background": true,
                "output": { "status": status },
                "timestamp": "2026-09-25T00:00:01Z",
            }),
        }
    }

    /// The run's log line, read back from the daily execution log file.
    fn logged_execution_lines(paths: &CodeDwellerPaths) -> Vec<Value> {
        std::fs::read_dir(&paths.logs)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                    .unwrap_or(false)
            })
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|content| {
                content
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn tool_evidence_recorded_line(
        run_session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        path: &str,
        diff_body: &str,
    ) -> Value {
        json!({
            "type": "toolEvidenceRecorded",
            "schemaVersion": 1,
            "durable": true,
            "toolCallId": tool_call_id,
            "toolName": "write_file",
            "recordedAt": "2026-08-28T00:00:05Z",
            "provenance": { "sourceKind": "toolOutput", "sessionId": run_session_id, "requestId": request_id },
            "viewHistory": [],
            "result": {
                "toolCallId": tool_call_id,
                "toolName": "write_file",
                "sessionId": run_session_id,
                "semanticsView": {
                    "kind": "fileEdit",
                    "path": path,
                    "op": "created",
                    "added": 5,
                    "removed": 0,
                    "diff": diff_body,
                    "truncated": false,
                },
            },
        })
    }

    const SMALL_DIFF: &str = "@@ -1 +1,3 @@\n fn main() {}\n+let x = 1;\n+let y = 2;\n+let z = 3;\n";
    const RECORDED_DIFF: &str = "@@ -0,0 +1,5 @@\n+one\n+two\n+three\n+four\n+five\n";

    #[test]
    fn command_effect_assessment_covers_terminal_background_and_not_executed_matrix() {
        let foreground = paths_with_logs("command-effect-foreground");
        for (index, status) in ["success", "failed", "timeout"].into_iter().enumerate() {
            append_execution_event(
                &foreground,
                &command_effect_event(
                    "run-foreground",
                    "req-foreground",
                    &format!("bounded-{index}"),
                    CommandEffectClass::BoundedCleanupContained,
                    CommandEffectLifetime::Foreground,
                    status,
                ),
            );
        }
        append_execution_event(
            &foreground,
            &command_effect_event(
                "run-foreground",
                "req-foreground",
                "read-only",
                CommandEffectClass::ReadOnly,
                CommandEffectLifetime::Foreground,
                "success",
            ),
        );
        append_execution_event(
            &foreground,
            &command_effect_event(
                "run-foreground",
                "req-foreground",
                "read-only-background",
                CommandEffectClass::ReadOnly,
                CommandEffectLifetime::Background,
                "running",
            ),
        );
        assert_eq!(
            assess_run_command_effects(&foreground, "run-foreground").unwrap(),
            CommandEffectAssessment {
                unresolved: false,
                active_background: true,
            }
        );

        let unknown_success = paths_with_logs("command-effect-unknown-success");
        append_execution_event(
            &unknown_success,
            &command_effect_event(
                "run-unknown",
                "req-unknown",
                "unknown-success",
                CommandEffectClass::UnknownOrConsequential,
                CommandEffectLifetime::Foreground,
                "success",
            ),
        );
        assert_eq!(
            assess_run_command_effects(&unknown_success, "run-unknown").unwrap(),
            CommandEffectAssessment {
                unresolved: true,
                active_background: false,
            }
        );

        let unknown_failure = paths_with_logs("command-effect-unknown-failure");
        append_execution_event(
            &unknown_failure,
            &command_effect_event(
                "run-unknown",
                "req-unknown",
                "unknown-failure",
                CommandEffectClass::UnknownOrConsequential,
                CommandEffectLifetime::Foreground,
                "failed",
            ),
        );
        assert!(
            assess_run_command_effects(&unknown_failure, "run-unknown")
                .unwrap()
                .unresolved
        );

        let not_executed = paths_with_logs("command-effect-not-executed");
        for status in ["denied", "blocked", "not_executed"] {
            append_execution_event(
                &not_executed,
                &command_effect_event(
                    "run-denied",
                    "req-denied",
                    &format!("unknown-{status}"),
                    CommandEffectClass::UnknownOrConsequential,
                    CommandEffectLifetime::Foreground,
                    status,
                ),
            );
        }
        assert_eq!(
            assess_run_command_effects(&not_executed, "run-denied").unwrap(),
            CommandEffectAssessment::default()
        );
    }

    #[test]
    fn lost_background_task_is_terminal_evidence_without_claiming_failure() {
        let paths = paths_with_logs("command-effect-lost");
        append_execution_event(&paths, &command_effect_event(
            "run-lost", "req-lost", "job-lost", CommandEffectClass::ReadOnly,
            CommandEffectLifetime::Background, "running",
        ));
        append_execution_event(&paths, &background_terminal_event("run-lost", "req-lost", "job-lost", "lost"));
        assert_eq!(assess_run_command_effects(&paths, "run-lost").unwrap(), CommandEffectAssessment::default());
    }

    #[test]
    fn bounded_background_running_uses_initial_policy_until_same_call_terminal() {
        let paths = paths_with_logs("command-effect-background");
        append_execution_event(
            &paths,
            &command_effect_event(
                "run-background",
                "req-background",
                "background-1",
                CommandEffectClass::BoundedCleanupContained,
                CommandEffectLifetime::Background,
                "running",
            ),
        );
        assert_eq!(
            assess_run_command_effects(&paths, "run-background").unwrap(),
            CommandEffectAssessment {
                unresolved: true,
                active_background: true,
            }
        );

        append_execution_event(
            &paths,
            &background_terminal_event(
                "run-background",
                "req-background",
                "background-1",
                "failed",
            ),
        );
        assert_eq!(
            assess_run_command_effects(&paths, "run-background").unwrap(),
            CommandEffectAssessment::default(),
            "the terminal event inherits policy from the same toolCallId"
        );

        append_execution_event(
            &paths,
            &command_effect_event(
                "run-background",
                "req-background",
                "unknown-background",
                CommandEffectClass::UnknownOrConsequential,
                CommandEffectLifetime::Background,
                "running",
            ),
        );
        assert_eq!(
            assess_run_command_effects(&paths, "run-background").unwrap(),
            CommandEffectAssessment {
                unresolved: true,
                active_background: true,
            },
            "an unknown running background process is both fallout and still active"
        );
    }

    #[test]
    fn indexed_command_effect_state_serves_run_and_request_without_log_scan() {
        let paths = paths_with_logs("command-effect-index");
        let run_id = "sess-command-effect-index";
        initialize_run_command_effect_state(&paths, run_id).unwrap();

        let initial = serde_json::to_value(command_effect_event(
            run_id,
            "req-index",
            "background-index",
            CommandEffectClass::BoundedCleanupContained,
            CommandEffectLifetime::Background,
            "running",
        ))
        .unwrap();
        assert!(record_command_effect_event(&paths, &initial).unwrap());

        std::fs::remove_dir_all(&paths.logs).unwrap();
        let expected_active = CommandEffectAssessment {
            unresolved: true,
            active_background: true,
        };
        assert_eq!(
            cached_run_command_effects(&paths, run_id).unwrap(),
            Some(expected_active)
        );
        assert_eq!(assess_run_command_effects(&paths, run_id).unwrap(), expected_active);
        assert_eq!(
            assess_request_command_effects(&paths, run_id, "req-index").unwrap(),
            expected_active
        );

        let terminal = serde_json::to_value(background_terminal_event(
            run_id,
            "req-index",
            "background-index",
            "success",
        ))
        .unwrap();
        assert!(record_command_effect_event(&paths, &terminal).unwrap());
        assert_eq!(
            assess_run_command_effects(&paths, run_id).unwrap(),
            CommandEffectAssessment::default()
        );

        let unknown = serde_json::to_value(command_effect_event(
            run_id,
            "req-unknown",
            "unknown-index",
            CommandEffectClass::UnknownOrConsequential,
            CommandEffectLifetime::Foreground,
            "failed",
        ))
        .unwrap();
        assert!(record_command_effect_event(&paths, &unknown).unwrap());
        assert_eq!(
            assess_run_command_effects(&paths, run_id).unwrap(),
            CommandEffectAssessment {
                unresolved: true,
                active_background: false,
            }
        );
        assert!(
            assess_request_command_effects(&paths, run_id, "req-unknown")
                .unwrap()
                .unresolved
        );
    }

    #[test]
    fn indexed_command_effect_state_handles_terminal_before_initial_event() {
        let paths = paths_with_logs("command-effect-index-race");
        let run_id = "sess-command-effect-race";
        initialize_run_command_effect_state(&paths, run_id).unwrap();

        let terminal = serde_json::to_value(background_terminal_event(
            run_id,
            "req-race",
            "background-race",
            "success",
        ))
        .unwrap();
        assert!(record_command_effect_event(&paths, &terminal).unwrap());

        let initial = serde_json::to_value(command_effect_event(
            run_id,
            "req-race",
            "background-race",
            CommandEffectClass::BoundedCleanupContained,
            CommandEffectLifetime::Background,
            "running",
        ))
        .unwrap();
        assert!(record_command_effect_event(&paths, &initial).unwrap());

        assert_eq!(
            assess_run_command_effects(&paths, run_id).unwrap(),
            CommandEffectAssessment::default()
        );
        assert_eq!(
            assess_request_command_effects(&paths, run_id, "req-race").unwrap(),
            CommandEffectAssessment::default()
        );
    }

    #[test]
    fn request_assessment_is_isolated_and_run_assessment_aggregates_worst_case() {
        let paths = paths_with_logs("command-effect-request-isolation");
        append_execution_event(
            &paths,
            &command_effect_event(
                "run-shared",
                "req-a",
                "call-a",
                CommandEffectClass::UnknownOrConsequential,
                CommandEffectLifetime::Foreground,
                "failed",
            ),
        );
        append_execution_event(
            &paths,
            &command_effect_event(
                "run-shared",
                "req-b",
                "call-b",
                CommandEffectClass::ReadOnly,
                CommandEffectLifetime::Foreground,
                "success",
            ),
        );
        assert!(
            assess_request_command_effects(&paths, "run-shared", "req-a")
                .unwrap()
                .unresolved
        );
        assert_eq!(
            assess_request_command_effects(&paths, "run-shared", "req-b").unwrap(),
            CommandEffectAssessment::default()
        );
        assert!(
            assess_run_command_effects(&paths, "run-shared")
                .unwrap()
                .unresolved,
            "run scope must aggregate the worst request outcome"
        );
    }

    #[test]
    fn command_effect_assessment_fails_closed_on_missing_malformed_future_and_conflicting_policy() {
        let missing = paths_with_logs("command-effect-missing");
        let missing_event = crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": "missing-policy",
                "toolName": "run_command",
                "sessionId": "run-missing",
                "requestId": "req-missing",
                "status": "success",
                "commandPreview": "cargo test",
                "output": "ok"
            }),
        };
        append_execution_event(&missing, &missing_event);
        assert!(assess_run_command_effects(&missing, "run-missing").is_err());

        let malformed = paths_with_logs("command-effect-malformed");
        let malformed_event = crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": "malformed-policy",
                "toolName": "run_command",
                "sessionId": "run-malformed",
                "requestId": "req-malformed",
                "status": "success",
                "commandEffectPolicy": {
                    "schemaVersion": 1,
                    "class": "probably_safe",
                    "lifetime": "foreground"
                }
            }),
        };
        append_execution_event(&malformed, &malformed_event);
        assert!(assess_run_command_effects(&malformed, "run-malformed").is_err());

        let future = paths_with_logs("command-effect-future");
        let future_event = crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": "future-policy",
                "toolName": "run_command",
                "sessionId": "run-future",
                "requestId": "req-future",
                "status": "success",
                "commandEffectPolicy": {
                    "schemaVersion": 2,
                    "class": "read_only",
                    "lifetime": "foreground"
                }
            }),
        };
        append_execution_event(&future, &future_event);
        let error = assess_run_command_effects(&future, "run-future").unwrap_err();
        assert!(error.contains("future command effect policy schema"), "{error}");

        let conflicting = paths_with_logs("command-effect-conflicting");
        append_execution_event(
            &conflicting,
            &command_effect_event(
                "run-conflict",
                "req-conflict",
                "conflicting-policy",
                CommandEffectClass::ReadOnly,
                CommandEffectLifetime::Foreground,
                "success",
            ),
        );
        append_execution_event(
            &conflicting,
            &command_effect_event(
                "run-conflict",
                "req-conflict",
                "conflicting-policy",
                CommandEffectClass::UnknownOrConsequential,
                CommandEffectLifetime::Foreground,
                "success",
            ),
        );
        assert!(assess_run_command_effects(&conflicting, "run-conflict").is_err());
    }

    #[test]
    fn scoped_corrupt_or_unreadable_execution_evidence_fails_closed() {
        let corrupt = paths_with_logs("command-effect-corrupt");
        crate::execution_stream::append_daily_log_line(
            &corrupt,
            &json!({
                "type": "toolExecuted",
                "sessionId": "run-corrupt",
                "requestId": "req-corrupt",
                "toolName": "run_command",
                "toolCallId": "corrupt"
            }),
        )
        .unwrap();
        let log_path = std::fs::read_dir(&corrupt.logs)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("execution-") && name.ends_with(".log"))
            })
            .unwrap();
        let content = std::fs::read_to_string(&log_path).unwrap();
        std::fs::write(&log_path, format!("{content}{{not-json\n")).unwrap();
        assert!(assess_request_command_effects(&corrupt, "run-corrupt", "req-corrupt").is_err());

        let unreadable = paths_with_logs("command-effect-unreadable");
        std::fs::create_dir(unreadable.logs.join("execution-unreadable.log")).unwrap();
        assert!(assess_run_command_effects(&unreadable, "run-unreadable").is_err());
    }

    #[test]
    fn projection_is_per_run_and_respects_inline_caps() {
        let paths = paths_with_logs("evidence-projection");
        let parent = "sess-ev-parent";
        let (run_a, run_a_id) = run_fixture(&paths, parent);
        let (_run_b, run_b_id) = run_fixture(&paths, "sess-ev-parent-b");

        let huge_diff = format!("+{}\n", "x".repeat(MAX_INLINE_DIFF_CHARS + 1_000));
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-small", "src/main.rs", Some(SMALL_DIFF), false),
        );
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-huge", "src/big.rs", Some(&huge_diff), false),
        );
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-trunc", "src/partial.rs", Some("+partial"), true),
        );
        // A file-edit record with NO diff body (e.g. content withheld by the
        // executor): never inline-eligible either.
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-nodiff", "src/nodiff.rs", None, false),
        );
        // Sibling worker B edits the SAME path with its own diff.
        append_execution_event(
            &paths,
            &tool_executed_event(
                &run_b_id,
                "req-b1",
                "t-sibling",
                "src/main.rs",
                Some("+sibling edit\n"),
                false,
            ),
        );

        let projection = project_run_evidence(&paths, &run_a, &run_a_id);
        let batched = file_edit_evidence_for_runs(
            &paths, &HashSet::from([run_a_id.clone(), run_b_id.clone()]),
        ).unwrap();
        assert_eq!(
            batched.get(&run_a_id), Some(&projection.files),
            "a batched boot scan must preserve the per-run diff provenance and order"
        );
        let sibling = batched.get(&run_b_id).expect("sibling evidence retained");
        assert_eq!(sibling.len(), 1);
        assert_eq!(sibling[0].tool_call_id, "t-sibling");
        assert!(file_edit_evidence_for_runs(&paths, &HashSet::new()).unwrap().is_empty());

        // Per-run provenance: the sibling's tool call never appears.
        assert!(projection
            .files
            .iter()
            .all(|file| file.tool_call_id != "t-sibling"));
        // All four of A's edits are present, exactly (including the
        // diff-less and truncated fixtures).
        assert_eq!(projection.files.len(), 4);

        // Deterministic inline selection: the small diff is inline; the huge
        // diff and the truncated diff are referred, never cut mid-hunk.
        assert_eq!(projection.inline_tool_call_ids, vec!["t-small".to_string()]);
        let omitted: Vec<&OmittedFile> = projection
            .omitted
            .iter()
            .filter(|file| file.tool_call_id != "t-sibling")
            .collect();
        assert_eq!(omitted.len(), 3);
        assert!(omitted.iter().any(|file| file.tool_call_id == "t-huge"));
        assert!(omitted.iter().any(|file| file.tool_call_id == "t-trunc"));
        assert!(omitted.iter().any(|file| file.tool_call_id == "t-nodiff"));

        // E3: the bounded text carries the small exact diff + references.
        let text = bounded_evidence_text(&projection);
        assert!(text.contains(SMALL_DIFF));
        assert!(!text.contains(&huge_diff), "oversized diff must not go inline");
        assert!(text.contains("evidenceRef: toolCallId"));
        assert!(text.contains("t-huge"));

        // E3 eligibility closure: a truncated edit and a diff-less edit are
        // never inlined. Neither appears as an inline diff section...
        assert!(!text.contains("Exact diff for src/partial.rs"), "{text}");
        assert!(!text.contains("Exact diff for src/nodiff.rs"), "{text}");
        // ...their summaries are evidence references...
        assert!(text.contains("evidenceRef: toolCallId t-trunc"), "{text}");
        assert!(
            text.contains(
                "- src/nodiff.rs (+3 -1, modified) - evidenceRef: toolCallId t-nodiff"
            ),
            "{text}"
        );
        // ...and the only "inlined below" label belongs to the eligible file.
        assert_eq!(
            text.matches("exact diff inlined below").count(),
            1,
            "exactly one eligible file may claim the inline label: {text}"
        );
        assert!(text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS);

    }

    /// The evidence reference resolves back to the EXACT durable record via the
    /// existing retrieval path (`read_tool_output`'s lookup).
    #[test]
    fn evidence_reference_resolves_to_the_exact_record() {
        let paths = paths_with_logs("evidence-reference");
        let parent = "sess-ev-ref-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);

        let recorded = tool_evidence_recorded_line(
            &run_session_id,
            "req-a1",
            "t-recorded",
            "src/generated.rs",
            RECORDED_DIFF,
        );
        crate::execution_stream::append_daily_log_line(&paths, &recorded).unwrap();

        // Both reader shapes agree on this record.
        let edits = file_edit_evidence_for_run(&paths, &run_session_id).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].path, "src/generated.rs");
        assert_eq!(edits[0].diff.as_deref(), Some(RECORDED_DIFF));

        let lookup = crate::execution_stream::lookup_tool_call_evidence(&paths, "t-recorded")
            .expect("the reference resolves");
        match lookup {
            crate::execution_stream::ToolCallLookup::Found(record) => {
                assert_eq!(record["toolCallId"], "t-recorded");
                assert_eq!(
                    record["result"]["semanticsView"]["diff"],
                    Value::String(RECORDED_DIFF.to_string())
                );
            }
            other => panic!("expected exact evidence, got {other:?}"),
        }
    }

    /// THE regression for the worker-timeline reload failure: a REAL
    /// ExecutionEvent, serialized through the same serializer and log writer
    /// used for execution logs, must rebuild the worker's tool timeline via
    /// timeline_for_request — and that timeline must survive the persistence
    /// boundary so the restored worker message still carries its tool
    /// group/diff data.
    #[test]
    fn real_execution_log_lines_rebuild_and_roundtrip_the_worker_timeline() {
        let paths = paths_with_logs("e2-timeline");
        let parent = "sess-e2-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);
        append_execution_event(
            &paths,
            &tool_executed_event(&run_session_id, "req-a1", "t-small", "src/main.rs", Some(SMALL_DIFF), false),
        );

        // The on-disk line is the production shape: `"type": "toolExecuted"`
        // at the top level with the payload FLATTENED — no eventType key, no
        // nested payload object. The reconstruction must read THIS shape.
        let lines = logged_execution_lines(&paths);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["type"], "toolExecuted");
        assert!(lines[0].get("eventType").is_none(), "production events serialize the enum as `type`");
        assert!(lines[0].get("payload").is_none(), "ExecutionEvent flattens the payload to the top level");
        assert_eq!(lines[0]["toolCallId"], "t-small");
        assert!(lines[0]["semanticsView"].is_object());

        let timeline = timeline_for_request(&paths, &run_session_id, "req-a1", "answer-1")
            .expect("the request's events build a timeline");
        assert_eq!(timeline.items.len(), 1);
        let crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } = &timeline.items[0]
        else {
            panic!("expected a tool group");
        };
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool_call_id, "t-small");
        assert_eq!(tools[0].tool_name, "edit_file");
        assert_eq!(tools[0].status, ToolCallStatus::Success);
        match &tools[0].semantics {
            Some(ToolSemanticsView::FileEdit(edit)) => {
                assert_eq!(edit.path, "src/main.rs");
                assert_eq!(edit.diff.as_deref(), Some(SMALL_DIFF));
            }
            other => panic!("expected fileEdit semantics, got {other:?}"),
        }

        // Persisted on the message (complete_run_turn stores exactly this
        // value), the timeline must load back through the typed persistence
        // boundary with the tool group and its diff intact.
        let stored = serde_json::to_value(&timeline).unwrap();
        let restored = crate::tool_timeline::timeline_from_json(&stored)
            .expect("the rebuilt timeline survives the persistence boundary");
        assert_eq!(restored, timeline);
        let crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } = &restored.items[0]
        else {
            panic!("expected a tool group after reload");
        };
        match &tools[0].semantics {
            Some(ToolSemanticsView::FileEdit(edit)) => {
                assert_eq!(edit.diff.as_deref(), Some(SMALL_DIFF));
            }
            other => panic!("the restored worker message lost its diff data: {other:?}"),
        }
    }

    /// E3 closure (RED): a many-file run whose summary lines ALONE exceed the
    /// global cap must stay bounded - a bounded summary prefix plus an
    /// aggregate evidence-index reference (enumerable via the existing
    /// read_agent + read_tool_output path), not an ever-growing list.
    #[test]
    fn many_file_summary_alone_stays_under_the_global_cap() {
        let paths = paths_with_logs("e3-many-files");
        let parent = "sess-e3-many-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);
        for index in 0..200 {
            append_execution_event(
                &paths,
                &tool_executed_event(
                    &run_session_id,
                    "req-a1",
                    &format!("t-{index:03}"),
                    &format!("src/module-{index:03}/lib.rs"),
                    Some(SMALL_DIFF),
                    false,
                ),
            );
        }
        let (run, _) = run_fixture(&paths, "sess-e3-many-parent-second");
        let projection = project_run_evidence(&paths, &run, &run_session_id);
        let text = bounded_evidence_text(&projection);

        assert!(
            text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS,
            "summary lines alone exceeded the global cap: {} chars",
            text.chars().count()
        );

        // Deterministic.
        assert_eq!(text, bounded_evidence_text(&projection));
        // The first file is individually listed; the overflow is aggregated.
        assert!(text.contains("src/module-000/lib.rs"), "{text}");
        assert!(text.contains("more edited files"), "{text}");
        // The aggregate names the existing enumeration path.
        assert!(text.contains("read_agent"), "{text}");
        assert!(text.contains("read_tool_output"), "{text}");
    }

    /// E3 closure (RED): inline diff sections plus summaries crossing the
    /// global cap degrade deterministically to references - whole diffs only,
    /// hard ceiling respected.
    #[test]
    fn inline_diffs_plus_summaries_crossing_the_cap_degrade_to_references() {
        let paths = paths_with_logs("e3-crossing-cap");
        let parent = "sess-e3-cross-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);
        let medium_diff = format!("+{}
", "d".repeat(1_200));
        for index in 0..150 {
            append_execution_event(
                &paths,
                &tool_executed_event(
                    &run_session_id,
                    "req-a1",
                    &format!("t-{index:03}"),
                    &format!("src/area-{index:03}/mod.rs"),
                    Some(&medium_diff),
                    false,
                ),
            );
        }
        let (run, _) = run_fixture(&paths, "sess-e3-cross-parent-second");
        let projection = project_run_evidence(&paths, &run, &run_session_id);
        let text = bounded_evidence_text(&projection);

        assert!(
            text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS,
            "crossing text exceeded the global cap: {} chars",
            text.chars().count()
        );
        // Whole diffs only: every inlined section carries its complete body.
        let sections = text.matches("Exact diff for ").count();
        for section in text.split("Exact diff for ").skip(1) {
            let body = section.split("
Exact diff for ").next().unwrap_or(section);
            assert!(
                body.contains(&medium_diff),
                "an inlined diff section must be whole, never cut mid-hunk"
            );
        }
        assert!(sections <= MAX_INLINE_FILES);
        // Overflow is deterministic and recoverable through references.
        assert_eq!(text, bounded_evidence_text(&projection));
        assert!(text.contains("evidenceRef") || text.contains("more edited files"));
        assert!(text.contains("read_tool_output"));
    }

    /// E3 model-history guard: whatever carries evidence into model-facing
    /// history carries the bounded text - never the exact oversized diff
    /// bodies that belong to the UI artifact.
    ///
    /// Evidence is no longer published as its own assistant turn; this pins
    /// the size contract that made that separation necessary in the first
    /// place, using the same bounded text the run report now appends.
    #[test]
    fn parent_model_history_receives_the_bounded_projection_only() {
        let paths = paths_with_logs("evidence-model-guard");
        let parent = "sess-ev-model-parent";
        let (run, run_session_id) = run_fixture(&paths, parent);
        let huge_diff = format!("+{}\n", "secret-body".repeat(600));
        append_execution_event(
            &paths,
            &tool_executed_event(&run_session_id, "req-a1", "t-huge", "src/big.rs", Some(&huge_diff), false),
        );

        let projection = project_run_evidence(&paths, &run, &run_session_id);
        let message = crate::sessions::PersistedMessage::workflow_assistant(
            format!("run-evidence:{run_session_id}:0"),
            bounded_evidence_text(&projection),
            0,
            Some(evidence_artifact(&projection)),
        );
        crate::sessions::append_owned_assistant_message(&paths, "sess-ev-model-parent", message)
            .unwrap();

        let model_messages = crate::sessions::session_model_messages(&paths, "sess-ev-model-parent").unwrap();
        assert!(model_messages
            .iter()
            .any(|message| message["content"]
                .as_str()
                .is_some_and(|content| content.contains("src/big.rs"))));
        assert!(model_messages.iter().all(|message| {
            !message["content"]
                .as_str()
                .is_some_and(|content| content.contains(&huge_diff))
        }));
    }
}
