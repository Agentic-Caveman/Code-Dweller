//! WS5 — `external_read` held-grant state + task-scoped approval registry.
//!
//! A correctly-authored `external_read` input (Worked Examples §6) names a path
//! OUTSIDE the approved roots and carries `grantRequired: true`. Such a task is
//! well-formed: it passes WS3 plan preflight, materializes, and then **waits**
//! for an explicit user/root decision instead of spawning a worker. The waiting
//! board state is `blocked_pending_external_read_grant` (Worked Examples §10.4) —
//! never `failed_pending_review`, never FAILURE REVIEW.
//!
//! This module owns two things:
//!   1. The pure authored-shape helpers that decide whether a `TaskPlan` requires
//!      a grant before it may execute, and which external roots it requests.
//!   2. The in-memory, **task-scoped** approval registry. An approval is scoped
//!      to `(task_id, approved external root)` — never global, per-soul, or
//!      session-wide. Granting one task's root therefore cannot unblock another
//!      task, and cannot pre-authorize a different request.
//!
//! Persistence: grants are intentionally NOT persisted. The *held task status*
//! is persisted in `tasks.json`, so across a restart a held task returns to its
//! documented waiting state (`blocked_pending_external_read_grant`) with an empty
//! registry — i.e. it waits again for an explicit decision. The design docs do
//! not call for persisted grants, so none is invented here.

use crate::agentic_plan::{InputSpec, TaskPlan};
use chrono::Local;
use serde::Serialize;
use std::sync::Mutex;

fn now() -> String {
    Local::now().to_rfc3339()
}

/// The roots an `external_read` task requests grant for, in authored order.
/// Only inputs that are `external_read` AND `grant_required` AND structurally
/// non-empty count — a blank-path `external_read` is malformed and is rejected
/// earlier by WS3 preflight (`input_is_structurally_valid`), never held here.
pub fn external_read_grant_roots(task: &TaskPlan) -> Vec<String> {
    task.inputs
        .iter()
        .filter_map(|input| match input {
            InputSpec::ExternalRead {
                path,
                grant_required,
            } if *grant_required && !path.trim().is_empty() => Some(path.trim().to_string()),
            _ => None,
        })
        .collect()
}

/// True when a task must obtain an external-read grant before it may execute.
pub fn task_needs_external_read_grant(task: &TaskPlan) -> bool {
    !external_read_grant_roots(task).is_empty()
}

/// The decision recorded for a single `(task, root)` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantDecision {
    Granted,
    Denied,
}

/// One auditable approval/denial record, scoped to a single task and one of the
/// external roots that task requested.
#[derive(Debug, Clone)]
pub struct ExternalReadGrant {
    pub task_id: String,
    pub root: String,
    pub decision: GrantDecision,
    pub at: String,
}

/// Serializable ledger row returned by the read-only grant-history command
/// (`task_board_external_read_grant_history`). This is the production read path
/// that surfaces the auditable per-path grant ledger required by Spec §5.4.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalReadGrantRecord {
    pub task_id: String,
    pub root: String,
    /// "granted" | "denied" — the recorded decision.
    pub decision: String,
    /// RFC3339 timestamp of the decision.
    pub at: String,
    /// Whether this (task, root) is currently approved in this session.
    pub approved_this_session: bool,
}

/// In-memory, task-scoped approval registry (Tauri-managed `State`).
#[derive(Default)]
pub struct GrantRegistry {
    entries: Mutex<Vec<ExternalReadGrant>>,
}

impl GrantRegistry {
    fn record(&self, task_id: &str, root: &str, decision: GrantDecision) {
        let mut entries = self.entries.lock().expect("grant registry poisoned");
        // A later decision for the same (task, root) supersedes an earlier one.
        entries.retain(|entry| !(entry.task_id == task_id && entry.root == root));
        entries.push(ExternalReadGrant {
            task_id: task_id.to_string(),
            root: root.to_string(),
            decision,
            at: now(),
        });
    }

    /// Record an approval for one requested root of one task.
    pub fn record_grant(&self, task_id: &str, root: &str) {
        self.record(task_id, root, GrantDecision::Granted);
    }

    /// Record a denial for one requested root of one task.
    pub fn record_denial(&self, task_id: &str, root: &str) {
        self.record(task_id, root, GrantDecision::Denied);
    }

    /// True only when THIS task has an approval for THIS exact root. Scoping is
    /// deliberate: a grant for `(task_a, root)` never satisfies `(task_b, root)`.
    pub fn is_granted(&self, task_id: &str, root: &str) -> bool {
        self.entries
            .lock()
            .expect("grant registry poisoned")
            .iter()
            .any(|entry| {
                entry.task_id == task_id
                    && entry.root == root
                    && entry.decision == GrantDecision::Granted
            })
    }

    /// All recorded decisions (audit view).
    pub fn decisions(&self) -> Vec<ExternalReadGrant> {
        self.entries
            .lock()
            .expect("grant registry poisoned")
            .clone()
    }

    /// The auditable grant ledger as serializable rows, each annotated with
    /// whether the (task, root) is currently approved this session. This is the
    /// single production reader of the registry (Spec §5.4 "auditable"); the
    /// state machine itself stays TaskStatus-authoritative.
    pub fn history(&self) -> Vec<ExternalReadGrantRecord> {
        self.decisions()
            .into_iter()
            .map(|grant| {
                let approved_this_session = self.is_granted(&grant.task_id, &grant.root);
                ExternalReadGrantRecord {
                    decision: match grant.decision {
                        GrantDecision::Granted => "granted".to_string(),
                        GrantDecision::Denied => "denied".to_string(),
                    },
                    approved_this_session,
                    task_id: grant.task_id,
                    root: grant.root,
                    at: grant.at,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_plan::OutputKind;
    use crate::agentic_plan::OutputSpec;

    fn external_read_task() -> TaskPlan {
        TaskPlan {
            description: "compare repos".to_string(),
            soul: "RESEARCH".to_string(),
            inputs: vec![
                InputSpec::CodebaseSearch {
                    root: Some("source_root".to_string()),
                    query: "tool transport emit".to_string(),
                },
                InputSpec::ExternalRead {
                    path: "E:\\code_dweller_controller".to_string(),
                    grant_required: true,
                },
            ],
            output: Some(OutputSpec {
                kind: OutputKind::TheCave,
                path: Some("research/controller-divergence".to_string()),
                deliverables: vec!["diff.md".to_string()],
                reason: None,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn external_read_grant_required_task_needs_grant() {
        let task = external_read_task();
        assert!(task_needs_external_read_grant(&task));
        assert_eq!(
            external_read_grant_roots(&task),
            vec!["E:\\code_dweller_controller".to_string()]
        );
    }

    #[test]
    fn external_read_without_grant_required_does_not_hold() {
        let mut task = external_read_task();
        task.inputs[1] = InputSpec::ExternalRead {
            path: "E:\\code_dweller_controller".to_string(),
            grant_required: false,
        };
        assert!(!task_needs_external_read_grant(&task));
    }

    #[test]
    fn malformed_blank_external_read_is_not_held() {
        // A blank-path external_read is malformed (rejected by WS3 preflight),
        // not a grant request — it must not produce a held state.
        let mut task = external_read_task();
        task.inputs[1] = InputSpec::ExternalRead {
            path: "   ".to_string(),
            grant_required: true,
        };
        assert!(!task_needs_external_read_grant(&task));
    }

    #[test]
    fn plain_file_read_task_needs_no_grant() {
        let task = TaskPlan {
            soul: "CODING".to_string(),
            inputs: vec![InputSpec::FileRead {
                path: "src-tauri/src/sub_agents.rs".to_string(),
            }],
            ..Default::default()
        };
        assert!(!task_needs_external_read_grant(&task));
    }

    // Regression (Test F): a grant is scoped to one (task, root). Approving one
    // task's root must not authorize another task, even for the same root.
    #[test]
    fn grant_is_scoped_per_task_and_root() {
        let registry = GrantRegistry::default();
        registry.record_grant("task_a", "E:\\code_dweller_controller");
        assert!(registry.is_granted("task_a", "E:\\code_dweller_controller"));
        // Same root, different task → not authorized.
        assert!(!registry.is_granted("task_b", "E:\\code_dweller_controller"));
        // Same task, different root → not authorized.
        assert!(!registry.is_granted("task_a", "E:\\other_repo"));
    }

    #[test]
    fn denial_supersedes_and_is_not_a_grant() {
        let registry = GrantRegistry::default();
        registry.record_grant("task_a", "E:\\repo");
        registry.record_denial("task_a", "E:\\repo");
        assert!(!registry.is_granted("task_a", "E:\\repo"));
        assert_eq!(registry.decisions().len(), 1);
        assert_eq!(registry.decisions()[0].decision, GrantDecision::Denied);
    }

    // Required test 1: the grant-history read path returns ledger rows including
    // decision, at, and approved_this_session (computed via is_granted).
    #[test]
    fn history_surfaces_decision_time_and_session_approval() {
        let registry = GrantRegistry::default();
        registry.record_grant("task_a", "E:\\granted_repo");
        registry.record_denial("task_b", "E:\\denied_repo");
        let history = registry.history();
        assert_eq!(history.len(), 2);

        let granted = history.iter().find(|r| r.task_id == "task_a").unwrap();
        assert_eq!(granted.root, "E:\\granted_repo");
        assert_eq!(granted.decision, "granted");
        assert!(!granted.at.is_empty(), "decision timestamp is recorded");
        assert!(
            granted.approved_this_session,
            "a granted root is approved this session"
        );

        let denied = history.iter().find(|r| r.task_id == "task_b").unwrap();
        assert_eq!(denied.decision, "denied");
        assert!(
            !denied.approved_this_session,
            "a denied root is not approved"
        );
    }
}
