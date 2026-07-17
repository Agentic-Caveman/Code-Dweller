use crate::{
    agentic_plan::{PlanEnvelope, ValidationError, ValidationResult},
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    task_board::{intake_agentic_plan, validate_and_preflight_with_paths, IntakeOutcome},
    task_board_store::{TaskBoardStore, WorkflowRevisionRecord},
    task_executor::{wake_from_app, QueueWakeTrigger},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use tauri::{AppHandle, State};
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanDraftUpdate {
    pub revision_id: String,
    pub plan: PlanEnvelope,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanAcceptResult {
    pub accepted: bool,
    pub revision: WorkflowRevisionRecord,
    pub parent_task_id: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestChangesContext {
    pub original_user_request: String,
    pub valid_base: PlanEnvelope,
    pub edited_draft: PlanEnvelope,
    pub diff: Value,
    pub validation_errors: Vec<ValidationError>,
    pub note: String,
}

pub(crate) fn revision_scoped_paths(
    paths: &CodeDwellerPaths,
    revision: &WorkflowRevisionRecord,
) -> CommandResult<CodeDwellerPaths> {
    let configured = revision.workspace_root.as_deref().filter(|root| !root.trim().is_empty())
        .ok_or_else(|| CommandError::TaskBoardFailed(format!(
            "revision {} has no persisted workspace root", revision.revision_id
        )))?;
    let root = std::path::PathBuf::from(configured);
    if !root.is_absolute() {
        return Err(CommandError::TaskBoardFailed(format!(
            "revision {} has a relative workspace root", revision.revision_id
        )));
    }
    let canonical = root.canonicalize().map_err(|error| CommandError::TaskBoardFailed(format!(
        "revision {} has an inaccessible workspace root: {error}", revision.revision_id
    )))?;
    if !canonical.is_dir() || canonical.to_string_lossy() != configured {
        return Err(CommandError::TaskBoardFailed(format!(
            "revision {} has an invalid or mismatched persisted workspace root", revision.revision_id
        )));
    }
    Ok(paths.for_working_root(canonical))
}

pub(crate) fn create_manual_review(
    paths: &CodeDwellerPaths,
    plan: &PlanEnvelope,
    validation: &ValidationResult,
) -> CommandResult<WorkflowRevisionRecord> {
    let store = TaskBoardStore::open(paths)?;
    let workflow_id = Uuid::new_v4().to_string();
    let caveman = store.create_revision(
        &workflow_id,
        "caveman",
        "draft",
        None,
        plan,
        validation,
    )?;
    let editable = store.create_revision(
        &workflow_id,
        "user_edit",
        "draft",
        Some(&caveman.revision_id),
        plan,
        validation,
    )?;
    store.set_revision_status(&caveman.revision_id, "superseded")?;
    Ok(editable)
}

pub(crate) fn create_auto_accept_candidate(
    paths: &CodeDwellerPaths,
    plan: &PlanEnvelope,
    validation: &ValidationResult,
) -> CommandResult<WorkflowRevisionRecord> {
    TaskBoardStore::open(paths)?.create_revision(
        &Uuid::new_v4().to_string(),
        "caveman",
        "draft",
        None,
        plan,
        validation,
    )
}

pub(crate) fn accept_stored_revision(
    paths: &CodeDwellerPaths,
    revision_id: &str,
    parent_task_id: &str,
) -> CommandResult<WorkflowRevisionRecord> {
    TaskBoardStore::open(paths)?.accept_revision(revision_id, parent_task_id)
}

pub(crate) fn replace_with_caveman_candidate(
    paths: &CodeDwellerPaths,
    previous_draft: &WorkflowRevisionRecord,
    plan: &PlanEnvelope,
    validation: &ValidationResult,
) -> CommandResult<WorkflowRevisionRecord> {
    let store = TaskBoardStore::open(paths)?;
    let caveman = store.create_revision(
        &previous_draft.workflow_id,
        "caveman",
        "draft",
        previous_draft.base_revision_id.as_deref(),
        plan,
        validation,
    )?;
    let editable = store.create_revision(
        &previous_draft.workflow_id,
        "user_edit",
        "draft",
        Some(&caveman.revision_id),
        plan,
        validation,
    )?;
    store.set_revision_status(&caveman.revision_id, "superseded")?;
    store.set_revision_status(&previous_draft.revision_id, "superseded")?;
    Ok(editable)
}

pub(crate) fn request_changes_context(
    paths: &CodeDwellerPaths,
    revision_id: &str,
    note: &str,
) -> CommandResult<(WorkflowRevisionRecord, RequestChangesContext)> {
    let store = TaskBoardStore::open(paths)?;
    let draft = store
        .get_revision(revision_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed("plan draft was not found".to_string()))?;
    if draft.status != "draft" {
        return Err(CommandError::TaskBoardFailed(
            "request changes requires an editable draft".to_string(),
        ));
    }
    let base_id = draft.base_revision_id.as_deref().ok_or_else(|| {
        CommandError::TaskBoardFailed("plan draft has no CAVEMAN base".to_string())
    })?;
    let base = store
        .get_revision(base_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed("CAVEMAN base was not found".to_string()))?;
    let context = RequestChangesContext {
        original_user_request: base.plan.user_request.clone(),
        valid_base: base.plan.clone(),
        edited_draft: draft.plan.clone(),
        diff: graph_diff(&base.plan, &draft.plan),
        validation_errors: draft.validation.errors.clone(),
        note: note.trim().to_string(),
    };
    Ok((draft, context))
}

fn graph_diff(base: &PlanEnvelope, draft: &PlanEnvelope) -> Value {
    let base_phases: HashMap<&str, &crate::agentic_plan::PhasePlan> =
        base.phases.iter().map(|phase| (phase.id.as_str(), phase)).collect();
    let draft_phases: HashMap<&str, &crate::agentic_plan::PhasePlan> = draft
        .phases
        .iter()
        .map(|phase| (phase.id.as_str(), phase))
        .collect();
    let base_ids: BTreeSet<&str> = base_phases.keys().copied().collect();
    let draft_ids: BTreeSet<&str> = draft_phases.keys().copied().collect();
    let changed_phase_ids = base_ids
        .intersection(&draft_ids)
        .filter(|id| {
            serde_json::to_value(base_phases.get(**id)).ok()
                != serde_json::to_value(draft_phases.get(**id)).ok()
        })
        .copied()
        .collect::<Vec<_>>();
    json!({
        "addedPhaseIds": draft_ids.difference(&base_ids).copied().collect::<Vec<_>>(),
        "removedPhaseIds": base_ids.difference(&draft_ids).copied().collect::<Vec<_>>(),
        "changedPhaseIds": changed_phase_ids,
        "phaseOrderBefore": base.phases.iter().map(|phase| phase.id.as_str()).collect::<Vec<_>>(),
        "phaseOrderAfter": draft.phases.iter().map(|phase| phase.id.as_str()).collect::<Vec<_>>(),
    })
}

#[tauri::command]
pub fn plan_review_list(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<WorkflowRevisionRecord>> {
    TaskBoardStore::open(paths.inner())?.list_revisions()
}

#[tauri::command]
pub fn plan_review_save_draft(
    paths: State<'_, CodeDwellerPaths>,
    update: PlanDraftUpdate,
) -> CommandResult<WorkflowRevisionRecord> {
    let store = TaskBoardStore::open(paths.inner())?;
    let revision = store.get_revision(&update.revision_id)?.ok_or_else(|| {
        CommandError::TaskBoardFailed("plan draft was not found".to_string())
    })?;
    let scoped_paths = revision_scoped_paths(paths.inner(), &revision)?;
    let validation = validate_and_preflight_with_paths(&scoped_paths, &update.plan);
    store.update_draft_revision(&update.revision_id, &update.plan, &validation)
}

#[tauri::command]
pub fn plan_review_revert(
    paths: State<'_, CodeDwellerPaths>,
    revision_id: String,
) -> CommandResult<WorkflowRevisionRecord> {
    let store = TaskBoardStore::open(paths.inner())?;
    let draft = store
        .get_revision(&revision_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed("plan draft was not found".to_string()))?;
    let base_id = draft.base_revision_id.as_deref().ok_or_else(|| {
        CommandError::TaskBoardFailed("plan draft has no CAVEMAN base".to_string())
    })?;
    let base = store
        .get_revision(base_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed("CAVEMAN base was not found".to_string()))?;
    let scoped_paths = revision_scoped_paths(paths.inner(), &draft)?;
    let validation = validate_and_preflight_with_paths(&scoped_paths, &base.plan);
    store.update_draft_revision(&revision_id, &base.plan, &validation)
}

#[tauri::command]
pub fn plan_review_cancel(
    paths: State<'_, CodeDwellerPaths>,
    revision_id: String,
) -> CommandResult<bool> {
    TaskBoardStore::open(paths.inner())?.set_revision_status(&revision_id, "rejected")?;
    Ok(true)
}

#[tauri::command]
pub fn plan_review_accept(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    revision_id: String,
) -> CommandResult<PlanAcceptResult> {
    let store = TaskBoardStore::open(paths.inner())?;
    let draft = store
        .get_revision(&revision_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed("plan draft was not found".to_string()))?;
    let scoped_paths = revision_scoped_paths(paths.inner(), &draft)?;
    let validation = validate_and_preflight_with_paths(&scoped_paths, &draft.plan);
    let draft = store.update_draft_revision(&revision_id, &draft.plan, &validation)?;
    if !validation.valid {
        return Ok(PlanAcceptResult {
            accepted: false,
            revision: draft,
            parent_task_id: None,
            reason: Some("invalid draft cannot be accepted".to_string()),
        });
    }
    let intake = intake_agentic_plan(&app, &scoped_paths, &draft.plan)?;
    let IntakeOutcome::Created { parent_task_id, .. } = intake else {
        return Err(CommandError::TaskBoardFailed(
            "accepted plan did not materialize executable work".to_string(),
        ));
    };
    let revision = store.accept_revision(&revision_id, &parent_task_id)?;
    wake_from_app(&app, QueueWakeTrigger::TaskQueued, "accepted plan revision");
    Ok(PlanAcceptResult {
        accepted: true,
        revision,
        parent_task_id: Some(parent_task_id),
        reason: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_plan::{EvidenceRequirement, OutputKind, OutputSpec, PhasePlan, TaskPlan};
    use crate::agentic_types::CompletionCriteria;

    fn valid_plan() -> PlanEnvelope {
        let task = |id: &str| TaskPlan {
            id: id.to_string(),
            description: format!("Do {id}"),
            title: format!("Do {id}"),
            completion_criteria: CompletionCriteria {
                summary: "done".to_string(),
                ..Default::default()
            },
            output: Some(OutputSpec {
                kind: OutputKind::None,
                path: None,
                deliverables: Vec::new(),
                reason: Some("coordination".to_string()),
            }),
            evidence_requirements: vec![EvidenceRequirement {
                id: "proof".to_string(),
                kind: Some("inline_analysis".to_string()),
                checks: Some("done".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        };
        PlanEnvelope {
            user_request: "Build it".to_string(),
            phases: vec![
                PhasePlan {
                    id: "research".to_string(),
                    description: "Research".to_string(),
                    tasks: vec![task("research_task")],
                    ..Default::default()
                },
                PhasePlan {
                    id: "combine".to_string(),
                    description: "Combine".to_string(),
                    depends_on: vec!["research".to_string()],
                    tasks: vec![task("combine_task")],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn request_changes_context_contains_every_authoritative_input() {
        let base = valid_plan();
        let mut draft = base.clone();
        draft.phases[1].description = "Combine carefully".to_string();
        let validation = crate::agentic_plan::validate_and_preflight(&draft);
        let root = std::env::temp_dir().join(format!("plan-review-context-{}", Uuid::new_v4()));
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.clone(),
            "test".to_string(),
            source,
        );
        let editable = create_manual_review(&paths, &base, &validation).expect("review");
        TaskBoardStore::open(&paths)
            .expect("store")
            .update_draft_revision(&editable.revision_id, &draft, &validation)
            .expect("edit");
        let (_, context) = request_changes_context(&paths, &editable.revision_id, "Make it safer")
            .expect("context");
        assert_eq!(context.original_user_request, "Build it");
        assert_eq!(context.note, "Make it safer");
        assert!(context.diff["changedPhaseIds"].as_array().is_some_and(|ids| !ids.is_empty()));
        assert_eq!(context.valid_base.phases[1].description, "Combine");
        assert_eq!(context.edited_draft.phases[1].description, "Combine carefully");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manual_review_revision_preserves_external_workspace_through_edit_and_materialization() {
        let root = std::env::temp_dir().join(format!("plan-review-workspace-{}", Uuid::new_v4()));
        let repository_a = root.join("repository-a");
        let project_b = root.join("project-b");
        std::fs::create_dir_all(&repository_a).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();
        let global_paths = CodeDwellerPaths::from_roots(root.join("data"), "test".into(), repository_a);
        let scoped_paths = global_paths.for_working_root(project_b.canonicalize().unwrap());
        let plan = valid_plan();
        let validation = validate_and_preflight_with_paths(&scoped_paths, &plan);
        let revision = create_manual_review(&scoped_paths, &plan, &validation).unwrap();
        let canonical_b = project_b.canonicalize().unwrap().to_string_lossy().to_string();
        assert_eq!(revision.workspace_root.as_deref(), Some(canonical_b.as_str()));

        let loaded = TaskBoardStore::open(&global_paths)
            .unwrap()
            .get_revision(&revision.revision_id)
            .unwrap()
            .unwrap();
        let revision_paths = revision_scoped_paths(&global_paths, &loaded).unwrap();
        assert_eq!(revision_paths.source_root, project_b.canonicalize().unwrap());
        let edited_validation = validate_and_preflight_with_paths(&revision_paths, &loaded.plan);
        TaskBoardStore::open(&global_paths)
            .unwrap()
            .update_draft_revision(&loaded.revision_id, &loaded.plan, &edited_validation)
            .unwrap();
        crate::task_board::intake_validated_plan(&revision_paths, &loaded.plan).unwrap();
        let tasks = TaskBoardStore::open(&global_paths).unwrap().list_tasks().unwrap();
        assert!(!tasks.is_empty());
        assert!(tasks.iter().all(|task| {
            task.agentic
                .as_ref()
                .and_then(|metadata| metadata.workspace_root.as_deref())
                == Some(canonical_b.as_str())
        }));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_revision_without_workspace_root_fails_closed() {
        let root = std::env::temp_dir().join(format!("plan-review-legacy-{}", Uuid::new_v4()));
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".into(), source);
        let plan = valid_plan();
        let validation = validate_and_preflight_with_paths(&paths, &plan);
        let revision = create_auto_accept_candidate(&paths, &plan, &validation).unwrap();
        let connection = rusqlite::Connection::open(root.join("task-board.sqlite")).unwrap();
        connection
            .execute(
                "UPDATE workflow_revisions SET workspace_root = NULL WHERE revision_id = ?1",
                rusqlite::params![revision.revision_id],
            )
            .unwrap();
        let loaded = TaskBoardStore::open(&paths)
            .unwrap()
            .get_revision(&revision.revision_id)
            .unwrap()
            .unwrap();
        let error = revision_scoped_paths(&paths, &loaded).unwrap_err();
        assert!(format!("{error:?}").contains("no persisted workspace root"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_draft_cannot_be_accepted_and_accepted_revision_is_immutable() {
        let root = std::env::temp_dir().join(format!("plan-review-accept-{}", Uuid::new_v4()));
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.clone(),
            "test".to_string(),
            source,
        );
        let store = TaskBoardStore::open(&paths).expect("store");
        let plan = valid_plan();
        let validation = crate::agentic_plan::validate_and_preflight(&plan);
        assert!(validation.valid);
        let revision = create_auto_accept_candidate(&paths, &plan, &validation).expect("draft");
        assert!(store.list_tasks().expect("tasks").is_empty(), "draft must not materialize");
        let accepted = store
            .accept_revision(&revision.revision_id, "parent-task")
            .expect("accept");
        assert_eq!(accepted.status, "accepted");
        assert!(store
            .update_draft_revision(&revision.revision_id, &plan, &validation)
            .is_err());

        let mut invalid = plan.clone();
        invalid.phases[1].depends_on = vec!["missing".to_string()];
        let invalid_validation = crate::agentic_plan::validate_and_preflight(&invalid);
        let invalid_revision = store
            .create_revision(
                &Uuid::new_v4().to_string(),
                "user_edit",
                "draft",
                None,
                &invalid,
                &invalid_validation,
            )
            .expect("invalid draft persists");
        assert!(store
            .accept_revision(&invalid_revision.revision_id, "must-not-exist")
            .is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
