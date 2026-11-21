//! The generic `ask_user` tool: one modal for ambiguity and conflict
//! resolution ("which database?", "replace or preserve this file?", and the
//! outside-project resolution question).
//!
//! Contract:
//! - The model supplies a question and exactly 2 or 3 choices. Code Dweller
//!   appends the app-owned free-text `Other` option itself; the model can
//!   never remove or rename it. Every prompt therefore has 3 or 4 total
//!   options.
//! - The modal returns the selected choice text, or the user's free-text
//!   `Other` answer, to the model.
//! - `ask_user` is for ambiguity, NOT authority. An answer authorizes
//!   nothing: only the permission broker's decision grants anything. The one
//!   thing an answer may do is arm a previously recorded blocked operation
//!   (tied to its backend-derived identity) so the matching retried call can
//!   reach the permission broker — and the broker prompts again, so the user
//!   still decides.
//! - Main/non-worker sessions only in this pass. Worker escalation arrives
//!   with lease widening (F2/F3); an isolated worker cannot interrupt the
//!   user with questions yet.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::paths::CodeDwellerPaths;
use crate::tools::{string_arg, ToolExecutionMetadata};

pub(crate) const ASK_USER_REQUESTED_EVENT: &str = "ask-user-requested";

/// Model-supplied choices must be between 2 and 3; the app-owned `Other`
/// option is appended automatically, giving 3 or 4 total options.
const MIN_MODEL_CHOICES: usize = 2;
const MAX_MODEL_CHOICES: usize = 3;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AskUserRequest {
    pub question_id: String,
    pub session_id: Option<String>,
    /// Backend-derived workspace binding at question time, so a user answer
    /// can arm only a denial recorded against this same workspace.
    pub workspace_root_id: Option<String>,
    pub question: String,
    pub choices: Vec<String>,
}

struct PendingAskUser {
    request: AskUserRequest,
    responder: tokio::sync::oneshot::Sender<AskUserAnswer>,
    order: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AskUserQuestionView {
    pub kind: String,
    pub question_id: String,
    pub session_id: Option<String>,
    pub question: String,
    pub choices: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct AskUserAnswer {
    /// The selected choice text, or the free-text `Other` answer.
    pub answer: String,
    /// Index into the MODEL's choices (not counting `Other`), or None when
    /// the user answered via the app-owned free-text option.
    pub choice_index: Option<usize>,
}

static PENDING: std::sync::LazyLock<Mutex<HashMap<String, PendingAskUser>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_PENDING_ORDER: AtomicU64 = AtomicU64::new(1);

fn pending_question_views(
    pending: &HashMap<String, PendingAskUser>,
    session_id: Option<&str>,
) -> Vec<AskUserQuestionView> {
    let mut rows = pending
        .values()
        .filter(|entry| {
            session_id
                .map(|session_id| entry.request.session_id.as_deref() == Some(session_id))
                .unwrap_or(true)
        })
        .map(|entry| {
            (
                entry.order,
                AskUserQuestionView {
                    kind: "requested".to_string(),
                    question_id: entry.request.question_id.clone(),
                    session_id: entry.request.session_id.clone(),
                    question: entry.request.question.clone(),
                    choices: entry.request.choices.clone(),
                },
            )
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(order, _)| *order);
    rows.into_iter().map(|(_, view)| view).collect()
}

/// Tauri command: recover pending questions after a missed event, session
/// switch, renderer remount, or listener startup failure. The backend registry
/// is the source of truth; the frontend event is only the fast path.
#[tauri::command]
pub fn list_pending_ask_user(session_id: Option<String>) -> Result<Vec<AskUserQuestionView>, String> {
    let pending = PENDING
        .lock()
        .map_err(|error| format!("ask_user registry unavailable: {error}"))?;
    Ok(pending_question_views(&pending, session_id.as_deref()))
}

pub(crate) fn validate_ask_user_arguments(
    args: &BTreeMap<String, Value>,
) -> Result<(String, Vec<String>), String> {
    let question = string_arg(args, "question")?
        .trim()
        .to_string();
    if question.is_empty() {
        return Err(crate::tool_loop::ToolLoopError::new(
            "ask_user_invalid_request",
            None,
            false,
        )
        .detail("reason", "ask_user requires a non-empty question")
        .to_string());
    }
    let raw_choices = args
        .get("choices")
        .or_else(|| args.get("options"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            crate::tool_loop::ToolLoopError::new("ask_user_invalid_request", None, false)
                .detail("reason", "ask_user requires a choices array of 2-3 strings")
                .to_string()
        })?;
    let choices: Vec<String> = raw_choices
        .iter()
        .map(|value| value.as_str().unwrap_or_default().trim().to_string())
        .filter(|choice| !choice.is_empty())
        .collect();
    if choices.len() < MIN_MODEL_CHOICES || choices.len() > MAX_MODEL_CHOICES {
        return Err(crate::tool_loop::ToolLoopError::new(
            "ask_user_invalid_request",
            None,
            false,
        )
        .detail(
            "reason",
            format!(
                "ask_user accepts exactly {MIN_MODEL_CHOICES}-{MAX_MODEL_CHOICES} choices (the app-owned Other option is added automatically); got {}",
                choices.len()
            ),
        )
        .to_string());
    }
    Ok((question, choices))
}

/// Main/non-worker only in this pass. A worker session cannot interrupt the
/// user with questions; its escalation path arrives with lease widening.
fn ensure_main_session(
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<(), String> {
    let Some(session_id) = metadata.session_id.as_deref() else {
        return Ok(());
    };
    let worker_owned =
        crate::worker_workspace::resolve_worker_execution_context(paths, session_id)
            .map_err(|error| {
                format!("worker execution context could not be resolved for {session_id}: {error}")
            })?
            .is_some();
    if worker_owned {
        return Err(crate::tool_loop::ToolLoopError::new(
            "ask_user_worker_unsupported",
            None,
            false,
        )
        .detail(
            "reason",
            "ask_user is unavailable to isolated workers in this pass; report the question through the run's own result instead",
        )
        .to_string());
    }
    Ok(())
}

pub(crate) async fn execute_ask_user(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    ensure_main_session(paths, metadata)?;
    let (question, choices) = validate_ask_user_arguments(args)?;
    let question_id = format!("ask-{}", uuid::Uuid::new_v4());
    let workspace_root_id = metadata
        .working_root
        .as_deref()
        .map(Path::new)
        .map(crate::tool_loop::project_root_id);
    let request = AskUserRequest {
        question_id: question_id.clone(),
        session_id: metadata.session_id.clone(),
        workspace_root_id,
        question: question.clone(),
        choices: choices.clone(),
    };
    let (responder, receiver) = tokio::sync::oneshot::channel::<AskUserAnswer>();
    PENDING
        .lock()
        .map_err(|error| format!("ask_user registry unavailable: {error}"))?
        .insert(
            question_id.clone(),
            PendingAskUser {
                request,
                responder,
                order: NEXT_PENDING_ORDER.fetch_add(1, Ordering::Relaxed),
            },
        );

    let emitted = app.emit(
        ASK_USER_REQUESTED_EVENT,
        &serde_json::to_value(AskUserEventPayload {
            kind: "requested",
            question_id: &question_id,
            session_id: metadata.session_id.as_deref(),
            question: &question,
            choices: &choices,
        })
        .unwrap_or(Value::Null),
    );
    if let Err(error) = emitted {
        // A failed emit must not hang the run forever: drop the pending
        // question and return a typed error instead.
        if let Ok(mut pending) = PENDING.lock() {
            pending.remove(&question_id);
        }
        return Err(crate::tool_loop::ToolLoopError::new(
            "ask_user_request_failed",
            None,
            true,
        )
        .detail("rawError", error.to_string())
        .to_string());
    }

    let answer = match receiver.await {
        Ok(answer) => answer,
        Err(_) => {
            // The registry entry vanished without a response (app shutdown or
            // explicit cancel). Return a non-retryable "no answer" result so
            // the model knows the question was not answered.
            return Ok(json!({
                "questionId": question_id,
                "answered": false,
                "reason": "the question was cancelled or is no longer pending",
            }));
        }
    };

    Ok(json!({
        "questionId": question_id,
        "answered": true,
        "answer": answer.answer,
        "choiceIndex": answer.choice_index,
        "answeredViaOther": answer.choice_index.is_none(),
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AskUserEventPayload<'a> {
    kind: &'a str,
    question_id: &'a str,
    session_id: Option<&'a str>,
    question: &'a str,
    choices: &'a [String],
}

/// Tauri command: the user answered the modal. The selected choice text or
/// free-text answer is returned to the model; it grants no filesystem or
/// command authority by itself.
#[tauri::command]
pub async fn respond_ask_user(
    question_id: String,
    answer: String,
    choice_index: Option<usize>,
) -> Result<bool, String> {
    let pending = PENDING
        .lock()
        .map_err(|error| format!("ask_user registry unavailable: {error}"))?
        .remove(&question_id);
    let Some(pending) = pending else {
        return Ok(false);
    };
    // A user selection that resolves an ambiguity authorizes nothing. The
    // only side effect is the ephemeral, non-authoritative arm of a recently
    // recorded blocked operation when the exchange unambiguously names its
    // path: the retried call still has to pass the permission broker, where
    // the user decides again with the real operation in front of them.
    if let (Some(session_id), Some(workspace_root_id)) = (
        pending.request.session_id.as_deref(),
        pending.request.workspace_root_id.as_deref(),
    ) {
        let mut context_text = pending.request.question.clone();
        for choice in &pending.request.choices {
            context_text.push('\n');
            context_text.push_str(choice);
        }
        context_text.push('\n');
        context_text.push_str(&answer);
        crate::path_authority::arm_from_question_text(
            workspace_root_id,
            session_id,
            &context_text,
        );
    }
    let responder = pending.responder;
    let _ = responder.send(AskUserAnswer {
        answer,
        choice_index: choice_index.filter(|index| pending.request.choices.get(*index).is_some()),
    });
    Ok(true)
}

/// Model-visible schema contract: exactly 2-3 model choices are accepted, the
/// app-owned Other option is always appended, and a normal selection grants
/// no filesystem authority.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn modal_options(choices: &[String]) -> Vec<String> {
    let mut options = choices.to_vec();
    options.push("Other".to_string());
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(question: &str, choices: &[&str]) -> BTreeMap<String, Value> {
        let mut args = BTreeMap::new();
        args.insert(
            "question".to_string(),
            Value::String(question.to_string()),
        );
        args.insert(
            "choices".to_string(),
            Value::Array(
                choices
                    .iter()
                    .map(|choice| Value::String(choice.to_string()))
                    .collect(),
            ),
        );
        args
    }

    #[test]
    fn accepts_two_model_choices() {
        let (question, choices) =
            validate_ask_user_arguments(&args("Which database?", &["postgres", "sqlite"]))
                .expect("2 choices are valid");
        assert_eq!(question, "Which database?");
        assert_eq!(choices.len(), 2);
    }

    #[test]
    fn accepts_three_model_choices() {
        validate_ask_user_arguments(&args(
            "Proceed?",
            &["replace", "preserve", "abort"],
        ))
        .expect("3 choices are valid");
    }

    #[test]
    fn rejects_one_and_four_model_choices() {
        assert!(validate_ask_user_arguments(&args("Q?", &["only"])).is_err());
        assert!(
            validate_ask_user_arguments(&args("Q?", &["a", "b", "c", "d"])).is_err()
        );
    }

    #[test]
    fn missing_choices_is_the_existing_typed_non_retryable_validation_error() {
        let mut malformed = BTreeMap::new();
        malformed.insert("question".to_string(), Value::String("Which approach?".to_string()));

        let error = validate_ask_user_arguments(&malformed).expect_err("choices are required");
        assert!(error.contains("\"code\":\"ask_user_invalid_request\""), "{error}");
        assert!(error.contains("\"retryable\":false"), "{error}");
    }

    #[test]
    fn rejects_empty_question() {
        assert!(validate_ask_user_arguments(&args("  ", &["a", "b"])).is_err());
    }

    #[test]
    fn other_is_always_app_owned_and_last() {
        let options = modal_options(&["a".to_string(), "b".to_string()]);
        assert_eq!(options.len(), 3);
        assert_eq!(options.last().map(String::as_str), Some("Other"));
        // The model cannot remove or rename it: modal_options always appends.
        let renamed = modal_options(&["a", "b", "Other"].map(String::from).as_slice());
        assert_eq!(renamed.len(), 4);
    }

    #[test]
    fn pending_question_hydration_is_session_scoped_and_ordered() {
        fn pending(id: &str, session_id: &str, order: u64) -> PendingAskUser {
            let (responder, _receiver) = tokio::sync::oneshot::channel();
            PendingAskUser {
                request: AskUserRequest {
                    question_id: id.to_string(),
                    session_id: Some(session_id.to_string()),
                    workspace_root_id: None,
                    question: format!("question {id}"),
                    choices: vec!["a".to_string(), "b".to_string()],
                },
                responder,
                order,
            }
        }

        let pending = HashMap::from([
            ("q-2".to_string(), pending("q-2", "sess-a", 2)),
            ("q-other".to_string(), pending("q-other", "sess-b", 0)),
            ("q-1".to_string(), pending("q-1", "sess-a", 1)),
        ]);
        let views = pending_question_views(&pending, Some("sess-a"));
        assert_eq!(
            views.iter().map(|view| view.question_id.as_str()).collect::<Vec<_>>(),
            vec!["q-1", "q-2"]
        );
        assert!(views.iter().all(|view| view.kind == "requested"));
        assert!(views
            .iter()
            .all(|view| view.session_id.as_deref() == Some("sess-a")));
    }

    #[test]
    fn requested_event_uses_renderer_camel_case_keys() {
        let value = serde_json::to_value(AskUserEventPayload {
            kind: "requested",
            question_id: "ask-1",
            session_id: Some("sess-1"),
            question: "Proceed?",
            choices: &["yes".to_string(), "no".to_string()],
        })
        .expect("event payload serializes");

        assert_eq!(value["questionId"], "ask-1");
        assert_eq!(value["sessionId"], "sess-1");
        assert!(value.get("question_id").is_none());
        assert!(value.get("session_id").is_none());
    }

    #[test]
    fn a_normal_selection_grants_no_filesystem_authority() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_for_tests();
        crate::path_authority::reset_additional_roots_for_tests();
        // Simulate the answer path's authority review for a question that
        // names no recorded denial: nothing is armed, nothing is added.
        let armed = crate::path_authority::arm_from_question_text(
            "root-id",
            "sess",
            "Which database should I modify?",
        );
        assert!(armed.is_none());
        assert!(crate::path_authority::list_additional_roots("root-id").is_empty());
    }

    #[test]
    fn the_retry_resolution_arms_only_the_matching_blocked_operation() {
        crate::path_authority::reset_for_tests();
        let id = crate::path_authority::record_denial(
            "write_file",
            "write",
            "e:\\outside\\run_proxy.py",
            "e:\\outside",
            "root-id",
            "sess-1",
        );
        // The user's answer, the question, and the model's choices together
        // name exactly one recent denial for this session.
        let context_text = "Write the free-proxy helper script to the tool directory?\n\
                            I try the write tool again, you receive a permission request\n\
                            retry the operation\n\
                            e:\\outside\\run_proxy.py";
        let armed = crate::path_authority::arm_from_question_text("root-id", "sess-1", context_text)
            .expect("the unambiguous question arms the matching denial");
        assert_eq!(armed.blocked_operation_id, id);
        assert!(armed.intent_note.is_some());
        // The armed state is not authority: no additional roots appeared.
        assert!(crate::path_authority::list_additional_roots("root-id").is_empty());
    }
}
