//! PLAN-GATE-001 mode-aware plan/artifact workflow primitives.
//!
//! In CAVEMAN mode with permissions in "ask" the tool loop pauses after the
//! model writes an implementation plan and waits for the user to accept or
//! reject it from the Artifacts tab. This module owns that await/resume
//! primitive (a structural sibling of `tool_permission_gate`, deliberately NOT
//! routed through the permission prompt), the plan-phase instruction builders,
//! the `## Tasks` checklist parser, and plan/summary artifact persistence.
//!
//! Free of `AppHandle`/Tauri coupling except for the `plan_respond` command at
//! the bottom, so the registry and parsers are unit-testable on their own.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::paths::CodeDwellerPaths;

/// How long an unanswered plan-acceptance prompt stays open before the run
/// finalizes. Plans deserve reading time: 30 minutes.
pub const PLAN_DECISION_TIMEOUT_SECS: u64 = 1800;

/// Maximum number of rejected-plan revisions before the run finalizes with the
/// last plan as its answer.
pub const PLAN_REVISION_LIMIT: u32 = 3;

/// Terminal state of a pending plan-acceptance request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDecision {
    Accepted,
    Rejected { note: Option<String> },
    Cancelled,
    Timeout,
}

/// Metadata for a pending plan decision; resume keys on `plan_id`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PendingPlanDecisionMeta {
    pub plan_id: String,
    pub session_id: Option<String>,
    /// Inference request id (generation) this plan belongs to. Used to resolve
    /// the waiter when the generation is cancelled/stopped.
    pub request_id: Option<String>,
    pub revision: u32,
    pub created_at: String,
}

struct PendingEntry {
    meta: PendingPlanDecisionMeta,
    responder: oneshot::Sender<PlanDecision>,
}

/// Outcome of responding to a plan-acceptance request from the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRespondOutcome {
    Resolved(PlanDecision),
    Unknown,
    AlreadyResolved,
}

/// Registry of pending plan-acceptance requests awaiting a user decision.
#[derive(Default)]
pub struct PendingPlanDecisions {
    inner: Mutex<HashMap<String, PendingEntry>>,
}

impl PendingPlanDecisions {
    /// Register a pending plan decision and return the receiver the paused
    /// tool loop awaits. Keyed by `meta.plan_id`.
    pub fn register(&self, meta: PendingPlanDecisionMeta) -> oneshot::Receiver<PlanDecision> {
        let (responder, receiver) = oneshot::channel();
        let mut inner = self.inner.lock().unwrap();
        inner.insert(meta.plan_id.clone(), PendingEntry { meta, responder });
        receiver
    }

    /// Resolve a pending plan decision. Returns whether a waiter was woken.
    #[cfg(test)]
    pub fn respond(&self, plan_id: &str, decision: PlanDecision) -> PlanRespondOutcome {
        let entry = {
            let mut inner = self.inner.lock().unwrap();
            inner.remove(plan_id)
        };
        match entry {
            Some(entry) => match entry.responder.send(decision.clone()) {
                Ok(()) => PlanRespondOutcome::Resolved(decision),
                Err(_) => PlanRespondOutcome::AlreadyResolved,
            },
            None => PlanRespondOutcome::Unknown,
        }
    }

    #[cfg(test)]
    pub fn respond_for_session(
        &self,
        plan_id: &str,
        session_id: &str,
        decision: PlanDecision,
    ) -> PlanRespondOutcome {
        self.respond_for_session_revision(plan_id, session_id, None, decision)
    }

    pub(crate) fn respond_for_session_revision(
        &self, plan_id: &str, session_id: &str, revision: Option<u32>, decision: PlanDecision,
    ) -> PlanRespondOutcome {
        let entry = {
            let mut inner = self.inner.lock().unwrap();
            let matches = inner
                .get(plan_id)
                .and_then(|entry| entry.meta.session_id.as_deref())
                == Some(session_id);
            let matches_revision = inner.get(plan_id).is_some_and(|entry| revision.is_none_or(|r| r == entry.meta.revision));
            if matches && matches_revision { inner.remove(plan_id) } else { None }
        };
        match entry {
            Some(entry) => match entry.responder.send(decision.clone()) {
                Ok(()) => PlanRespondOutcome::Resolved(decision),
                Err(_) => PlanRespondOutcome::AlreadyResolved,
            },
            None => PlanRespondOutcome::Unknown,
        }
    }

    /// Resolve every pending waiter tied to a generation as cancelled, so a
    /// stopped generation never hangs on plan acceptance.
    pub fn cancel_request(&self, request_id: &str) -> usize {
        let drained: Vec<PendingEntry> = {
            let mut inner = self.inner.lock().unwrap();
            let ids: Vec<String> = inner
                .iter()
                .filter(|(_, entry)| entry.meta.request_id.as_deref() == Some(request_id))
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| inner.remove(id)).collect()
        };
        let count = drained.len();
        for entry in drained {
            let _ = entry.responder.send(PlanDecision::Cancelled);
        }
        count
    }

    /// Drop a pending entry without resolving it (timeout cleanup).
    pub fn remove(&self, plan_id: &str) -> Option<PendingPlanDecisionMeta> {
        let mut inner = self.inner.lock().unwrap();
        inner.remove(plan_id).map(|entry| entry.meta)
    }

    #[allow(dead_code)]
    pub fn pending_count(&self) -> usize {
        let inner = self.inner.lock().unwrap();
        inner.len()
    }

    /// Metadata of every plan still awaiting a decision. Lets a renderer that
    /// mounted (or reloaded) after `planArtifactCreated` fired rebuild the
    /// acceptance UI instead of leaving the run parked with no affordance.
    pub fn pending_metas(&self) -> Vec<PendingPlanDecisionMeta> {
        let inner = self.inner.lock().unwrap();
        inner.values().map(|entry| entry.meta.clone()).collect()
    }
}

/// Await a registered plan decision, applying the abandoned-prompt timeout. On
/// timeout or a dropped responder the entry is cleaned up and a terminal
/// decision returned so the loop never hangs.
pub async fn await_plan_decision(
    registry: &PendingPlanDecisions,
    plan_id: &str,
    receiver: oneshot::Receiver<PlanDecision>,
    timeout: Duration,
) -> PlanDecision {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(decision)) => decision,
        Ok(Err(_)) => {
            registry.remove(plan_id);
            PlanDecision::Cancelled
        }
        Err(_) => {
            registry.remove(plan_id);
            PlanDecision::Timeout
        }
    }
}

// ---------------------------------------------------------------------------
// Plan task checklist
// ---------------------------------------------------------------------------

/// Durable checklist state. Unknown legacy values are retained instead of
/// making an old plan unreadable; new progress updates may only use one of the
/// five supported states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanTaskStatus {
    Pending,
    InProgress,
    Done,
    Blocked,
    Error,
    Unknown(String),
}

impl PlanTaskStatus {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim() {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "done" => Self::Done,
            "blocked" => Self::Blocked,
            "error" => Self::Error,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Unknown(value) => value,
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self, Self::Done)
    }
}

impl Serialize for PlanTaskStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PlanTaskStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::parse(&value).unwrap_or(Self::Unknown(value)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanTask {
    pub id: String,
    pub label: String,
    pub status: PlanTaskStatus,
}

pub const PLAN_CHECKPOINT_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanTouchedFileIdentity {
    pub path: String,
    pub size: u64,
    pub modified_time: Option<String>,
    #[serde(default)]
    pub content_digest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanWorkspaceIdentity {
    pub canonical_root: String,
    pub git_head: Option<String>,
    pub status_digest: String,
    #[serde(default)]
    pub touched_files: Vec<PlanTouchedFileIdentity>,
    #[serde(default)]
    pub touched_files_omitted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanInterruptionCheckpoint {
    pub schema_version: u32,
    pub checkpoint_id: String,
    pub session_id: Option<String>,
    pub plan_id: String,
    pub plan_revision: u32,
    pub run_id: String,
    pub request_id: String,
    pub interrupted_at: String,
    pub failure_class: String,
    pub failure_message: String,
    pub completed_task_ids: Vec<String>,
    pub in_progress_task_ids: Vec<String>,
    pub remaining_task_ids: Vec<String>,
    pub current_task_id: Option<String>,
    pub workspace: PlanWorkspaceIdentity,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    /// Bounded metadata index for the references above. Exact tool output is
    /// still recovered from the durable execution log by tool-call id.
    #[serde(default)]
    pub evidence: Vec<PlanRunEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanInterruptionState {
    pub checkpoint_id: String,
    pub state: String,
    pub created_at: String,
    pub run_id: String,
    pub failure_class: String,
    pub failure_message: String,
    pub plan_revision: u32,
}

/// Bounded metadata for one tool result that belongs to a plan run. The exact
/// result remains in the durable execution log; this record is only the index a
/// checkpoint needs in order to tell the next run what evidence exists.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanRunEvidence {
    pub tool_call_id: String,
    pub tool_name: String,
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub terminal_event_id: Option<String>,
}

fn evidence_reference_ids(evidence: &[PlanRunEvidence]) -> Vec<String> {
    evidence
        .iter()
        .filter_map(|entry| {
            entry
                .terminal_event_id
                .clone()
                .or_else(|| Some(format!("tool:{}", entry.tool_call_id)))
        })
        .collect()
}

fn is_successful_resume_observation(entry: &PlanRunEvidence) -> bool {
    matches!(entry.status.as_str(), "success" | "succeeded" | "ok" | "completed")
        && matches!(
            entry.tool_name.as_str(),
            "cave_tools_search"
                | "git_status"
                | "git_diff"
                | "git_branches"
                | "read_file"
                | "read_file_range"
                | "multi_range_read"
                | "context_search"
                | "read_around_match"
                | "read_json"
                | "list_directory"
                | "search_files"
                | "search_large_file"
                | "read_large_file_range"
                | "validate_project"
                | "read_tool_output"
        )
}

/// Durable proof that a drifted resume completed its read-only verification
/// pass. The lifecycle cannot move to implementing without this record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanResumeValidation {
    pub validated_at: String,
    pub run_id: String,
    pub request_id: String,
    pub workspace: PlanWorkspaceIdentity,
    pub evidence_refs: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone)]
struct ActivePlanTasks {
    request_id: String,
    tasks: Vec<PlanTask>,
}

/// Backend-owned active plan checklist. The renderer is just a subscriber:
/// `plan_task_update` mutates this registry first, then emits UI events from
/// the accepted state.
#[derive(Default)]
pub struct PlanTaskRegistry {
    inner: Mutex<HashMap<String, ActivePlanTasks>>,
}

impl PlanTaskRegistry {
    pub fn register(
        &self,
        plan_id: String,
        request_id: String,
        tasks: Vec<PlanTask>,
    ) -> Result<(), String> {
        validate_unique_task_ids(&tasks)?;
        let mut inner = self.inner.lock().unwrap();
        inner.insert(plan_id, ActivePlanTasks { request_id, tasks });
        Ok(())
    }

    pub fn clear(&self, plan_id: &str) {
        self.inner.lock().unwrap().remove(plan_id);
    }

    /// Plans whose checklist owner is still an in-flight inference request.
    /// A registry entry can outlive a failed finalizer, so hydration must use
    /// the inference run set rather than treating every registered checklist
    /// as proof that work is still running.
    pub fn active_plan_ids_for_requests(&self, active_request_ids: &HashSet<String>) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, active)| active_request_ids.contains(&active.request_id))
            .map(|(plan_id, _)| plan_id.clone())
            .collect()
    }

    /// Re-register a plan from its persisted task statuses, so a resumed run
    /// continues the checklist instead of restarting it.
    pub fn restore(
        &self,
        plan_id: String,
        request_id: String,
        tasks: Vec<PlanTask>,
    ) -> Result<(), String> {
        self.register(plan_id, request_id, tasks)
    }

    pub fn resolve_plan_id(&self, requested_plan_id: Option<&str>) -> Result<String, String> {
        let inner = self.inner.lock().unwrap();
        if let Some(plan_id) = requested_plan_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if inner.contains_key(plan_id) {
                return Ok(plan_id.to_string());
            }
            return Err(format!(
                "plan_task_update target plan is stale or unknown: {plan_id}"
            ));
        }
        match inner.len() {
            0 => Err("plan_task_update has no active plan checklist".to_string()),
            1 => Ok(inner.keys().next().cloned().unwrap_or_default()),
            _ => Err("plan_task_update target is ambiguous".to_string()),
        }
    }

    pub fn request_id(&self, plan_id: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .get(plan_id)
            .map(|active| active.request_id.clone())
    }

    /// Resolve the active plan for one inference request. This is used by the
    /// backend tool boundary so a resumed verification run cannot bypass its
    /// read-only gate by calling a mutation directly.
    pub fn plan_id_for_request(&self, request_id: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .find(|(_, active)| active.request_id == request_id)
            .map(|(plan_id, _)| plan_id.clone())
    }

    pub fn apply_updates(
        &self,
        plan_id: &str,
        updates: &[(String, String)],
    ) -> Result<Vec<PlanTask>, String> {
        validate_unique_update_ids(updates)?;
        let mut inner = self.inner.lock().unwrap();
        let active = inner.get_mut(plan_id).ok_or_else(|| {
            format!("plan_task_update target plan is stale or unknown: {plan_id}")
        })?;
        let known: HashSet<&str> = active.tasks.iter().map(|task| task.id.as_str()).collect();
        for (task_id, _) in updates {
            if !known.contains(task_id.as_str()) {
                return Err(format!(
                    "plan_task_update target task is stale or unknown: {task_id}"
                ));
            }
        }
        for (task_id, status) in updates {
            if let Some(task) = active.tasks.iter_mut().find(|task| task.id == *task_id) {
                task.status = PlanTaskStatus::parse(status)
                    .ok_or_else(|| format!("unsupported plan task status: {status}"))?;
            }
        }
        Ok(active.tasks.clone())
    }

    pub fn remaining(&self, plan_id: &str) -> Option<Vec<PlanTask>> {
        self.inner.lock().unwrap().get(plan_id).map(|active| {
            active
                .tasks
                .iter()
                .filter(|task| !task.status.is_done())
                .cloned()
                .collect()
        })
    }

    #[cfg(test)]
    fn snapshot(&self, plan_id: &str) -> Vec<PlanTask> {
        self.inner
            .lock()
            .unwrap()
            .get(plan_id)
            .map(|active| active.tasks.clone())
            .unwrap_or_default()
    }
}

fn validate_unique_task_ids(tasks: &[PlanTask]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for task in tasks {
        if task.id.trim().is_empty() {
            return Err("plan checklist task id must not be empty".to_string());
        }
        if !seen.insert(task.id.as_str()) {
            return Err(format!("duplicate plan checklist task id: {}", task.id));
        }
    }
    Ok(())
}

fn validate_unique_update_ids(updates: &[(String, String)]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for (task_id, _) in updates {
        if !seen.insert(task_id.as_str()) {
            return Err(format!("duplicate plan_task_update id: {task_id}"));
        }
    }
    Ok(())
}

/// Parse the plan's `## Tasks` section checklist (`- [ ] item`) into an
/// ordered task list. Falls back to ALL checklist items in the document when
/// no `## Tasks` heading exists, so loosely-formatted plans still get a list.
pub fn parse_plan_tasks(markdown: &str) -> Vec<PlanTask> {
    let mut in_tasks_section = false;
    let mut section_tasks: Vec<String> = Vec::new();
    let mut all_tasks: Vec<String> = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("##") {
            in_tasks_section = heading
                .trim_start_matches('#')
                .trim()
                .eq_ignore_ascii_case("tasks");
            continue;
        }
        let checklist_item = trimmed
            .strip_prefix("- [ ]")
            .or_else(|| trimmed.strip_prefix("- [x]"))
            .or_else(|| trimmed.strip_prefix("* [ ]"))
            .map(str::trim);
        if let Some(label) = checklist_item {
            if label.is_empty() {
                continue;
            }
            all_tasks.push(label.to_string());
            if in_tasks_section {
                section_tasks.push(label.to_string());
            }
        }
    }
    let source = if section_tasks.is_empty() {
        all_tasks
    } else {
        section_tasks
    };
    source
        .into_iter()
        .enumerate()
        .map(|(index, label)| PlanTask {
            id: format!("task-{}", index + 1),
            label,
            status: PlanTaskStatus::Pending,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Instruction builders (user-role gate messages, WS8 style)
// ---------------------------------------------------------------------------

pub fn plan_instruction() -> Value {
    json!({
        "role": "user",
        "content": "PLAN GATE — before doing any work, write a complete implementation plan for the request above as a markdown document. Structure it with: a short `## Goal` section, a `## Approach` section explaining how you will do the work, and a `## Tasks` section containing an ordered checklist (`- [ ] task description`) of the concrete steps you will execute. Keep tasks actionable and testable. Do not call any tools and do not start implementing — output ONLY the plan document.",
    })
}

pub fn plan_revision_instruction(note: Option<&str>, revision: u32) -> Value {
    let feedback = note
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .unwrap_or("No specific note was given; reconsider the approach and simplify.");
    json!({
        "role": "user",
        "content": format!(
            "PLAN REJECTED (revision {revision}) — the user rejected your plan with this feedback: {feedback}\nRevise the plan to address the feedback and output the full updated plan document (same structure: `## Goal`, `## Approach`, `## Tasks` checklist). Do not call any tools and do not start implementing — output ONLY the revised plan."
        ),
    })
}

/// PLAN-GATE-002: repair nudge for a plan that arrived without a parseable
/// checklist (or with no visible text at all). One bounded retry per revision,
/// phrased as a re-ask that keeps the model's existing work — never a scolding.
/// The workflow proceeds either way; an unrepaired plan just loses the live
/// task panel.
pub fn plan_checklist_repair_instruction() -> Value {
    json!({
        "role": "user",
        "content": "PLAN CHECKLIST — your plan is missing the `## Tasks` checklist, which I need to track the work as it happens. Re-emit the complete plan — keep the `## Goal` and `## Approach` you already wrote — and add a `## Tasks` section with one `- [ ] task description` line per concrete step. Do not call any tools and do not start implementing — output ONLY the plan document.",
    })
}

pub fn plan_accepted_instruction() -> Value {
    json!({
        "role": "user",
        "content": "PLAN ACCEPTED — begin implementing it now. Work through the `## Tasks` checklist strictly in order. Track progress live: before starting a task, call the plan_task_update tool with {\"task_id\": \"task-N\", \"status\": \"in_progress\"}; when the task is finished, call it again with {\"status\": \"done\"}. Then continue to the next task. If a single physical edit/build pass actually completed several tasks at once, you may reconcile them in one call with the batch form {\"updates\": [{\"task_id\": \"task-N\", \"status\": \"done\"}, ...]} — use this only for reconciliation, never as an excuse to do all the work first and mark everything done at the end. When every task is done, state briefly that implementation is complete.",
    })
}

pub fn plan_task_reconcile_instruction(remaining: &[PlanTask]) -> Value {
    let remaining_lines = remaining
        .iter()
        .map(|task| format!("- {}: {}", task.id, task.label))
        .collect::<Vec<_>>()
        .join("\n");
    json!({
        "role": "user",
        "content": format!(
            "PLAN TASK RECONCILE - the accepted plan checklist is not complete yet, so stay in Implementing with tools enabled. Before moving to self-review or summary, finish or explicitly reconcile these remaining task ids with plan_task_update:\n{remaining_lines}\nContinue implementing now. When each item is actually complete, call plan_task_update with that task id and status \"done\"."
        ),
    })
}

pub fn review_instruction() -> Value {
    json!({
        "role": "user",
        "content": "SELF-REVIEW — implementation is finished. Review your own work against the accepted plan: re-read what you changed or produced, verify each task in the checklist was actually completed correctly, and fix anything that is wrong or missing (you may use tools). When the review finds nothing further to fix, state briefly that the review is complete.",
    })
}

pub fn summary_instruction() -> Value {
    json!({
        "role": "user",
        "content": "SUMMARY — tool use is over. Write a concise summary of the work you did: what was built or changed, how it maps to the plan's tasks, anything you fixed during self-review, and anything the user should know or verify. This summary is your final answer.",
    })
}

// ---------------------------------------------------------------------------
// Artifact persistence
// ---------------------------------------------------------------------------

/// Directory where plan/summary artifacts persist across restarts.
pub fn plans_dir(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.data_root.join("artifacts").join("plans")
}

fn persist_artifact(
    paths: &CodeDwellerPaths,
    file_stem: &str,
    markdown: &str,
    sidecar: &Value,
) -> std::io::Result<()> {
    let dir = plans_dir(paths);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(format!("{file_stem}.md")), markdown)?;
    fs::write(
        dir.join(format!("{file_stem}.json")),
        serde_json::to_string_pretty(sidecar).unwrap_or_else(|_| "{}".to_string()),
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Durable plan record (schema v2)
// ---------------------------------------------------------------------------

pub const PLAN_RECORD_SCHEMA_VERSION: u32 = 4;

/// One entry in a plan's append-only audit trail.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanTransition {
    pub at: String,
    /// "created" | "accepted" | "auto_accepted" | "rejected" | "cancelled"
    /// | "interrupted" | "implementing" | "complete"
    pub event: String,
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The durable state of one plan. This is the whole persistence story for
/// `/plan` — flat JSON beside the markdown, no database and no coordinator.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRecord {
    #[serde(default)]
    pub schema_version: u32,
    pub kind: String,
    pub plan_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artifact_path: String,
    /// Absent on v1 sidecars written before this field existed. Such a plan
    /// belongs to no session and is skipped rather than misattributed.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    pub revision: u32,
    pub status: String,
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub tasks: Vec<PlanTask>,
    /// The task the run is on: first `in_progress`, else first `pending`, else
    /// null. Derived on every write so a resume never restarts the checklist.
    #[serde(default)]
    pub current_task_id: Option<String>,
    #[serde(default)]
    pub transitions: Vec<PlanTransition>,
    /// Monotonic event sequence for the plan identity. This is separate from
    /// the per-run execution sequence because a resumed plan spans runs.
    #[serde(default)]
    pub last_event_seq: u64,
    #[serde(default)]
    pub interruption: Option<PlanInterruptionState>,
    /// Backend-owned run ownership. Startup reconciliation uses these fields
    /// to distinguish a live run from a stale implementing record.
    #[serde(default)]
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub active_request_id: Option<String>,
    #[serde(default)]
    pub run_started_at: Option<String>,
    #[serde(default)]
    pub last_heartbeat_at: Option<String>,
    /// The canonical workspace root used by the active run. This is persisted
    /// before tools begin so a later restart can checkpoint the correct
    /// workspace even when it is outside the application source tree.
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub plan_run_evidence: Vec<PlanRunEvidence>,
    #[serde(default)]
    pub resume_validation: Option<PlanResumeValidation>,
    /// Paths successfully changed by this run, relative to its workspace.
    /// These are the only paths used for the checkpoint's file identity.
    #[serde(default)]
    pub touched_paths: Vec<String>,
    #[serde(default)]
    pub touched_paths_omitted: bool,
}

/// Compact, checkpoint-backed resume package. It intentionally contains task
/// identity and bounded recovery metadata rather than replaying the failed
/// request transcript into the next provider request.
pub fn plan_resume_package_instruction(
    checkpoint: &PlanInterruptionCheckpoint,
    validation: &str,
) -> Value {
    let done = if checkpoint.completed_task_ids.is_empty() {
        "- (none)".to_string()
    } else {
        checkpoint
            .completed_task_ids
            .iter()
            .map(|id| format!("- {id} (DONE; do not redo)"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let in_progress = if checkpoint.in_progress_task_ids.is_empty() {
        "- (none)".to_string()
    } else {
        checkpoint
            .in_progress_task_ids
            .iter()
            .map(|id| format!("- {id} (verify partial work)"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let remaining = if checkpoint.remaining_task_ids.is_empty() {
        "- (none)".to_string()
    } else {
        checkpoint
            .remaining_task_ids
            .iter()
            .map(|id| format!("- {id}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let evidence = if !checkpoint.evidence.is_empty() {
        checkpoint
            .evidence
            .iter()
            .map(|entry| {
                format!(
                    "- {} [{}] {} — {}",
                    entry
                        .terminal_event_id
                        .as_deref()
                        .unwrap_or(&entry.tool_call_id),
                    entry.tool_name,
                    entry.status,
                    entry.summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else if checkpoint.evidence_refs.is_empty() {
        "- (none)".to_string()
    } else {
        checkpoint
            .evidence_refs
            .iter()
            .map(|reference| format!("- {reference}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let drift_directive = if validation == "workspace_drift" {
        "Workspace drift was detected. The run is now in VerifyingResume. Use only read/search/diff/validation tools; do not edit files or call plan_task_update. After inspecting the current workspace and any partial work, call plan_resume_validate with a concise summary. Only that durable validation reopens implementation tools."
    } else {
        "The workspace identity matched, but verify in-progress or partially landed work before any new edit."
    };
    json!({
        "role": "user",
        "content": format!(
            "PLAN RESUME CHECKPOINT — planId={} revision={} validation={validation}. This is a new run continuing the durable checklist. Do not replay the failed request and do not re-plan.\nFailure class: {}\nFailure summary: {}\nCompleted tasks (never redo):\n{done}\nIn-progress tasks (verify):\n{in_progress}\nRemaining tasks:\n{remaining}\nCurrent task: {}\nEvidence references:\n{evidence}\n{}\nAfter verification, continue the existing checklist and track progress with plan_task_update.",
            checkpoint.plan_id,
            checkpoint.plan_revision,
            checkpoint.failure_class,
            checkpoint.failure_message,
            checkpoint.current_task_id.as_deref().unwrap_or("(none)"),
            drift_directive,
        ),
    })
}

impl PlanRecord {
    /// Whether this plan has a resumable terminal checkpoint. A missing live
    /// registry entry is not enough: it can mean navigation, a late hydration,
    /// or a process restart before terminalization. The backend must write the
    /// explicit interrupted state first.
    pub fn is_interrupted(&self, _live: bool) -> bool {
        self.status == "interrupted"
            && self
                .interruption
                .as_ref()
                .is_some_and(|state| state.state == "ready")
    }
}

/// First `in_progress` task, else the first `pending` one, else none.
pub fn current_task_id(tasks: &[PlanTask]) -> Option<String> {
    tasks
        .iter()
        .find(|task| matches!(task.status, PlanTaskStatus::InProgress))
        .or_else(|| tasks.iter().find(|task| matches!(task.status, PlanTaskStatus::Pending)))
        .map(|task| task.id.clone())
}

const MAX_TOUCHED_FILES: usize = 64;
const MAX_TOUCHED_FILE_DIGEST_BYTES: u64 = 512 * 1024;

/// Capture workspace identity using only paths that the active plan run
/// successfully changed. Git HEAD and the full sorted status digest remain
/// part of the identity, but unrelated status entries are never presented as
/// run-touched files.
pub fn capture_workspace_identity_for_paths(
    root: &Path,
    touched_paths: &[String],
) -> PlanWorkspaceIdentity {
    let status_text = git_status_text(root);
    capture_workspace_identity_for_paths_with_status(root, touched_paths, &status_text)
}

fn capture_workspace_identity_for_paths_with_status(
    root: &Path,
    touched_paths: &[String],
    status_text: &str,
) -> PlanWorkspaceIdentity {
    let canonical_root = fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    let git_head = crate::host_git::command(root)
        .ok()
        .and_then(|mut command| command.args(["rev-parse", "HEAD"]).output().ok())
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|head| !head.is_empty());
    let mut sorted_status_lines = status_text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    sorted_status_lines.sort();
    let status_digest = sha256_text(
        &sorted_status_lines.join("\n"),
    );
    let mut normalized_paths = touched_paths
        .iter()
        .filter_map(|path| normalize_touched_path(root, path))
        .collect::<Vec<_>>();
    normalized_paths.sort();
    normalized_paths.dedup();
    let touched_files_omitted = normalized_paths.len() > MAX_TOUCHED_FILES;
    let touched_files = normalized_paths
        .into_iter()
        .take(MAX_TOUCHED_FILES)
        .map(|path| touched_file_identity(root, path))
        .collect();
    PlanWorkspaceIdentity {
        canonical_root,
        git_head,
        status_digest,
        touched_files,
        touched_files_omitted,
    }
}

fn git_status_text(root: &Path) -> String {
    crate::host_git::command(root)
        .ok()
        .and_then(|mut command| {
            command
                .args(["status", "--porcelain", "--untracked-files=all"])
                .output()
                .ok()
        })
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).replace('\r', ""))
        .unwrap_or_default()
}

fn normalize_touched_path(root: &Path, path: &str) -> Option<String> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let candidate = Path::new(path);
    let relative = if candidate.is_absolute() {
        candidate.strip_prefix(root).ok()?.to_path_buf()
    } else {
        candidate.to_path_buf()
    };
    let normalized = relative.to_string_lossy().replace('\\', "/");
    (!normalized.is_empty() && normalized != ".").then_some(normalized)
}

fn touched_file_identity(root: &Path, path: String) -> PlanTouchedFileIdentity {
    let full_path = root.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let metadata = fs::metadata(&full_path).ok();
    let size = metadata.as_ref().map_or(0, |metadata| metadata.len());
    let modified_time = metadata
        .as_ref()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().to_string());
    let content_digest = (size <= MAX_TOUCHED_FILE_DIGEST_BYTES)
        .then(|| fs::read(&full_path).ok())
        .flatten()
        .map(|bytes| {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(bytes))
        });
    PlanTouchedFileIdentity {
        path,
        size,
        modified_time,
        content_digest,
    }
}

pub fn workspace_identity_matches(
    expected: &PlanWorkspaceIdentity,
    actual: &PlanWorkspaceIdentity,
) -> bool {
    expected == actual
}

fn record_path(paths: &CodeDwellerPaths, plan_id: &str) -> std::path::PathBuf {
    plans_dir(paths).join(format!("{plan_id}.json"))
}

fn checkpoint_path(paths: &CodeDwellerPaths, plan_id: &str) -> std::path::PathBuf {
    plans_dir(paths).join(format!("{plan_id}.checkpoint.json"))
}

/// The markdown for a revision, falling back to the latest-revision file that
/// v1 records (and every plan's `{plan_id}.md`) still carry.
pub fn plan_markdown(paths: &CodeDwellerPaths, plan_id: &str, revision: u32) -> String {
    let dir = plans_dir(paths);
    fs::read_to_string(dir.join(format!("{plan_id}.r{revision}.md")))
        .or_else(|_| fs::read_to_string(dir.join(format!("{plan_id}.md"))))
        .unwrap_or_default()
}

/// Read a plan's durable record, or `None` when absent/unparseable.
pub fn load_plan_record(paths: &CodeDwellerPaths, plan_id: &str) -> Option<PlanRecord> {
    let raw = fs::read_to_string(record_path(paths, plan_id)).ok()?;
    let mut record: PlanRecord = serde_json::from_str(&raw).ok()?;
    let migrated = migrate_plan_record(paths, &mut record);
    if migrated {
        let _ = write_plan_record(paths, &record);
    }
    Some(record)
}

fn write_plan_record(paths: &CodeDwellerPaths, record: &PlanRecord) -> std::io::Result<()> {
    let dir = plans_dir(paths);
    fs::create_dir_all(&dir)?;
    let mut durable = record.clone();
    durable.schema_version = PLAN_RECORD_SCHEMA_VERSION;
    if durable.artifact_path.is_empty() {
        durable.artifact_path = format!("plans/{}.md", durable.plan_id);
    }
    let bytes = serde_json::to_vec_pretty(&durable).unwrap_or_else(|_| b"{}".to_vec());
    atomic_write(&record_path(paths, &durable.plan_id), &bytes)
}

fn migrate_plan_record(paths: &CodeDwellerPaths, record: &mut PlanRecord) -> bool {
    let mut changed = false;
    if record.schema_version != PLAN_RECORD_SCHEMA_VERSION {
        record.schema_version = PLAN_RECORD_SCHEMA_VERSION;
        changed = true;
    }
    if record.artifact_path.is_empty() {
        record.artifact_path = format!("plans/{}.md", record.plan_id);
        changed = true;
    }
    if record.title.is_empty() {
        let markdown = plan_markdown(paths, &record.plan_id, record.revision);
        if let Some(title) = extract_plan_title(&markdown) {
            record.title = title;
            changed = true;
        }
    }
    changed
}

fn extract_plan_title(markdown: &str) -> Option<String> {
    markdown
        .lines()
        .find_map(|line| line.strip_prefix("# ").map(str::trim))
        .filter(|title| !title.is_empty())
        .map(str::to_string)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(format!(
        "{}.tmp-{}",
        path.extension().and_then(|extension| extension.to_str()).unwrap_or("tmp"),
        Uuid::new_v4()
    ));
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

/// Persist a plan revision: `{plan_id}.r{n}.md` keeps the revision readable
/// forever, `{plan_id}.md` always holds the latest, and the record gains a
/// `created` transition. Best-effort: callers log but never fail the run.
pub fn persist_plan_artifact(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    session_id: Option<&str>,
    request_id: &str,
    revision: u32,
    requires_acceptance: bool,
    markdown: &str,
) -> std::io::Result<()> {
    let dir = plans_dir(paths);
    fs::create_dir_all(&dir)?;
    // Per-revision copy first: a rejected revision stays readable beside the
    // one that replaced it, which is the whole point of the audit trail.
    fs::write(dir.join(format!("{plan_id}.r{revision}.md")), markdown)?;
    fs::write(dir.join(format!("{plan_id}.md")), markdown)?;
    let now = chrono::Local::now().to_rfc3339();
    let tasks = parse_plan_tasks(markdown);
    let mut record = load_plan_record(paths, plan_id).unwrap_or_else(|| PlanRecord {
        schema_version: PLAN_RECORD_SCHEMA_VERSION,
        kind: "plan".to_string(),
        plan_id: plan_id.to_string(),
        title: String::new(),
        artifact_path: String::new(),
        session_id: session_id.map(str::to_string),
        request_id: Some(request_id.to_string()),
        revision,
        status: String::new(),
        created_at: now.clone(),
        updated_at: now.clone(),
        tasks: Vec::new(),
        current_task_id: None,
        transitions: Vec::new(),
        last_event_seq: 0,
        interruption: None,
        active_run_id: None,
        active_request_id: None,
        run_started_at: None,
        last_heartbeat_at: None,
        workspace_root: None,
        plan_run_evidence: Vec::new(),
        resume_validation: None,
        touched_paths: Vec::new(),
        touched_paths_omitted: false,
    });
    record.schema_version = PLAN_RECORD_SCHEMA_VERSION;
    record.revision = revision;
    record.status = if requires_acceptance {
        "awaiting_acceptance".to_string()
    } else {
        "auto_accepted".to_string()
    };
    record.updated_at = now.clone();
    record.title = extract_plan_title(markdown).unwrap_or_else(|| "Implementation plan".to_string());
    record.artifact_path = format!("plans/{plan_id}.md");
    // A revision replaces the checklist wholesale — task ids are positional, so
    // carrying old statuses across a rewritten plan would mislabel the work.
    record.tasks = tasks;
    record.current_task_id = current_task_id(&record.tasks);
    record.interruption = None;
    record.active_run_id = None;
    record.active_request_id = None;
    record.run_started_at = None;
    record.last_heartbeat_at = None;
    record.workspace_root = None;
    record.plan_run_evidence.clear();
    record.resume_validation = None;
    record.touched_paths.clear();
    record.touched_paths_omitted = false;
    if record.session_id.is_none() {
        record.session_id = session_id.map(str::to_string);
    }
    record.transitions.push(PlanTransition {
        at: now,
        event: "created".to_string(),
        revision,
        note: None,
    });
    write_plan_record(paths, &record)
}

/// Reserve the next plan-local event sequence. Unlike the execution timeline
/// sequence, this survives a resume into a new request/run.
pub fn next_plan_event_seq(paths: &CodeDwellerPaths, plan_id: &str) -> std::io::Result<u64> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("plan record not found: {plan_id}"),
        ));
    };
    record.last_event_seq = record.last_event_seq.saturating_add(1);
    record.updated_at = chrono::Local::now().to_rfc3339();
    let sequence = record.last_event_seq;
    write_plan_record(paths, &record)?;
    Ok(sequence)
}

pub fn load_interruption_checkpoint(
    paths: &CodeDwellerPaths,
    plan_id: &str,
) -> Option<PlanInterruptionCheckpoint> {
    let raw = fs::read_to_string(checkpoint_path(paths, plan_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Persist the terminal recovery state for an unfinished plan. Repeating the
/// same terminal signal for the same run/revision returns the existing
/// checkpoint instead of creating a second recovery point.
pub fn persist_interruption_checkpoint(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    run_id: &str,
    request_id: &str,
    failure_class: &str,
    failure_message: &str,
    workspace: PlanWorkspaceIdentity,
    evidence_refs: Vec<String>,
) -> std::io::Result<Option<PlanInterruptionCheckpoint>> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(None);
    };
    if record.tasks.is_empty()
        || record.tasks.iter().all(|task| task.status.is_done())
        || matches!(record.status.as_str(), "rejected" | "cancelled" | "complete")
    {
        return Ok(None);
    }
    if let Some(interruption) = record.interruption.as_ref() {
        if interruption.state == "ready"
            && interruption.run_id == run_id
            && interruption.plan_revision == record.revision
        {
            // A ready sidecar without its checkpoint file is not resumable, but
            // it also must not strand the plan forever. Recreate the checkpoint
            // from the current durable task snapshot below.
            if let Some(checkpoint) = load_interruption_checkpoint(paths, plan_id) {
                return Ok(Some(checkpoint));
            }
        }
    }

    let now = chrono::Local::now().to_rfc3339();
    let evidence_refs = if record.plan_run_evidence.is_empty() {
        evidence_refs
    } else {
        evidence_reference_ids(&record.plan_run_evidence)
    };
    let checkpoint = PlanInterruptionCheckpoint {
        schema_version: PLAN_CHECKPOINT_SCHEMA_VERSION,
        checkpoint_id: format!("checkpoint-{}", Uuid::new_v4()),
        session_id: record.session_id.clone(),
        plan_id: record.plan_id.clone(),
        plan_revision: record.revision,
        run_id: run_id.to_string(),
        request_id: request_id.to_string(),
        interrupted_at: now.clone(),
        failure_class: failure_class.to_string(),
        failure_message: failure_message.to_string(),
        completed_task_ids: record
            .tasks
            .iter()
            .filter(|task| task.status.is_done())
            .map(|task| task.id.clone())
            .collect(),
        in_progress_task_ids: record
            .tasks
            .iter()
            .filter(|task| matches!(task.status, PlanTaskStatus::InProgress))
            .map(|task| task.id.clone())
            .collect(),
        remaining_task_ids: record
            .tasks
            .iter()
            .filter(|task| !task.status.is_done())
            .map(|task| task.id.clone())
            .collect(),
        current_task_id: record.current_task_id.clone(),
        workspace,
        evidence_refs,
        evidence: record.plan_run_evidence.clone(),
    };
    let checkpoint_json = serde_json::to_string_pretty(&checkpoint)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    fs::create_dir_all(plans_dir(paths))?;
    atomic_write(&checkpoint_path(paths, plan_id), checkpoint_json.as_bytes())?;

    record.status = "interrupted".to_string();
    record.updated_at = now.clone();
    record.active_run_id = None;
    record.active_request_id = None;
    record.run_started_at = None;
    record.last_heartbeat_at = Some(now.clone());
    record.resume_validation = None;
    record.interruption = Some(PlanInterruptionState {
        checkpoint_id: checkpoint.checkpoint_id.clone(),
        state: "ready".to_string(),
        created_at: now.clone(),
        run_id: run_id.to_string(),
        failure_class: failure_class.to_string(),
        failure_message: failure_message.to_string(),
        plan_revision: record.revision,
    });
    record.transitions.push(PlanTransition {
        at: now,
        event: "interrupted".to_string(),
        revision: record.revision,
        note: Some(failure_class.to_string()),
    });
    write_plan_record(paths, &record)?;
    Ok(Some(checkpoint))
}

/// Reconcile plan records left active by a process that disappeared before the
/// normal inference finalizer ran. Startup has no live owners yet, so every
/// unfinished accepted/implementing/verification record is treated as stale;
/// the deterministic run id makes repeated startup calls idempotent.
pub fn reconcile_stale_plan_runs(
    paths: &CodeDwellerPaths,
    default_workspace_root: &Path,
) -> std::io::Result<usize> {
    reconcile_stale_plan_runs_with_live(paths, default_workspace_root, &HashSet::new())
}

/// Reconcile active-looking records while preserving plans that are genuinely
/// owned by a live in-process checklist. Startup calls the compatibility
/// wrapper above before any runs exist; session hydration supplies the live set
/// so merely opening a session cannot interrupt work that is still running.
pub fn reconcile_stale_plan_runs_with_live(
    paths: &CodeDwellerPaths,
    default_workspace_root: &Path,
    live_plan_ids: &HashSet<String>,
) -> std::io::Result<usize> {
    let entries = match fs::read_dir(plans_dir(paths)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut reconciled = 0;
    for entry in entries.flatten() {
        if entry.path().extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(record) = load_plan_record(
            paths,
            entry
                .path()
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default(),
        ) else {
            continue;
        };
        if !matches!(
            record.status.as_str(),
            "accepted" | "auto_accepted" | "implementing" | "verifying_resume"
        ) || record.tasks.is_empty()
            || record.tasks.iter().all(|task| task.status.is_done())
        {
            continue;
        }
        let plan_id = record.plan_id.clone();
        if live_plan_ids.contains(&plan_id) {
            continue;
        }
        let run_id = format!("startup-reconcile:{}:r{}", plan_id, record.revision);
        let request_id = record
            .active_request_id
            .as_deref()
            .or(record.request_id.as_deref())
            .unwrap_or(&plan_id);
        let root = record
            .workspace_root
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| {
                load_interruption_checkpoint(paths, &plan_id)
                    .map(|checkpoint| Path::new(&checkpoint.workspace.canonical_root).to_path_buf())
            })
            .unwrap_or_else(|| default_workspace_root.to_path_buf());
        let workspace = capture_workspace_identity_for_paths(&root, &record.touched_paths);
        let evidence_refs = record
            .plan_run_evidence
            .iter()
            .filter_map(|entry| {
                entry
                    .terminal_event_id
                    .clone()
                    .or_else(|| Some(format!("tool:{}", entry.tool_call_id)))
            })
            .collect();
        if persist_interruption_checkpoint(
            paths,
            &plan_id,
            &run_id,
            request_id,
            "process_restart",
            "The application restarted before the active plan run completed.",
            workspace,
            evidence_refs,
        )?
        .is_some()
        {
            reconciled += 1;
        }
    }
    Ok(reconciled)
}

pub fn mark_interruption_checkpoint_failed(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    run_id: &str,
    failure_class: &str,
    failure_message: &str,
) -> std::io::Result<()> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(());
    };
    record.status = "interrupted".to_string();
    record.updated_at = chrono::Local::now().to_rfc3339();
    record.interruption = Some(PlanInterruptionState {
        checkpoint_id: String::new(),
        state: "checkpoint_failed".to_string(),
        created_at: record.updated_at.clone(),
        run_id: run_id.to_string(),
        failure_class: failure_class.to_string(),
        failure_message: failure_message.to_string(),
        plan_revision: record.revision,
    });
    record.active_run_id = None;
    record.active_request_id = None;
    record.run_started_at = None;
    record.last_heartbeat_at = Some(record.updated_at.clone());
    record.plan_run_evidence.clear();
    record.resume_validation = None;
    write_plan_record(paths, &record)
}

/// Record a decision (or lifecycle move) against a plan. Unknown plan -> no-op.
pub fn record_plan_transition(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    event: &str,
    note: Option<&str>,
) -> std::io::Result<()> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(());
    };
    let now = chrono::Local::now().to_rfc3339();
    record.status = event.to_string();
    if event == "implementing" {
        // A resume starts a new run. Do not leave the old ready checkpoint
        // attached to an implementing record; a later interruption must write
        // a fresh checkpoint for that run.
    record.interruption = None;
    record.active_run_id = None;
    record.active_request_id = None;
    record.run_started_at = None;
    record.last_heartbeat_at = None;
    record.plan_run_evidence.clear();
    record.resume_validation = None;
    } else if matches!(event, "complete" | "rejected" | "cancelled" | "timed_out") {
        // Terminal plans are never resumable. Clear the in-record marker so a
        // stale checkpoint file cannot be mistaken for a ready recovery point.
        record.interruption = None;
        record.active_run_id = None;
        record.active_request_id = None;
        record.run_started_at = None;
        record.last_heartbeat_at = None;
        record.plan_run_evidence.clear();
        record.resume_validation = None;
    }
    record.updated_at = now.clone();
    record.transitions.push(PlanTransition {
        at: now,
        event: event.to_string(),
        revision: record.revision,
        note: note.map(str::to_string),
    });
    write_plan_record(paths, &record)
}

/// Associate a live inference run with a plan. The fields are intentionally
/// durable so a later startup can reconcile a record whose process disappeared
/// before the normal finalizer ran.
pub fn start_plan_run(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    run_id: &str,
    request_id: &str,
    workspace_root: Option<&Path>,
) -> std::io::Result<()> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(());
    };
    let now = chrono::Local::now().to_rfc3339();
    if matches!(record.status.as_str(), "accepted" | "auto_accepted") {
        record.status = "implementing".to_string();
        record.transitions.push(PlanTransition {
            at: now.clone(),
            event: "implementing".to_string(),
            revision: record.revision,
            note: None,
        });
    }
    record.active_run_id = Some(run_id.to_string());
    record.active_request_id = Some(request_id.to_string());
    record.run_started_at = Some(now.clone());
    record.last_heartbeat_at = Some(now);
    if let Some(workspace_root) = workspace_root {
        record.workspace_root = Some(
            fs::canonicalize(workspace_root)
                .unwrap_or_else(|_| workspace_root.to_path_buf())
                .to_string_lossy()
                .replace('\\', "/"),
        );
    }
    record.plan_run_evidence.clear();
    record.resume_validation = None;
    record.updated_at = chrono::Local::now().to_rfc3339();
    write_plan_record(paths, &record)
}

/// Add bounded metadata for one completed tool call in the active plan run.
/// Exact output stays in the execution log and is recoverable by its tool-call
/// id; this sidecar is deliberately only a compact index. Failed calls are
/// retained too, because they are part of the evidence needed to explain why
/// the run stopped.
pub fn record_plan_run_evidence(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    request_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    status: &str,
    summary: &str,
) -> std::io::Result<bool> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(false);
    };
    if record.active_request_id.as_deref() != Some(request_id)
        || !matches!(
            record.status.as_str(),
            "accepted" | "auto_accepted" | "implementing" | "verifying_resume"
        )
    {
        return Ok(false);
    }
    if !record
        .plan_run_evidence
        .iter()
        .any(|entry| entry.tool_call_id == tool_call_id)
    {
        record.plan_run_evidence.push(PlanRunEvidence {
            tool_call_id: tool_call_id.to_string(),
            tool_name: tool_name.to_string(),
            status: status.to_string(),
            summary: summary.chars().take(600).collect(),
            terminal_event_id: Some(format!("toolExecuted:{tool_call_id}")),
        });
        const MAX_PLAN_RUN_EVIDENCE: usize = 64;
        if record.plan_run_evidence.len() > MAX_PLAN_RUN_EVIDENCE {
            let drop_count = record.plan_run_evidence.len() - MAX_PLAN_RUN_EVIDENCE;
            record.plan_run_evidence.drain(..drop_count);
        }
    }
    record.last_heartbeat_at = Some(chrono::Local::now().to_rfc3339());
    record.updated_at = chrono::Local::now().to_rfc3339();
    write_plan_record(paths, &record)?;
    Ok(true)
}

/// Add successful mutation paths to the active plan run. The path list is
/// bounded and normalized here so checkpoint creation never has to inspect an
/// unrelated working-tree listing to discover what this run touched.
pub fn record_plan_touched_paths(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    request_id: &str,
    touched_paths: &[String],
) -> std::io::Result<bool> {
    const MAX_PLAN_TOUCHED_PATHS: usize = 256;
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(false);
    };
    if record.active_request_id.as_deref() != Some(request_id)
        || !matches!(
            record.status.as_str(),
            "accepted" | "auto_accepted" | "implementing" | "verifying_resume"
        )
    {
        return Ok(false);
    }
    let root = record
        .resume_validation
        .as_ref()
        .map(|validation| Path::new(&validation.workspace.canonical_root).to_path_buf());
    let mut merged = record.touched_paths.clone();
    for path in touched_paths {
        let normalized = if let Some(root) = root.as_deref() {
            normalize_touched_path(root, path).unwrap_or_else(|| path.replace('\\', "/"))
        } else {
            path.replace('\\', "/")
        };
        if !normalized.is_empty() {
            merged.push(normalized);
        }
    }
    merged.sort();
    merged.dedup();
    if merged.len() > MAX_PLAN_TOUCHED_PATHS {
        record.touched_paths_omitted = true;
        merged.truncate(MAX_PLAN_TOUCHED_PATHS);
    }
    record.touched_paths = merged;
    record.last_heartbeat_at = Some(chrono::Local::now().to_rfc3339());
    record.updated_at = chrono::Local::now().to_rfc3339();
    write_plan_record(paths, &record)?;
    Ok(true)
}

/// Commit the verification pass and only then reopen ordinary implementation
/// tools. A model cannot manufacture this transition without at least one
/// durable read-only evidence entry for the current run.
pub fn persist_plan_resume_validation(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    request_id: &str,
    workspace: PlanWorkspaceIdentity,
    summary: &str,
) -> Result<PlanResumeValidation, String> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Err(format!("resume validation target plan is missing: {plan_id}"));
    };
    if record.status != "verifying_resume" {
        return Err(format!(
            "plan {plan_id} is not awaiting resume verification"
        ));
    }
    if record.active_request_id.as_deref() != Some(request_id) {
        return Err(format!(
            "resume validation request does not own plan {plan_id}"
        ));
    }
    if !record
        .plan_run_evidence
        .iter()
        .any(is_successful_resume_observation)
    {
        return Err(
            "resume validation requires at least one successful read-only evidence record"
                .to_string(),
        );
    }
    let summary = summary.trim();
    if summary.is_empty() {
        return Err("resume validation requires a non-empty summary".to_string());
    }
    let validation = PlanResumeValidation {
        validated_at: chrono::Local::now().to_rfc3339(),
        run_id: record
            .active_run_id
            .clone()
            .unwrap_or_else(|| request_id.to_string()),
        request_id: request_id.to_string(),
        workspace,
        evidence_refs: evidence_reference_ids(&record.plan_run_evidence),
        summary: summary.chars().take(2_000).collect(),
    };
    record.resume_validation = Some(validation.clone());
    record.status = "implementing".to_string();
    record.interruption = None;
    record.updated_at = validation.validated_at.clone();
    record.transitions.push(PlanTransition {
        at: validation.validated_at.clone(),
        event: "implementing".to_string(),
        revision: record.revision,
        note: Some("resume verification validated".to_string()),
    });
    write_plan_record(paths, &record).map_err(|error| error.to_string())?;
    Ok(validation)
}

/// Persist checklist progress. This is what makes a resume resume: without it a
/// restored plan knows its tasks but not which are finished.
pub fn persist_plan_tasks(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    tasks: &[PlanTask],
) -> std::io::Result<()> {
    let Some(mut record) = load_plan_record(paths, plan_id) else {
        return Ok(());
    };
    let prior_status = record.status.clone();
    record.tasks = tasks.to_vec();
    record.current_task_id = current_task_id(tasks);
    let now = chrono::Local::now().to_rfc3339();
    record.updated_at = now.clone();
    if prior_status == "accepted" || prior_status == "auto_accepted" {
        record.status = "implementing".to_string();
        record.transitions.push(PlanTransition {
            at: now.clone(),
            event: "implementing".to_string(),
            revision: record.revision,
            note: None,
        });
    }
    if !tasks.is_empty() && tasks.iter().all(|task| task.status.is_done()) {
        if let Some(session_id) = record.session_id.as_deref() {
            if let Err(err) = crate::sessions::ensure_parent_delegated_runs_terminal(paths, session_id) {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, format!("{err:?}")));
            }
        }
        record.status = "complete".to_string();
        record.interruption = None;
        record.active_run_id = None;
        record.active_request_id = None;
        record.run_started_at = None;
        record.last_heartbeat_at = None;
        record.plan_run_evidence.clear();
        record.resume_validation = None;
        record.transitions.push(PlanTransition {
            at: now,
            event: "complete".to_string(),
            revision: record.revision,
            note: None,
        });
    }
    write_plan_record(paths, &record)
}

/// Persist the post-implementation summary as `{plan_id}-summary.md/.json`.
pub fn persist_summary_artifact(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    request_id: &str,
    markdown: &str,
) -> std::io::Result<()> {
    persist_artifact(
        paths,
        &format!("{plan_id}-summary"),
        markdown,
        &json!({
            "kind": "summary",
            "planId": plan_id,
            "requestId": request_id,
            "createdAt": chrono::Local::now().to_rfc3339(),
        }),
    )
}

// ---------------------------------------------------------------------------
// Tauri command
// ---------------------------------------------------------------------------

/// Frontend Accept/Reject/Cancel for a pending plan (Artifacts tab bar — NOT
/// the permission prompt). `decision`: "accept" | "reject" | "cancel";
/// `note` carries the rejection feedback.
#[tauri::command]
pub fn plan_respond(
    app: tauri::AppHandle,
    pending_plans: tauri::State<'_, PendingPlanDecisions>,
    plan_id: String,
    decision: String,
    note: Option<String>,
    session_id: String,
    expected_revision: Option<u32>,
) -> Result<bool, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("a named session is required for plan decisions".to_string());
    }
    let decision = match decision.as_str() {
        "accept" => PlanDecision::Accepted,
        "reject" => PlanDecision::Rejected { note },
        "cancel" => PlanDecision::Cancelled,
        other => return Err(format!("unknown plan decision: {other}")),
    };
    match pending_plans.respond_for_session_revision(&plan_id, session_id, expected_revision, decision) {
        PlanRespondOutcome::Resolved(_) => {
            crate::messaging_delivery::notify_status(&app, session_id, &format!("plan-resolved:{plan_id}:{expected_revision:?}"),
                "The plan decision was resolved. Use /status for the owning session's current state.");
            Ok(true)
        }
        PlanRespondOutcome::AlreadyResolved | PlanRespondOutcome::Unknown => Ok(false),
    }
}

/// A plan currently parked at the acceptance gate, plus its persisted markdown.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPlanSnapshot {
    pub plan_id: String,
    pub session_id: Option<String>,
    pub request_id: Option<String>,
    pub revision: u32,
    pub created_at: String,
    pub markdown: String,
}

/// Return the most recent plan awaiting acceptance (or None). The renderer
/// calls this on boot/subscribe so a `planArtifactCreated` event that fired
/// before any listener existed still surfaces an acceptance UI.
#[tauri::command]
pub fn plan_pending(
    pending_plans: tauri::State<'_, PendingPlanDecisions>,
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_id: String,
) -> Result<Option<PendingPlanSnapshot>, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(None);
    }
    let mut metas = pending_plans.pending_metas();
    metas.retain(|meta| meta.session_id.as_deref() == Some(session_id));
    metas.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let Some(meta) = metas.pop() else {
        return Ok(None);
    };
    let markdown = fs::read_to_string(plans_dir(&paths).join(format!("{}.md", meta.plan_id)))
        .unwrap_or_default();
    Ok(Some(PendingPlanSnapshot {
        plan_id: meta.plan_id,
        session_id: meta.session_id,
        request_id: meta.request_id,
        revision: meta.revision,
        created_at: meta.created_at,
        markdown,
    }))
}

/// A durable plan restored from disk, with everything the Artifacts tab needs
/// to render and (when interrupted) resume it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRecordSnapshot {
    pub plan_id: String,
    pub title: String,
    pub artifact_path: String,
    pub session_id: Option<String>,
    pub request_id: Option<String>,
    pub revision: u32,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub markdown: String,
    pub tasks: Vec<PlanTask>,
    pub current_task_id: Option<String>,
    pub transitions: Vec<PlanTransition>,
    pub last_event_seq: u64,
    pub interruption: Option<PlanInterruptionState>,
    /// Derived at load: unfinished on disk and not live in this process.
    pub interrupted: bool,
}

/// Collect this session's durable plans, newest first.
///
/// Sidecars without a `sessionId` are v1 records written before the field
/// existed. They belong to no session, so they are skipped — attaching them to
/// whichever session happened to ask would be a guess presented as history.
pub fn session_plan_records(
    paths: &CodeDwellerPaths,
    session_id: &str,
    is_live: impl Fn(&str) -> bool,
) -> Vec<PlanRecordSnapshot> {
    let Ok(entries) = fs::read_dir(plans_dir(paths)) else {
        return Vec::new();
    };
    let mut snapshots: Vec<PlanRecordSnapshot> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            let path = entry.path();
            let plan_id = path
                .file_stem()
                .and_then(|stem| stem.to_str())?;
            let record = load_plan_record(paths, plan_id)?;
            if record.kind != "plan" || record.session_id.as_deref() != Some(session_id) {
                return None;
            }
            let markdown = fs::read_to_string(
                plans_dir(paths).join(format!("{}.r{}.md", record.plan_id, record.revision)),
            )
            .or_else(|_| {
                fs::read_to_string(plans_dir(paths).join(format!("{}.md", record.plan_id)))
            })
            .unwrap_or_default();
            let interrupted = record.is_interrupted(is_live(&record.plan_id))
                && load_interruption_checkpoint(paths, &record.plan_id).is_some_and(|checkpoint| {
                    checkpoint.plan_id == record.plan_id
                        && checkpoint.session_id.as_deref() == record.session_id.as_deref()
                        && checkpoint.plan_revision == record.revision
                        && record.interruption.as_ref().is_some_and(|state| {
                            state.checkpoint_id == checkpoint.checkpoint_id
                                && state.plan_revision == checkpoint.plan_revision
                        })
                });
            Some(PlanRecordSnapshot {
                plan_id: record.plan_id,
                title: record.title,
                artifact_path: record.artifact_path,
                session_id: record.session_id,
                request_id: record.request_id,
                revision: record.revision,
                status: record.status,
                created_at: record.created_at,
                updated_at: record.updated_at,
                markdown,
                tasks: record.tasks,
                current_task_id: record.current_task_id,
                transitions: record.transitions,
                last_event_seq: record.last_event_seq,
                interruption: record.interruption,
                interrupted,
            })
        })
        .collect();
    snapshots.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    snapshots
}

/// Resolve the plan owned by one terminal generation without crossing session
/// boundaries. A resume run supplies the explicit plan ID because its new
/// request ID is different from the original plan record's request ID.
pub fn find_plan_for_request(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
    preferred_plan_id: Option<&str>,
) -> Option<String> {
    if let Some(plan_id) = preferred_plan_id {
        if let Some(record) = load_plan_record(paths, plan_id) {
            if record.session_id.as_deref() == Some(session_id)
                && !matches!(record.status.as_str(), "complete" | "rejected" | "cancelled")
            {
                return Some(plan_id.to_string());
            }
        }
    }
    session_plan_records(paths, session_id, |_| false)
        .into_iter()
                .find(|record| {
            record.request_id.as_deref() == Some(request_id)
                && matches!(
                    record.status.as_str(),
                    "awaiting_acceptance"
                        | "accepted"
                        | "auto_accepted"
                        | "implementing"
                        | "verifying_resume"
                )
        })
        .map(|record| record.plan_id)
}

/// Durable plans for a session — the restart recovery path. Unlike
/// `plan_pending`, which only reads in-memory state and so covers a late
/// subscriber within one process lifetime, this reads what is on disk.
#[tauri::command]
pub fn plans_for_session(
    session_id: String,
    pending_plans: tauri::State<'_, PendingPlanDecisions>,
    task_registry: tauri::State<'_, PlanTaskRegistry>,
    inference: tauri::State<'_, crate::inference::InferenceState>,
    paths: tauri::State<'_, CodeDwellerPaths>,
) -> Result<Vec<PlanRecordSnapshot>, String> {
    let active_request_ids: HashSet<String> = crate::inference::active_inference_runs(inference.inner())
        .into_iter()
        .map(|run| run.request_id)
        .collect();
    let live: HashSet<String> = pending_plans
        .pending_metas()
        .into_iter()
        .map(|meta| meta.plan_id)
        .chain(task_registry.active_plan_ids_for_requests(&active_request_ids))
        .collect();
    reconcile_stale_plan_runs_with_live(&paths, &paths.source_root, &live)
        .map_err(|error| format!("reconcile stale plan runs during hydration: {error}"))?;
    Ok(session_plan_records(&paths, &session_id, |plan_id| {
        live.contains(plan_id)
    }))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn a_stale_plan_revision_does_not_release_the_current_waiter() {
        let pending = super::PendingPlanDecisions::default();
        let mut receiver = pending.register(super::PendingPlanDecisionMeta {
            plan_id: "review-plan".into(), session_id: Some("owner".into()), request_id: Some("generation".into()), revision: 2, created_at: "now".into(),
        });
        assert_eq!(pending.respond_for_session_revision("review-plan", "owner", Some(1), super::PlanDecision::Accepted), super::PlanRespondOutcome::Unknown);
        assert!(receiver.try_recv().is_err());
        assert_eq!(pending.respond_for_session_revision("review-plan", "other", Some(2), super::PlanDecision::Accepted), super::PlanRespondOutcome::Unknown);
        assert!(matches!(pending.respond_for_session_revision("review-plan", "owner", Some(2), super::PlanDecision::Accepted), super::PlanRespondOutcome::Resolved(_)));
        assert_eq!(receiver.await.unwrap(), super::PlanDecision::Accepted);
    }
    use super::*;
    use std::sync::Arc;

    fn record_paths() -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-plan-gate-{}", uuid::Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".into(), root);
        paths.ensure_directories().unwrap();
        paths
    }

    fn plan_task(id: &str, status: &str) -> PlanTask {
        PlanTask {
            id: id.to_string(),
            label: format!("do {id}"),
            status: PlanTaskStatus::parse(status)
                .unwrap_or_else(|| PlanTaskStatus::Unknown(status.to_string())),
        }
    }

    const SAMPLE_PLAN: &str = "## Goal\ng\n## Tasks\n- [ ] first\n- [ ] second\n";

    #[test]
    fn plan_record_round_trips_with_tasks_and_audit_trail() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-a", Some("sess-1"), "req-1", 1, true, SAMPLE_PLAN)
            .unwrap();
        let record = load_plan_record(&paths, "plan-a").expect("record written");
        assert_eq!(record.schema_version, PLAN_RECORD_SCHEMA_VERSION);
        assert_eq!(record.session_id.as_deref(), Some("sess-1"));
        assert_eq!(record.status, "awaiting_acceptance");
        assert_eq!(record.tasks.len(), 2);
        // Nothing started yet, so the position is the first pending task.
        assert_eq!(record.current_task_id.as_deref(), Some("task-1"));
        assert_eq!(record.transitions.len(), 1);
        assert_eq!(record.transitions[0].event, "created");

        record_plan_transition(&paths, "plan-a", "rejected", Some("too vague")).unwrap();
        record_plan_transition(&paths, "plan-a", "accepted", None).unwrap();
        let record = load_plan_record(&paths, "plan-a").unwrap();
        assert_eq!(record.status, "accepted");
        let trail: Vec<&str> = record
            .transitions
            .iter()
            .map(|entry| entry.event.as_str())
            .collect();
        assert_eq!(trail, vec!["created", "rejected", "accepted"]);
        assert_eq!(record.transitions[1].note.as_deref(), Some("too vague"));
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn checklist_position_is_durable_so_a_resume_does_not_redo_work() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-b", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        persist_plan_tasks(
            &paths,
            "plan-b",
            &[plan_task("task-1", "done"), plan_task("task-2", "in_progress")],
        )
        .unwrap();
        let record = load_plan_record(&paths, "plan-b").unwrap();
        assert_eq!(record.current_task_id.as_deref(), Some("task-2"));
        assert_eq!(record.status, "implementing");
        assert_eq!(
            record.transitions.last().map(|entry| entry.event.as_str()),
            Some("implementing")
        );
        // Everything done flips the record terminal without a separate call.
        persist_plan_tasks(
            &paths,
            "plan-b",
            &[plan_task("task-1", "done"), plan_task("task-2", "done")],
        )
        .unwrap();
        let record = load_plan_record(&paths, "plan-b").unwrap();
        assert_eq!(record.status, "complete");
        assert_eq!(record.current_task_id, None);
        assert_eq!(
            record.transitions.last().map(|entry| entry.event.as_str()),
            Some("complete")
        );
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn legacy_plan_migration_fills_provenance_and_preserves_unknown_task_status() {
        let paths = record_paths();
        fs::create_dir_all(plans_dir(&paths)).unwrap();
        fs::write(
            plans_dir(&paths).join("plan-legacy.md"),
            "# Legacy Evidence Plan\n\n## Tasks\n- [ ] keep this\n",
        )
        .unwrap();
        fs::write(
            plans_dir(&paths).join("plan-legacy.json"),
            serde_json::to_vec(&json!({
                "kind": "plan",
                "planId": "plan-legacy",
                "sessionId": "sess-legacy",
                "revision": 1,
                "status": "implementing",
                "createdAt": "2026-01-01T00:00:00Z",
                "tasks": [{ "id": "task-1", "label": "legacy", "status": "paused_by_old_runtime" }]
            }))
            .unwrap(),
        )
        .unwrap();

        let record = load_plan_record(&paths, "plan-legacy").expect("legacy record loads");
        assert_eq!(record.schema_version, PLAN_RECORD_SCHEMA_VERSION);
        assert_eq!(record.title, "Legacy Evidence Plan");
        assert_eq!(record.artifact_path, "plans/plan-legacy.md");
        assert_eq!(record.tasks[0].status, PlanTaskStatus::Unknown("paused_by_old_runtime".to_string()));
        assert_eq!(PlanTaskStatus::parse("blocked"), Some(PlanTaskStatus::Blocked));
        assert_eq!(PlanTaskStatus::parse("error"), Some(PlanTaskStatus::Error));
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn drifted_resume_requires_durable_read_only_validation_before_implementing() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-verify", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        record_plan_transition(
            &paths,
            "plan-verify",
            "verifying_resume",
            Some("workspace drift requires verification"),
        )
        .unwrap();
        start_plan_run(&paths, "plan-verify", "run-2", "req-2", None).unwrap();
        let workspace = PlanWorkspaceIdentity {
            canonical_root: "C:/workspace".to_string(),
            git_head: None,
            status_digest: "digest".to_string(),
            touched_files: Vec::new(),
            touched_files_omitted: false,
        };
        assert!(persist_plan_resume_validation(
            &paths,
            "plan-verify",
            "req-2",
            workspace.clone(),
            "nothing checked yet",
        )
        .is_err());
        record_plan_run_evidence(
            &paths,
            "plan-verify",
            "req-2",
            "call-read-1",
            "read_file",
            "succeeded",
            "read current file",
        )
        .unwrap();
        let validation = persist_plan_resume_validation(
            &paths,
            "plan-verify",
            "req-2",
            workspace,
            "inspected the current file and confirmed the partial work",
        )
        .unwrap();
        let record = load_plan_record(&paths, "plan-verify").unwrap();
        assert_eq!(record.status, "implementing");
        assert_eq!(record.resume_validation, Some(validation));
        assert!(record.interruption.is_none());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn resume_validation_rejects_only_failed_observations() {
        let paths = record_paths();
        persist_plan_artifact(
            &paths,
            "plan-failed-observation",
            Some("sess-1"),
            "req-1",
            1,
            false,
            SAMPLE_PLAN,
        )
        .unwrap();
        record_plan_transition(
            &paths,
            "plan-failed-observation",
            "verifying_resume",
            Some("workspace drift requires verification"),
        )
        .unwrap();
        start_plan_run(&paths, "plan-failed-observation", "run-1", "req-1", None).unwrap();
        record_plan_run_evidence(
            &paths,
            "plan-failed-observation",
            "req-1",
            "call-failed-1",
            "read_file",
            "error",
            "read failed",
        )
        .unwrap();

        let workspace = PlanWorkspaceIdentity {
            canonical_root: "C:/workspace".to_string(),
            git_head: None,
            status_digest: "digest".to_string(),
            touched_files: Vec::new(),
            touched_files_omitted: false,
        };
        let error = persist_plan_resume_validation(
            &paths,
            "plan-failed-observation",
            "req-1",
            workspace,
            "the observation failed",
        )
        .expect_err("failed observations must not unlock implementation");
        assert!(error.contains("successful read-only evidence"));
        assert_eq!(
            load_plan_record(&paths, "plan-failed-observation")
                .unwrap()
                .status,
            "verifying_resume"
        );
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn active_run_persists_workspace_root_for_restart_reconciliation() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-root", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        start_plan_run(
            &paths,
            "plan-root",
            "run-1",
            "req-1",
            Some(Path::new("E:/outside/workspace")),
        )
        .unwrap();

        assert_eq!(reconcile_stale_plan_runs(&paths, &paths.source_root).unwrap(), 1);
        let checkpoint = load_interruption_checkpoint(&paths, "plan-root")
            .expect("restart reconciliation writes a checkpoint");
        assert_eq!(
            checkpoint.workspace.canonical_root,
            "E:/outside/workspace"
        );
        let record = load_plan_record(&paths, "plan-root").unwrap();
        assert_eq!(record.status, "interrupted");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn startup_reconciles_stale_active_plan_once_and_preserves_checklist_position() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-restart", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        record_plan_transition(&paths, "plan-restart", "implementing", None).unwrap();
        start_plan_run(&paths, "plan-restart", "run-1", "req-1", None).unwrap();
        let first = reconcile_stale_plan_runs(&paths, &paths.source_root).unwrap();
        assert_eq!(first, 1);
        let record = load_plan_record(&paths, "plan-restart").unwrap();
        assert_eq!(record.status, "interrupted");
        assert_eq!(record.tasks[0].status, PlanTaskStatus::Pending);
        assert_eq!(
            record.interruption.as_ref().map(|state| state.failure_class.as_str()),
            Some("process_restart")
        );
        assert!(load_interruption_checkpoint(&paths, "plan-restart").is_some());
        let second = reconcile_stale_plan_runs(&paths, &paths.source_root).unwrap();
        assert_eq!(second, 0, "the same startup reconciliation must be idempotent");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn hydration_reconciliation_skips_a_plan_owned_by_a_live_registry() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-live", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        record_plan_transition(&paths, "plan-live", "implementing", None).unwrap();
        start_plan_run(&paths, "plan-live", "run-1", "req-1", None).unwrap();
        let live = HashSet::from(["plan-live".to_string()]);
        assert_eq!(
            reconcile_stale_plan_runs_with_live(&paths, &paths.source_root, &live).unwrap(),
            0
        );
        assert_eq!(load_plan_record(&paths, "plan-live").unwrap().status, "implementing");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn plan_event_sequence_is_durable_and_monotonic() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-seq", Some("sess-1"), "req-1", 1, true, SAMPLE_PLAN)
            .unwrap();
        assert_eq!(next_plan_event_seq(&paths, "plan-seq").unwrap(), 1);
        assert_eq!(next_plan_event_seq(&paths, "plan-seq").unwrap(), 2);
        assert_eq!(load_plan_record(&paths, "plan-seq").unwrap().last_event_seq, 2);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn non_git_identity_records_only_run_touched_files() {
        let root = std::env::temp_dir().join(format!("cd-plan-workspace-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("touched.txt"), "changed").unwrap();
        fs::write(root.join("unrelated.txt"), "unrelated").unwrap();
        let identity = capture_workspace_identity_for_paths(
            &root,
            &["touched.txt".to_string()],
        );
        assert_eq!(identity.git_head, None);
        assert_eq!(identity.touched_files.len(), 1);
        assert_eq!(identity.touched_files[0].path, "touched.txt");
        assert!(!identity.touched_files_omitted);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_identity_neutralizes_repository_fsmonitor_without_executing_it() {
        let root = std::env::temp_dir().join(format!("cd-plan-git-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            command.env_clear();
            for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR", "USERPROFILE", "HOME"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            let output = command
                .env(
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_ATTR_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_PAGER", "cat")
                .env("GIT_EDITOR", "false")
                .env("GCM_INTERACTIVE", "Never")
                .arg("-c")
                .arg("maintenance.auto=0")
                .arg("-c")
                .arg("gc.auto=0")
                .arg("-c")
                .arg("core.fsmonitor=false")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &root, &[("user.email", "test@example.com"), ("user.name", "Code Dweller Test")],
            |key, value| { git(&["config", key, value]); },
        );
        fs::write(root.join("tracked.txt"), "tracked\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let write_fsmonitor_config = |value: &str| {
            let path = root.join(".git").join("config");
            let source = fs::read_to_string(&path).unwrap();
            let mut output = String::new();
            let mut in_core = false;
            let mut wrote = false;
            for line in source.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with('[') {
                    if in_core && !wrote {
                        output.push_str(&format!("\tfsmonitor = {value}\n"));
                        wrote = true;
                    }
                    in_core = trimmed.eq_ignore_ascii_case("[core]");
                }
                if in_core
                    && trimmed
                        .split_once('=')
                        .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("fsmonitor"))
                {
                    if !wrote {
                        output.push_str(&format!("\tfsmonitor = {value}\n"));
                        wrote = true;
                    }
                    continue;
                }
                output.push_str(line);
                output.push('\n');
            }
            if in_core && !wrote {
                output.push_str(&format!("\tfsmonitor = {value}\n"));
                wrote = true;
            }
            if !wrote {
                output.push_str(&format!("\n[core]\n\tfsmonitor = {value}\n"));
            }
            fs::write(path, output).unwrap();
        };

        let install_fsmonitor = |name: &str| {
            let marker = root.join(format!("{name}-fired.txt"));
            let script = root.join(format!("{name}-fsmonitor"));
            let marker_for_shell = crate::paths::strip_windows_verbatim_prefix(marker.clone())
                .to_string_lossy()
                .replace('\\', "/");
            fs::write(
                &script,
                format!("#!/bin/sh\nprintf fired > \"{marker_for_shell}\"\nprintf /\n"),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let script_for_git = crate::paths::strip_windows_verbatim_prefix(script)
                .to_string_lossy()
                .replace('\\', "/");
            write_fsmonitor_config(&script_for_git);
            marker
        };

        let status_marker = install_fsmonitor("status");
        let status_text = git_status_text(&root);
        assert!(
            !status_marker.exists(),
            "workspace status executed repository fsmonitor"
        );

        // Use a separate marker for the HEAD probe. This prevents a delayed
        // process from the preceding status command from being misattributed
        // to rev-parse when the full test suite is heavily loaded.
        let head_marker = install_fsmonitor("head");
        assert!(
            !head_marker.exists(),
            "configuring the HEAD-probe fsmonitor unexpectedly executed it"
        );
        assert!(
            !status_marker.exists(),
            "reconfiguring core.fsmonitor executed the previously configured status probe"
        );
        let identity = capture_workspace_identity_for_paths_with_status(
            &root,
            &["tracked.txt".to_string()],
            &status_text,
        );
        assert!(
            !head_marker.exists(),
            "workspace HEAD probe executed repository fsmonitor"
        );
        assert!(
            !status_marker.exists(),
            "workspace status fsmonitor executed after the status command returned"
        );
        assert!(
            identity.git_head.is_some(),
            "neutralized fsmonitor must not suppress Git identity"
        );
        let mut status_lines = status_text
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        status_lines.sort();
        assert_eq!(identity.status_digest, sha256_text(&status_lines.join("\n")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unfinished_plan_gets_an_idempotent_interruption_checkpoint() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-interrupt", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        record_plan_transition(&paths, "plan-interrupt", "implementing", None).unwrap();
        start_plan_run(&paths, "plan-interrupt", "run-1", "req-1", None).unwrap();
        record_plan_run_evidence(
            &paths,
            "plan-interrupt",
            "req-1",
            "call-1",
            "read_file",
            "success",
            "bounded read of the current file",
        )
        .unwrap();
        let workspace = PlanWorkspaceIdentity {
            canonical_root: "E:/workspace".to_string(),
            git_head: Some("abc123".to_string()),
            status_digest: "status-1".to_string(),
            touched_files: Vec::new(),
            touched_files_omitted: false,
        };
        let first = persist_interruption_checkpoint(
            &paths,
            "plan-interrupt",
            "run-1",
            "req-1",
            "context_overflow",
            "context window exceeded",
            workspace.clone(),
            vec!["tool-1".to_string()],
        )
        .unwrap()
        .expect("unfinished plan is resumable");
        let second = persist_interruption_checkpoint(
            &paths,
            "plan-interrupt",
            "run-1",
            "req-1",
            "context_overflow",
            "context window exceeded",
            workspace,
            vec!["tool-1".to_string()],
        )
        .unwrap()
        .expect("duplicate terminal signal returns the checkpoint");
        assert_eq!(first.checkpoint_id, second.checkpoint_id);
        assert_eq!(first.evidence_refs, vec!["toolExecuted:call-1"]);
        assert_eq!(first.evidence[0].tool_call_id, "call-1");
        assert_eq!(first.evidence[0].terminal_event_id.as_deref(), Some("toolExecuted:call-1"));
        let record = load_plan_record(&paths, "plan-interrupt").unwrap();
        assert_eq!(record.status, "interrupted");
        assert_eq!(record.interruption.as_ref().unwrap().state, "ready");
        assert!(session_plan_records(&paths, "sess-1", |_| false)[0].interrupted);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn plan_lookup_for_terminal_run_is_session_scoped() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-owned", Some("sess-1"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        persist_plan_artifact(&paths, "plan-other", Some("sess-2"), "req-1", 1, false, SAMPLE_PLAN)
            .unwrap();
        assert_eq!(find_plan_for_request(&paths, "sess-1", "req-1", None).as_deref(), Some("plan-owned"));
        assert_eq!(find_plan_for_request(&paths, "sess-2", "req-1", None).as_deref(), Some("plan-other"));
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn every_revision_keeps_its_own_markdown() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-c", Some("sess-1"), "req-1", 1, true, "## Tasks\n- [ ] one\n")
            .unwrap();
        persist_plan_artifact(&paths, "plan-c", Some("sess-1"), "req-1", 2, true, "## Tasks\n- [ ] two\n")
            .unwrap();
        // The superseded revision is still readable next to its replacement —
        // an audit trail that only kept the survivor would not be one.
        assert!(plan_markdown(&paths, "plan-c", 1).contains("one"));
        assert!(plan_markdown(&paths, "plan-c", 2).contains("two"));
        let record = load_plan_record(&paths, "plan-c").unwrap();
        assert_eq!(record.revision, 2);
        assert_eq!(record.transitions.len(), 2);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn session_plans_are_scoped_and_interruption_requires_a_checkpoint() {
        let paths = record_paths();
        persist_plan_artifact(&paths, "plan-mine", Some("sess-1"), "req-1", 1, true, SAMPLE_PLAN)
            .unwrap();
        persist_plan_artifact(&paths, "plan-theirs", Some("sess-2"), "req-2", 1, true, SAMPLE_PLAN)
            .unwrap();
        // A v1 sidecar: no sessionId, so it belongs to nobody rather than being
        // attached to whichever session happened to ask.
        fs::write(
            plans_dir(&paths).join("plan-legacy.json"),
            r#"{"kind":"plan","planId":"plan-legacy","requestId":"r","revision":1,"status":"","createdAt":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();

        let before_checkpoint = session_plan_records(&paths, "sess-1", |_| false);
        assert_eq!(before_checkpoint.len(), 1);
        assert_eq!(before_checkpoint[0].plan_id, "plan-mine");
        assert_eq!(before_checkpoint[0].session_id.as_deref(), Some("sess-1"));
        assert!(!before_checkpoint[0].interrupted, "an unfinished record is not interrupted by inference");
        assert_eq!(before_checkpoint[0].tasks.len(), 2);

        persist_interruption_checkpoint(
            &paths,
            "plan-mine",
            "run-1",
            "req-1",
            "context_overflow",
            "context window exceeded",
            PlanWorkspaceIdentity {
                canonical_root: "E:/workspace".to_string(),
                git_head: None,
                status_digest: "status-1".to_string(),
                touched_files: Vec::new(),
                touched_files_omitted: false,
            },
            Vec::new(),
        )
        .unwrap();
        let interrupted = session_plan_records(&paths, "sess-1", |_| true);
        assert!(interrupted[0].interrupted, "the explicit checkpoint marks the plan interrupted");

        // A terminal plan is never interrupted, live or not.
        record_plan_transition(&paths, "plan-mine", "complete", None).unwrap();
        let done = session_plan_records(&paths, "sess-1", |_| false);
        assert!(!done[0].interrupted);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn resume_instruction_names_finished_work_and_the_next_task() {
        let checkpoint = PlanInterruptionCheckpoint {
            schema_version: PLAN_CHECKPOINT_SCHEMA_VERSION,
            checkpoint_id: "chk-1".to_string(),
            session_id: Some("sess-1".to_string()),
            plan_id: "plan-1".to_string(),
            plan_revision: 1,
            run_id: "run-1".to_string(),
            request_id: "req-1".to_string(),
            interrupted_at: "2026-08-02T00:00:00Z".to_string(),
            failure_class: "transport_stop".to_string(),
            failure_message: "connection dropped".to_string(),
            completed_task_ids: vec!["task-1".to_string()],
            in_progress_task_ids: Vec::new(),
            remaining_task_ids: vec!["task-2".to_string(), "task-3".to_string()],
            current_task_id: Some("task-2".to_string()),
            workspace: PlanWorkspaceIdentity {
                canonical_root: "e:/repo".to_string(),
                git_head: Some("abc1234".to_string()),
                status_digest: "digest".to_string(),
                touched_files: Vec::new(),
                touched_files_omitted: false,
            },
            evidence_refs: Vec::new(),
            evidence: Vec::new(),
        };
        let content = plan_resume_package_instruction(&checkpoint, "workspace_match")["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(content.contains("task-1 (DONE; do not redo)"), "{content}");
        assert!(content.contains("Current task: task-2"), "{content}");
        // Re-planning and replaying the failed request are the two failure
        // modes this instruction exists to prevent.
        assert!(content.contains("do not re-plan"), "{content}");
        assert!(content.contains("Do not replay the failed request"), "{content}");
    }

    fn meta(plan_id: &str, request_id: Option<&str>, revision: u32) -> PendingPlanDecisionMeta {
        PendingPlanDecisionMeta {
            plan_id: plan_id.to_string(),
            session_id: Some("sess-1".to_string()),
            request_id: request_id.map(str::to_string),
            revision,
            created_at: "2026-07-05T00:00:00Z".to_string(),
        }
    }

    #[tokio::test]
    async fn waiter_stays_pending_until_respond() {
        let registry = Arc::new(PendingPlanDecisions::default());
        let receiver = registry.register(meta("plan-1", Some("req-1"), 1));
        let task_registry = registry.clone();
        let handle = tokio::spawn(async move {
            await_plan_decision(&task_registry, "plan-1", receiver, Duration::from_secs(30)).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_finished(), "waiter resolved before respond");
        assert_eq!(
            registry.respond("plan-1", PlanDecision::Accepted),
            PlanRespondOutcome::Resolved(PlanDecision::Accepted)
        );
        assert_eq!(handle.await.unwrap(), PlanDecision::Accepted);
        assert_eq!(registry.pending_count(), 0);
    }

    #[tokio::test]
    async fn reject_carries_the_note() {
        let registry = PendingPlanDecisions::default();
        let receiver = registry.register(meta("plan-2", Some("req-2"), 1));
        registry.respond(
            "plan-2",
            PlanDecision::Rejected {
                note: Some("split phase 2".to_string()),
            },
        );
        match receiver.await.unwrap() {
            PlanDecision::Rejected { note } => assert_eq!(note.as_deref(), Some("split phase 2")),
            other => panic!("expected rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_scoped_plan_response_rejects_wrong_owner() {
        let registry = PendingPlanDecisions::default();
        let receiver = registry.register(meta("plan-owner", Some("req"), 1));
        assert_eq!(
            registry.respond_for_session("plan-owner", "sess-other", PlanDecision::Accepted),
            PlanRespondOutcome::Unknown
        );
        assert_eq!(registry.pending_count(), 1);
        assert_eq!(
            registry.respond_for_session("plan-owner", "sess-1", PlanDecision::Accepted),
            PlanRespondOutcome::Resolved(PlanDecision::Accepted)
        );
        assert_eq!(receiver.await.unwrap(), PlanDecision::Accepted);
    }

    #[tokio::test]
    async fn cancel_request_resolves_matching_waiters_only() {
        let registry = PendingPlanDecisions::default();
        let a = registry.register(meta("plan-a", Some("gen-1"), 1));
        let b = registry.register(meta("plan-b", Some("gen-2"), 1));
        assert_eq!(registry.cancel_request("gen-1"), 1);
        assert_eq!(a.await.unwrap(), PlanDecision::Cancelled);
        assert_eq!(registry.pending_count(), 1);
        drop(b);
    }

    #[tokio::test]
    async fn timeout_resolves_as_timeout_and_cleans_up() {
        let registry = PendingPlanDecisions::default();
        let receiver = registry.register(meta("plan-t", Some("req-t"), 1));
        let decision =
            await_plan_decision(&registry, "plan-t", receiver, Duration::from_millis(20)).await;
        assert_eq!(decision, PlanDecision::Timeout);
        assert_eq!(registry.pending_count(), 0);
    }

    #[test]
    fn unknown_plan_id_is_reported() {
        let registry = PendingPlanDecisions::default();
        let _live = registry.register(meta("plan-live", Some("req"), 1));
        assert_eq!(
            registry.respond("plan-missing", PlanDecision::Accepted),
            PlanRespondOutcome::Unknown
        );
        assert_eq!(registry.pending_count(), 1);
    }

    #[test]
    fn parses_tasks_section_checklist() {
        let markdown = "## Goal\nDo it.\n\n## Approach\n- not a task\n\n## Tasks\n- [ ] First step\n- [ ] Second step\n- [x] Pre-done step\n\n## Notes\n- [ ] stray checklist outside tasks\n";
        let tasks = parse_plan_tasks(markdown);
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].id, "task-1");
        assert_eq!(tasks[0].label, "First step");
        assert_eq!(tasks[0].status, PlanTaskStatus::Pending);
        assert_eq!(tasks[2].label, "Pre-done step");
    }

    #[test]
    fn falls_back_to_any_checklist_without_tasks_heading() {
        let markdown = "Plan:\n- [ ] alpha\n- [ ] beta\n";
        let tasks = parse_plan_tasks(markdown);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[1].label, "beta");
    }

    #[test]
    fn no_checklist_yields_empty_list() {
        assert!(parse_plan_tasks("## Goal\njust prose\n").is_empty());
    }

    #[test]
    fn instruction_builders_are_user_role_and_carry_feedback() {
        for directive in [
            plan_instruction(),
            plan_checklist_repair_instruction(),
            plan_accepted_instruction(),
            plan_task_reconcile_instruction(&[PlanTask {
                id: "task-1".to_string(),
                label: "Finish it".to_string(),
                status: PlanTaskStatus::Pending,
            }]),
            review_instruction(),
            summary_instruction(),
        ] {
            assert_eq!(directive["role"], "user");
            assert!(!directive["content"].as_str().unwrap().is_empty());
        }
        let revision = plan_revision_instruction(Some("use fewer files"), 2);
        assert!(revision["content"]
            .as_str()
            .unwrap()
            .contains("use fewer files"));
        assert!(revision["content"].as_str().unwrap().contains("revision 2"));
    }

    fn task(id: &str, status: &str) -> PlanTask {
        PlanTask {
            id: id.to_string(),
            label: format!("label {id}"),
            status: PlanTaskStatus::parse(status)
                .unwrap_or_else(|| PlanTaskStatus::Unknown(status.to_string())),
        }
    }

    #[test]
    fn task_registry_rejects_duplicate_task_ids_at_registration() {
        let registry = PlanTaskRegistry::default();
        let duplicate = vec![task("task-1", "pending"), task("task-1", "pending")];
        assert!(registry
            .register("plan-dup".to_string(), "req".to_string(), duplicate)
            .is_err());
    }

    #[test]
    fn task_registry_only_reports_checklists_owned_by_live_requests() {
        let registry = PlanTaskRegistry::default();
        registry
            .register(
                "plan-live".to_string(),
                "request-live".to_string(),
                vec![task("task-1", "pending")],
            )
            .unwrap();
        let no_live_requests = HashSet::new();
        assert!(registry
            .active_plan_ids_for_requests(&no_live_requests)
            .is_empty());

        let live_requests = HashSet::from(["request-live".to_string()]);
        assert_eq!(
            registry.active_plan_ids_for_requests(&live_requests),
            vec!["plan-live".to_string()]
        );
    }

    #[test]
    fn task_registry_rejects_unknown_and_duplicate_updates() {
        let registry = PlanTaskRegistry::default();
        registry
            .register(
                "plan-1".to_string(),
                "req-1".to_string(),
                vec![task("task-1", "pending"), task("task-2", "pending")],
            )
            .unwrap();
        assert!(registry
            .apply_updates("plan-1", &[("task-99".to_string(), "done".to_string())])
            .is_err());
        assert!(registry
            .apply_updates(
                "plan-1",
                &[
                    ("task-1".to_string(), "done".to_string()),
                    ("task-1".to_string(), "in_progress".to_string()),
                ],
            )
            .is_err());
        assert_eq!(
            registry
                .snapshot("plan-1")
                .iter()
                .filter(|entry| entry.status.is_done())
                .count(),
            0
        );
    }

    #[test]
    fn task_registry_remaining_blocks_until_all_done() {
        let registry = PlanTaskRegistry::default();
        registry
            .register(
                "plan-2".to_string(),
                "req-2".to_string(),
                vec![task("task-1", "pending"), task("task-2", "pending")],
            )
            .unwrap();
        assert_eq!(registry.remaining("plan-2").unwrap().len(), 2);
        registry
            .apply_updates("plan-2", &[("task-1".to_string(), "done".to_string())])
            .unwrap();
        assert_eq!(registry.remaining("plan-2").unwrap().len(), 1);
        registry
            .apply_updates("plan-2", &[("task-2".to_string(), "done".to_string())])
            .unwrap();
        assert!(registry.remaining("plan-2").unwrap().is_empty());
    }

    /// TEST 2 — Real production plan completion path is blocked by non-terminal or failed delegated runs
    #[test]
    fn test_production_plan_completion_blocked_by_nonterminal_runs() {
        let paths = record_paths();
        let session_id = "sess-parent-gate-prod";
        crate::sessions::ensure_session(&paths, session_id, "Parent Session").unwrap();

        // Create a plan belonging to the session
        persist_plan_artifact(
            &paths,
            "plan-prod-gate",
            Some(session_id),
            "req-gate-1",
            1,
            true,
            "## Tasks\n- [ ] Finish step 1\n",
        )
        .unwrap();

        // Create delegated child run on this session
        let run = crate::sessions::create_legacy_run_session_fixture(&paths, session_id, "CODING", "Sub task").unwrap();
        let run_id = run.session_id().to_string();

        let done_task = vec![PlanTask {
            id: "task-1".to_string(),
            label: "Finish step 1".to_string(),
            status: PlanTaskStatus::Done,
        }];

        // 1. Working -> completion rejected
        crate::sessions::set_run_status(&paths, &run_id, crate::sessions::RunStatus::Working).unwrap();
        let res1 = persist_plan_tasks(&paths, "plan-prod-gate", &done_task);
        assert!(res1.is_err(), "Working subagent must block plan completion");

        // 2. Correcting -> completion rejected
        crate::sessions::set_run_status(&paths, &run_id, crate::sessions::RunStatus::Correcting).unwrap();
        let res2 = persist_plan_tasks(&paths, "plan-prod-gate", &done_task);
        assert!(res2.is_err(), "Correcting subagent must block plan completion");

        // 3. ReadyForReview -> completion rejected
        crate::sessions::set_run_status(&paths, &run_id, crate::sessions::RunStatus::ReadyForReview).unwrap();
        let res3 = persist_plan_tasks(&paths, "plan-prod-gate", &done_task);
        assert!(res3.is_err(), "ReadyForReview subagent must block plan completion");

        // 4. Failed -> completion rejected with explicit failure semantics
        crate::sessions::set_run_status(&paths, &run_id, crate::sessions::RunStatus::Failed).unwrap();
        let res4 = persist_plan_tasks(&paths, "plan-prod-gate", &done_task);
        assert!(res4.is_err(), "Failed subagent must block plan completion");
        assert!(res4.unwrap_err().to_string().contains("failed"));

        // 5. Completed -> completion allowed and marks plan "complete"
        crate::sessions::set_run_status(&paths, &run_id, crate::sessions::RunStatus::Completed).unwrap();
        let res5 = persist_plan_tasks(&paths, "plan-prod-gate", &done_task);
        assert!(res5.is_ok(), "Completed subagent must allow plan completion");

        let final_record = load_plan_record(&paths, "plan-prod-gate").unwrap();
        assert_eq!(final_record.status, "complete", "Plan record must transition to complete");

        let _ = fs::remove_dir_all(&paths.data_root);
    }
}

/// Stable digest for the plan-gate status fingerprint. Lived in the workflow
/// types; it is a hashing utility, not a workflow concept.
fn sha256_text(value: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
