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
    sync::Mutex,
    time::Duration,
};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanTask {
    pub id: String,
    pub label: String,
    /// "pending" | "in_progress" | "done"
    pub status: String,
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
                task.status = status.clone();
            }
        }
        Ok(active.tasks.clone())
    }

    pub fn remaining(&self, plan_id: &str) -> Option<Vec<PlanTask>> {
        self.inner.lock().unwrap().get(plan_id).map(|active| {
            active
                .tasks
                .iter()
                .filter(|task| task.status != "done")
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
            status: "pending".to_string(),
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

/// Persist a plan revision as `{plan_id}.md` + `{plan_id}.json`. Best-effort:
/// callers log but never fail the run on persistence errors.
pub fn persist_plan_artifact(
    paths: &CodeDwellerPaths,
    plan_id: &str,
    request_id: &str,
    revision: u32,
    markdown: &str,
) -> std::io::Result<()> {
    persist_artifact(
        paths,
        plan_id,
        markdown,
        &json!({
            "kind": "plan",
            "planId": plan_id,
            "requestId": request_id,
            "revision": revision,
            "createdAt": chrono::Local::now().to_rfc3339(),
        }),
    )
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
    pending_plans: tauri::State<'_, PendingPlanDecisions>,
    plan_id: String,
    decision: String,
    note: Option<String>,
) -> Result<bool, String> {
    let decision = match decision.as_str() {
        "accept" => PlanDecision::Accepted,
        "reject" => PlanDecision::Rejected { note },
        "cancel" => PlanDecision::Cancelled,
        other => return Err(format!("unknown plan decision: {other}")),
    };
    match pending_plans.respond(&plan_id, decision) {
        PlanRespondOutcome::Resolved(_) => Ok(true),
        PlanRespondOutcome::AlreadyResolved | PlanRespondOutcome::Unknown => Ok(false),
    }
}

/// A plan currently parked at the acceptance gate, plus its persisted markdown.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPlanSnapshot {
    pub plan_id: String,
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
) -> Result<Option<PendingPlanSnapshot>, String> {
    let mut metas = pending_plans.pending_metas();
    metas.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let Some(meta) = metas.pop() else {
        return Ok(None);
    };
    let markdown = fs::read_to_string(plans_dir(&paths).join(format!("{}.md", meta.plan_id)))
        .unwrap_or_default();
    Ok(Some(PendingPlanSnapshot {
        plan_id: meta.plan_id,
        request_id: meta.request_id,
        revision: meta.revision,
        created_at: meta.created_at,
        markdown,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn meta(plan_id: &str, request_id: Option<&str>, revision: u32) -> PendingPlanDecisionMeta {
        PendingPlanDecisionMeta {
            plan_id: plan_id.to_string(),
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
        assert_eq!(tasks[0].status, "pending");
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
                status: "pending".to_string(),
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
            status: status.to_string(),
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
                .filter(|entry| entry.status == "done")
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
}
