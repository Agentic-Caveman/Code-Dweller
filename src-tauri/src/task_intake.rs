//! TASK_BOARD_AGENT intake triage + CAVEMAN criteria ratification.
//!
//! Electron parity (`taskIntakeAgent.ts` + `cavemanPlanner.ts`):
//!
//! * A task added directly to the Task Board (`source: user-direct`) is created
//!   with `intake_status: Needed` and is NOT executor-eligible. TASK_BOARD_AGENT
//!   runs a fully isolated triage inference whose context package is ONLY
//!   `{ taskId, description, createdAt }` — no tools, no session history, no
//!   knowledge graph. It returns *proposals* (criteria, soul, notes) that are
//!   stored on the task record but are never canonical.
//! * Before any run/delegation, CAVEMAN ratifies or rewrites the proposal into
//!   canonical `completion_criteria`, stamped
//!   `completion_criteria_source: "CAVEMAN"`. The executor's delegation gate
//!   and the slot-0 run path both require that stamp — ratification is stored
//!   state, never inferred from a criteria string merely existing.
//! * Intake never binds the task (Electron parity: triage is an auxiliary
//!   inference, not task work), so there is no binding to dissolve; the task
//!   stays `Queued` and becomes eligible only when `intake_status` flips to
//!   `Complete`.

use crate::{
    agentic_runtime::{run_auxiliary_inference, AgenticRuntimeState},
    agentic_types::AgenticTaskMetadata,
    boot,
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    paths::CodeDwellerPaths,
    soul_defaults,
    task_board::{
        emit_board_updated, emit_task_event, mutate_tasks, read_tasks, TaskBoardTask,
        TaskIntakeStatus, TaskStatus,
    },
};
use serde_json::{json, Value};
use std::fs;
use tauri::{AppHandle, Manager};

const INTAKE_SOUL_ID: &str = "TASK_BOARD_AGENT";
pub(crate) const CRITERIA_SOURCE_CAVEMAN: &str = "CAVEMAN";

// ---------------------------------------------------------------------------
// Intake proposal parsing (tolerant of legacy field names — Electron parity)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntakeProposal {
    pub proposed_completion_criteria: Option<String>,
    pub intended_soul_id: String,
    pub intake_notes: Option<String>,
}

fn pick_string(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

fn proposable_souls() -> Vec<String> {
    let mut souls = soul_defaults::worker_soul_allowlist();
    souls.push(CRITERIA_SOURCE_CAVEMAN.to_string());
    souls
}

pub(crate) fn parse_intake_response(raw: &str) -> IntakeProposal {
    let object = crate::agentic_planner::extract_first_json_object(raw)
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let proposed_completion_criteria = pick_string(
        &object,
        &["proposedCompletionCriteria", "completionCriteria"],
    );
    let intake_notes = pick_string(&object, &["intakeNotes", "notes"]);
    let mut intended_soul_id = pick_string(&object, &["intendedSoulId", "assignedSoul", "soul"])
        .unwrap_or_else(|| "GENERALIST".to_string())
        .to_uppercase();
    if !proposable_souls().contains(&intended_soul_id) {
        intended_soul_id = "GENERALIST".to_string();
    }
    IntakeProposal {
        proposed_completion_criteria,
        intended_soul_id,
        intake_notes,
    }
}

// ---------------------------------------------------------------------------
// Intake triage
// ---------------------------------------------------------------------------

/// The focused intake context package: ONLY taskId, description, createdAt.
pub(crate) fn intake_context_package(task: &TaskBoardTask) -> Value {
    json!({
        "taskId": task.task_id,
        "description": task.description,
        "createdAt": task.created,
    })
}

pub(crate) fn build_intake_messages(paths: &CodeDwellerPaths, task: &TaskBoardTask) -> Vec<Value> {
    let soul_path = paths.cavemen.join(format!("{INTAKE_SOUL_ID}.md"));
    let soul_prompt = fs::read_to_string(&soul_path)
        .unwrap_or_else(|_| soul_defaults::TASK_BOARD_AGENT_MD.to_string());
    let package = serde_json::to_string_pretty(&intake_context_package(task)).unwrap_or_default();
    // G1: the soul proposal is made against the real workforce capabilities.
    let digest = crate::soul_capability_matrix::worker_capability_digest();
    vec![
        json!({ "role": "system", "content": soul_prompt.trim() }),
        json!({
            "role": "user",
            "content": format!(
                "Triage this task. Determine what \"done\" means, propose completion criteria, expected deliverables/evidence, and the appropriate worker soul (or CAVEMAN for direct work). Return ONLY a JSON object shaped like {{ \"proposedCompletionCriteria\": \"...\", \"intendedSoulId\": \"RESEARCH | CODING | WRITER | GENERALIST | BROWSER | CAVEMAN\", \"intakeNotes\": \"...\" }} — no prose.\n\n{digest}\n\n{package}"
            ),
        }),
    ]
}

fn ensure_metadata(task: &mut TaskBoardTask) -> &mut AgenticTaskMetadata {
    if task.agentic.is_none() {
        task.agentic = Some(AgenticTaskMetadata::default());
    }
    task.agentic.as_mut().expect("metadata ensured")
}

/// True when this task still needs intake triage before it is runnable.
pub(crate) fn intake_pending(task: &TaskBoardTask) -> bool {
    task.status == TaskStatus::Queued
        && task.intake_status.as_ref() == Some(&TaskIntakeStatus::Needed)
}

pub(crate) fn apply_intake_success(task: &mut TaskBoardTask, proposal: &IntakeProposal) {
    task.intake_status = Some(TaskIntakeStatus::Complete);
    let metadata = ensure_metadata(task);
    metadata.proposed_completion_criteria = proposal.proposed_completion_criteria.clone();
    metadata.intended_soul_id = Some(proposal.intended_soul_id.clone());
    metadata.intake_notes = proposal.intake_notes.clone();
}

pub(crate) fn apply_intake_failure(task: &mut TaskBoardTask, reason: &str) {
    task.intake_status = Some(TaskIntakeStatus::Failed);
    task.error = Some(format!("Intake triage failed: {reason}"));
    let metadata = ensure_metadata(task);
    metadata.blocked_reason = Some("intake_failed".to_string());
}

pub(crate) fn apply_ratified_criteria(task: &mut TaskBoardTask, criteria: &str) {
    task.completion_criteria = Some(criteria.to_string());
    ensure_metadata(task).completion_criteria_source = Some(CRITERIA_SOURCE_CAVEMAN.to_string());
}

/// Sweep every pending-intake task and run triage for each (deduplicated per
/// task via the runtime running set). Spawned from task creation and wakes; a
/// missing model leaves tasks in `Needed` for a later sweep.
pub(crate) fn start_intake_sweep(app: &AppHandle) {
    let Some(paths) = app.try_state::<CodeDwellerPaths>() else {
        return;
    };
    let Ok(tasks) = read_tasks(paths.inner()) else {
        return;
    };
    for task in tasks.iter().filter(|task| intake_pending(task)) {
        start_intake_for_task(app, &task.task_id);
    }
}

pub(crate) fn start_intake_for_task(app: &AppHandle, task_id: &str) {
    let Some(runtime) = app.try_state::<AgenticRuntimeState>() else {
        return;
    };
    let key = format!("intake:{task_id}");
    if !runtime.try_mark_running(&key) {
        return;
    }
    let app = app.clone();
    let task_id = task_id.to_string();
    tauri::async_runtime::spawn(async move {
        let _ = run_intake_for_task_from_app(&app, &task_id).await;
        if let Some(runtime) = app.try_state::<AgenticRuntimeState>() {
            runtime.finish_running(&key);
        }
    });
}

pub(crate) async fn run_intake_for_task_from_app(
    app: &AppHandle,
    task_id: &str,
) -> CommandResult<()> {
    let paths = app
        .try_state::<CodeDwellerPaths>()
        .ok_or_else(|| CommandError::TaskBoardFailed("paths state unavailable".to_string()))?;
    let task = read_tasks(paths.inner())?
        .into_iter()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    if !intake_pending(&task) {
        return Ok(());
    }
    // No inference route loaded: leave the task in `Needed` (gated, visible as
    // awaiting intake) and let a later wake's sweep retry. Never run
    // under-specified work and never fake a triage result.
    if !crate::agentic_runtime::model_route_loaded(app) {
        return Ok(());
    }

    emit_task_event(
        app,
        paths.inner(),
        ExecutionEventType::IntakeStarted,
        json!({ "taskId": task_id, "intakeAgentId": INTAKE_SOUL_ID }),
    )?;

    let messages = build_intake_messages(paths.inner(), &task);
    // JSON grammar (spec G4): malformed intake output is unsampleable on
    // local routes; frontier routes fall through to the lenient parser.
    match run_auxiliary_inference(
        app,
        messages,
        1024,
        0.1,
        "task-intake",
        Some(crate::agentic_planner::AGENTIC_PLAN_JSON_GRAMMAR.to_string()),
    )
    .await
    {
        Ok(raw) => {
            let proposal = parse_intake_response(&raw);
            let applied = mutate_tasks(paths.inner(), |tasks| {
                let Some(record) = tasks
                    .iter_mut()
                    .find(|candidate| candidate.task_id == task_id)
                else {
                    return Ok(false);
                };
                if !intake_pending(record) {
                    return Ok(false);
                }
                apply_intake_success(record, &proposal);
                Ok(true)
            })?;
            if !applied {
                return Ok(());
            }
            emit_task_event(
                app,
                paths.inner(),
                ExecutionEventType::IntakeCompleted,
                json!({
                    "taskId": task_id,
                    "intakeAgentId": INTAKE_SOUL_ID,
                    "intendedSoulId": proposal.intended_soul_id,
                    "completionCriteria": proposal.proposed_completion_criteria,
                }),
            )?;
            emit_board_updated(app, paths.inner())?;
            // The task is now intake-complete and executor-eligible.
            crate::task_executor::wake_from_app(
                app,
                crate::task_executor::QueueWakeTrigger::TaskStateChanged,
                "intake complete",
            );
            Ok(())
        }
        Err(error) => {
            let reason = command_error_text(&error);
            mutate_tasks(paths.inner(), |tasks| {
                if let Some(record) = tasks
                    .iter_mut()
                    .find(|candidate| candidate.task_id == task_id)
                    .filter(|record| intake_pending(record))
                {
                    apply_intake_failure(record, &reason);
                }
                Ok(())
            })?;
            emit_task_event(
                app,
                paths.inner(),
                ExecutionEventType::IntakeFailed,
                json!({ "taskId": task_id, "intakeAgentId": INTAKE_SOUL_ID, "error": reason }),
            )?;
            emit_board_updated(app, paths.inner())?;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// CAVEMAN criteria ratification (Electron cavemanPlanner.ts parity)
// ---------------------------------------------------------------------------

/// Stored ratification check: canonical criteria exist AND CAVEMAN authored
/// them. Never inferred from the criteria string merely existing.
pub(crate) fn criteria_ratified(task: &TaskBoardTask) -> bool {
    let has_criteria = task
        .completion_criteria
        .as_deref()
        .map(str::trim)
        .is_some_and(|criteria| !criteria.is_empty());
    let source_caveman = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.completion_criteria_source.as_deref())
        == Some(CRITERIA_SOURCE_CAVEMAN);
    has_criteria && source_caveman
}

/// Strip fences/quotes from a ratification response (Electron parity).
pub(crate) fn clean_criteria_text(raw: &str) -> String {
    let mut text = raw.to_string();
    while let Some(start) = text.find("```") {
        let after = &text[start + 3..];
        let language_end = after
            .find('\n')
            .map(|i| start + 3 + i + 1)
            .unwrap_or(text.len());
        text.replace_range(start..language_end.min(text.len()), "");
    }
    text.trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim()
        .to_string()
}

/// Fallback criteria when the ratification inference is unavailable: the intake
/// proposal, or a description-derived criterion. CAVEMAN authority is preserved
/// by stamping the source regardless (Electron parity: the pipeline never
/// deadlocks on a ratification failure).
pub(crate) fn ratification_fallback(task: &TaskBoardTask) -> String {
    task.agentic
        .as_ref()
        .and_then(|metadata| metadata.proposed_completion_criteria.clone())
        .map(|criteria| criteria.trim().to_string())
        .filter(|criteria| !criteria.is_empty())
        .unwrap_or_else(|| format!("Task is complete when: {}", task.description.trim()))
}

pub(crate) fn build_ratification_messages(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<Vec<Value>> {
    let system = boot::caveman_prompt_for_paths(paths)?;
    let proposed = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.proposed_completion_criteria.as_deref())
        .unwrap_or("");
    let notes = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.intake_notes.as_deref())
        .unwrap_or("");
    let user = [
        "You are finalizing the completion criteria for a task before it runs.".to_string(),
        "Completion criteria define exactly what \"done\" looks like — specific enough that the worker knows when it is finished without asking.".to_string(),
        String::new(),
        format!("Task: {}", task.description),
        if proposed.is_empty() {
            "No intake proposal was provided.".to_string()
        } else {
            format!("Intake agent proposed criteria: {proposed}")
        },
        if notes.is_empty() {
            String::new()
        } else {
            format!("Intake notes: {notes}")
        },
        String::new(),
        "Ratify the proposal if it is good, or rewrite it to be sharper. Return ONLY the final completion criteria as plain text — no preamble, no JSON, no quotes.".to_string(),
    ]
    .join("\n");
    Ok(vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": user.trim() }),
    ])
}

/// Ensure the task's completion criteria are CAVEMAN-ratified before a run.
/// Idempotent: already-ratified tasks return immediately with no inference.
/// Persists the canonical criteria + source stamp and returns the fresh record.
pub(crate) async fn ensure_ratified_criteria(
    app: &AppHandle,
    task: TaskBoardTask,
) -> CommandResult<TaskBoardTask> {
    if criteria_ratified(&task) {
        return Ok(task);
    }
    let paths = app
        .try_state::<CodeDwellerPaths>()
        .ok_or_else(|| CommandError::TaskBoardFailed("paths state unavailable".to_string()))?;
    let fallback = ratification_fallback(&task);
    let criteria = match build_ratification_messages(paths.inner(), &task) {
        Ok(messages) => {
            match run_auxiliary_inference(app, messages, 512, 0.2, "criteria-ratify", None).await {
                Ok(raw) => {
                    let cleaned = clean_criteria_text(&raw);
                    if cleaned.is_empty() {
                        fallback
                    } else {
                        cleaned
                    }
                }
                Err(_) => fallback,
            }
        }
        Err(_) => fallback,
    };

    let next = mutate_tasks(paths.inner(), |tasks| {
        let record = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task.task_id)
            .ok_or_else(|| {
                CommandError::TaskBoardFailed(format!("task not found: {}", task.task_id))
            })?;
        if !criteria_ratified(record) {
            apply_ratified_criteria(record, &criteria);
        }
        Ok(record.clone())
    })?;
    emit_board_updated(app, paths.inner())?;
    Ok(next)
}

fn command_error_text(error: &CommandError) -> String {
    serde_json::to_value(error)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{error:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board_task(task_id: &str) -> TaskBoardTask {
        TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "Summarize benchmark logs into a markdown file".to_string(),
            status: TaskStatus::Queued,
            created: "2026-06-10T00:00:00Z".to_string(),
            source: "user-direct".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: None,
            priority: None,
            error: None,
            task_type: None,
            intake_status: Some(TaskIntakeStatus::Needed),
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: None,
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        }
    }

    #[test]
    fn intake_context_package_is_focused() {
        let package = intake_context_package(&board_task("task-1"));
        let object = package.as_object().unwrap();
        let keys: Vec<&String> = object.keys().collect();
        assert_eq!(keys, vec!["createdAt", "description", "taskId"]);
    }

    #[test]
    fn parse_intake_response_reads_new_and_legacy_fields() {
        let proposal = parse_intake_response(
            r#"{ "proposedCompletionCriteria": "Markdown summary exists", "intendedSoulId": "writer", "intakeNotes": "simple" }"#,
        );
        assert_eq!(
            proposal.proposed_completion_criteria.as_deref(),
            Some("Markdown summary exists")
        );
        assert_eq!(proposal.intended_soul_id, "WRITER");
        assert_eq!(proposal.intake_notes.as_deref(), Some("simple"));

        let legacy = parse_intake_response(
            r#"{ "completionCriteria": "done", "assignedSoul": "RESEARCH" }"#,
        );
        assert_eq!(legacy.proposed_completion_criteria.as_deref(), Some("done"));
        assert_eq!(legacy.intended_soul_id, "RESEARCH");
    }

    #[test]
    fn parse_intake_response_falls_back_to_generalist_for_unknown_souls() {
        let proposal = parse_intake_response(r#"{ "intendedSoulId": "WIZARD" }"#);
        assert_eq!(proposal.intended_soul_id, "GENERALIST");
        let none = parse_intake_response("not json at all");
        assert_eq!(none.intended_soul_id, "GENERALIST");
    }

    #[test]
    fn criteria_ratified_requires_stored_caveman_source() {
        let mut task = board_task("task-1");
        assert!(!criteria_ratified(&task));
        // Criteria string alone is NOT ratification.
        task.completion_criteria = Some("Summary exists".to_string());
        assert!(!criteria_ratified(&task));
        // Source from someone else is not ratification.
        task.agentic = Some(AgenticTaskMetadata {
            completion_criteria_source: Some("TASK_BOARD_AGENT".to_string()),
            ..AgenticTaskMetadata::default()
        });
        assert!(!criteria_ratified(&task));
        task.agentic.as_mut().unwrap().completion_criteria_source =
            Some(CRITERIA_SOURCE_CAVEMAN.to_string());
        assert!(criteria_ratified(&task));
        // Empty criteria with a CAVEMAN stamp is still not ratified.
        task.completion_criteria = Some("   ".to_string());
        assert!(!criteria_ratified(&task));
    }

    #[test]
    fn ratification_fallback_prefers_intake_proposal() {
        let mut task = board_task("task-1");
        assert!(ratification_fallback(&task).starts_with("Task is complete when:"));
        task.agentic = Some(AgenticTaskMetadata {
            proposed_completion_criteria: Some("Markdown summary exists".to_string()),
            ..AgenticTaskMetadata::default()
        });
        assert_eq!(ratification_fallback(&task), "Markdown summary exists");
    }

    #[test]
    fn apply_intake_success_stores_proposal_and_completes_intake() {
        let mut task = board_task("task-1");
        let proposal = IntakeProposal {
            proposed_completion_criteria: Some("Markdown summary exists".to_string()),
            intended_soul_id: "WRITER".to_string(),
            intake_notes: Some("Needs prose polish".to_string()),
        };
        apply_intake_success(&mut task, &proposal);

        assert_eq!(task.intake_status, Some(TaskIntakeStatus::Complete));
        let metadata = task.agentic.as_ref().expect("metadata");
        assert_eq!(
            metadata.proposed_completion_criteria.as_deref(),
            Some("Markdown summary exists")
        );
        assert_eq!(metadata.intended_soul_id.as_deref(), Some("WRITER"));
        assert_eq!(metadata.intake_notes.as_deref(), Some("Needs prose polish"));
        assert!(
            task.completion_criteria.is_none(),
            "proposal is advisory only"
        );
    }

    #[test]
    fn apply_intake_failure_is_visible_and_blocks_execution() {
        let mut task = board_task("task-1");
        apply_intake_failure(&mut task, "model route missing");

        assert_eq!(task.intake_status, Some(TaskIntakeStatus::Failed));
        assert_eq!(
            task.error.as_deref(),
            Some("Intake triage failed: model route missing")
        );
        assert_eq!(
            task.agentic
                .as_ref()
                .and_then(|metadata| metadata.blocked_reason.as_deref()),
            Some("intake_failed")
        );
        assert!(
            !intake_pending(&task),
            "failed intake is not pending/runnable"
        );
    }

    #[test]
    fn apply_ratified_criteria_persists_caveman_source() {
        let mut task = board_task("task-1");
        apply_ratified_criteria(&mut task, "Summary exists");
        assert_eq!(task.completion_criteria.as_deref(), Some("Summary exists"));
        assert!(criteria_ratified(&task));

        let json = serde_json::to_string(&task).expect("serialize");
        let restored: TaskBoardTask = serde_json::from_str(&json).expect("deserialize");
        assert!(
            criteria_ratified(&restored),
            "ratification survives persistence"
        );
    }

    #[test]
    fn clean_criteria_text_strips_fences_and_quotes() {
        assert_eq!(
            clean_criteria_text("```json\ndone when X\n```"),
            "done when X"
        );
        assert_eq!(clean_criteria_text("\"done when Y\""), "done when Y");
        assert_eq!(clean_criteria_text("  plain  "), "plain");
    }

    #[test]
    fn intake_messages_contain_only_focused_context() {
        let (_base, paths) = test_paths();
        let messages = build_intake_messages(&paths, &board_task("task-focused"));
        assert_eq!(messages.len(), 2, "no session history in intake context");
        let user = messages[1]["content"].as_str().unwrap();
        assert!(user.contains("task-focused"));
        assert!(user.contains("Summarize benchmark logs"));
        assert!(!user.contains("knowledge"), "no knowledge graph context");
    }

    fn test_paths() -> (std::path::PathBuf, CodeDwellerPaths) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "cd-task-intake-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let base = std::env::temp_dir().join(unique);
        let paths =
            CodeDwellerPaths::from_roots(base.join("data"), "test".to_string(), base.join("src"));
        std::fs::create_dir_all(&paths.tasks).unwrap();
        (base, paths)
    }
}
