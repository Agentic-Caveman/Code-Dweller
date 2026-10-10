use crate::{
    autonomous::AutonomousState,
    commands::{CommandError, CommandResult},
    inference::{self, GenerateParams, InferenceLane, InferenceState, InferenceToolConfig},
    paths::CodeDwellerPaths,
    session_identity::OwnerIdentity,
    session_runtime::{ForegroundLease, RequestCancellation, SessionRuntimeRegistry},
    sessions::{self, PersistedMessage, RunSessionAccounting},
    sidecar::{self, LlamaSidecarState},
    subscription::SubscriptionState,
    tools::ToolExecutionMetadata,
};
use serde_json::json;
use std::sync::Arc;
use tauri::{AppHandle, Manager};
use uuid::Uuid;

const SCHEDULED_TURN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

pub(crate) struct AutomationTurnOutcome {
    pub request_id: String,
    pub summary: String,
}

struct ScheduledForegroundGuard<'a> {
    registry: &'a SessionRuntimeRegistry,
    lease: Option<ForegroundLease>,
}

impl<'a> ScheduledForegroundGuard<'a> {
    fn acquire(
        registry: &'a SessionRuntimeRegistry,
        session_id: &str,
        request_id: &str,
    ) -> CommandResult<Self> {
        let lease = registry.register_foreground(OwnerIdentity {
            session_id: session_id.to_string(),
            project_id: None,
            request_id: Some(request_id.to_string()),
            run_id: None,
            subagent_id: None,
            server_id: None,
            parent_session_id: None,
        })?;
        Ok(Self { registry, lease: Some(lease) })
    }

    fn cancellation(&self) -> Arc<RequestCancellation> {
        self.lease.as_ref().expect("scheduled foreground lease missing").cancellation.clone()
    }

    fn finish(&mut self) {
        if let Some(lease) = self.lease.take() {
            let _ = self.registry.finish_request(&lease.owner);
        }
    }
}

impl Drop for ScheduledForegroundGuard<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

fn stage_scheduled_user_message(request_id: &str, payload: &str) -> PersistedMessage {
    PersistedMessage::agent_turn(
        format!("automation-user:{request_id}"),
        "user",
        payload,
    )
    .with_request_id(Some(request_id.to_string()))
}

/// Execute one ordinary CAVEMAN turn in an existing durable session. Pulse and
/// /loop share this path; payload construction is deliberately a separate
/// argument so future Pulse state/inbox context can be assembled upstream.
pub(crate) async fn run_session_turn(
    app: &AppHandle,
    session_id: &str,
    payload: String,
    pulse_execution_id: Option<&str>,
) -> CommandResult<AutomationTurnOutcome> {
    let paths = app
        .try_state::<CodeDwellerPaths>()
        .ok_or_else(|| CommandError::SessionFailed("paths state unavailable".to_string()))?;
    let sidecar = app
        .try_state::<LlamaSidecarState>()
        .ok_or_else(|| CommandError::InferenceFailed("sidecar state unavailable".to_string()))?;
    let inference_state = app
        .try_state::<InferenceState>()
        .ok_or_else(|| CommandError::InferenceFailed("inference state unavailable".to_string()))?;
    let session_runtime = app
        .try_state::<SessionRuntimeRegistry>()
        .ok_or_else(|| CommandError::InferenceFailed("session runtime state unavailable".to_string()))?;
    let autonomous = app
        .try_state::<AutonomousState>()
        .ok_or_else(|| CommandError::PermissionFailed("permission state unavailable".to_string()))?;
    let subscription = app
        .try_state::<SubscriptionState>()
        .ok_or_else(|| CommandError::InferenceFailed("subscription state unavailable".to_string()))?;
    let browser = app.try_state::<crate::browser_controller::BrowserControllerState>();

    let request_id = format!("automation-{session_id}-{}", Uuid::new_v4());
    let mut foreground = ScheduledForegroundGuard::acquire(
        session_runtime.inner(),
        session_id,
        &request_id,
    )?;

    let interaction_mode = sessions::session_interaction_mode(paths.inner(), session_id)?;
    let permission_mode = sessions::session_permission_mode(paths.inner(), session_id)?;
    autonomous.seed_permission_mode(session_id, &permission_mode);

    let assistant_message_id = format!("automation-assistant:{request_id}");
    let staged_user_message = stage_scheduled_user_message(&request_id, &payload);

    let system_prompt = match interaction_mode.as_str() {
        "agentic" => crate::boot::agentic_caveman_prompt_for_paths(paths.inner()),
        "code" => crate::boot::code_dweller_prompt_for_paths(paths.inner()),
        _ => crate::boot::caveman_prompt_for_paths(paths.inner()),
    }
    .unwrap_or_else(|_| "You are CAVEMAN in an ordinary Code Dweller session.".to_string());
    let mut messages = sessions::session_model_messages(paths.inner(), session_id)?;
    messages.push(json!({"role": "user", "content": payload}));
    messages.insert(0, json!({"role": "system", "content": system_prompt}));

    let generation = inference::generate_scheduled_session_turn(
        app,
        paths.inner(),
        sidecar.inner(),
        inference_state.inner(),
        autonomous.inner(),
        subscription.inner(),
        browser.as_ref().map(|state| state.inner()),
        InferenceToolConfig {
            enabled: true,
            model_tool_transport_policy: None,
            metadata: Some(ToolExecutionMetadata {
                host_message_id: Some(assistant_message_id.clone()),
                session_id: Some(session_id.to_string()),
                interaction_mode: Some(interaction_mode),
                ..ToolExecutionMetadata::default()
            }),
            allowed_tools: crate::tools::default_chat_tool_names(),
            transcript_requirement: inference::TranscriptRequirement::Settings,
            tool_choice_override: None,
        },
        messages,
        GenerateParams {
            lane: InferenceLane::Chat,
            automation_session_route: true,
            pulse_execution_id: pulse_execution_id.map(str::to_string),
            ..GenerateParams::default()
        },
        request_id.clone(),
        foreground.cancellation(),
        staged_user_message,
    );
    let result = match tokio::time::timeout(SCHEDULED_TURN_TIMEOUT, generation).await {
        Ok(result) => result,
        Err(_) => {
            inference::abandon_scheduled_request(inference_state.inner(), session_id, &request_id);
            Err(CommandError::InferenceFailed("scheduled session turn timed out".to_string()))
        }
    };

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            if let Some(execution_id) = pulse_execution_id {
                sidecar.pool.release_session_slot(session_id);
                inference::release_scheduled_session_local_residency(inference_state.inner(), session_id);
                sidecar::finalize_pulse_execution(app, paths.inner(), sidecar.inner(), execution_id).await;
            }
            foreground.finish();
            return Err(error);
        }
    };
    if outcome.done.finish_reason.as_deref() == Some("abort") {
        if let Some(execution_id) = pulse_execution_id {
            sidecar.pool.release_session_slot(session_id);
            inference::release_scheduled_session_local_residency(inference_state.inner(), session_id);
            sidecar::finalize_pulse_execution(app, paths.inner(), sidecar.inner(), execution_id).await;
        }
        foreground.finish();
        return Err(crate::commands::InferenceCallFailure::new(
            crate::commands::InferenceFailureCode::UserCancelled,
            None,
            None,
            "scheduled session turn cancelled",
        ));
    }
    let accounting = inference::inference_status_for_session(
        sidecar.inner(),
        inference_state.inner(),
        Some(session_id),
    );
    let summary = if outcome.generated_content.trim().is_empty() {
        "Turn finished without textual output.".to_string()
    } else {
        outcome.generated_content.clone()
    };
    let commit = sessions::complete_automation_turn(
        paths.inner(),
        session_id,
        PersistedMessage::agent_turn_with_execution(
            assistant_message_id,
            "assistant",
            &summary,
            Some(outcome.generated_reasoning),
            outcome.done.native_tool_transcript,
        ),
        RunSessionAccounting {
            token_count: accounting.cumulative_inferred_tokens,
            context_size: accounting.context_used,
            model_id: (!accounting.model_id.trim().is_empty()).then_some(accounting.model_id),
            model_route: (!accounting.route.trim().is_empty()).then_some(accounting.route),
            model_context_max: (accounting.context_max > 0).then_some(accounting.context_max),
            context_composition: accounting
                .context_composition
                .as_ref()
                .and_then(|value| serde_json::to_value(value).ok()),
            session_usage: accounting
                .session_usage
                .as_ref()
                .and_then(|value| serde_json::to_value(value).ok()),
        },
    );
    // A scheduled Pulse is the sole exception to normal persistent CAVEMAN
    // slot retention. Commit the complete activity first, then finalize on
    // success or persistence failure alike.
    if let Some(execution_id) = pulse_execution_id {
        sidecar.pool.release_session_slot(session_id);
        inference::release_scheduled_session_local_residency(inference_state.inner(), session_id);
        sidecar::finalize_pulse_execution(app, paths.inner(), sidecar.inner(), execution_id).await;
    }
    foreground.finish();
    commit?;
    Ok(AutomationTurnOutcome { request_id, summary })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_foreground_guard_blocks_same_session_but_not_other_sessions() {
        let registry = SessionRuntimeRegistry::default();
        let mut scheduled = ScheduledForegroundGuard::acquire(&registry, "session-a", "scheduled-a").unwrap();

        let same_session = registry.register_foreground(OwnerIdentity {
            session_id: "session-a".to_string(), project_id: None, request_id: Some("user-a".to_string()),
            run_id: None, subagent_id: None, server_id: None, parent_session_id: None,
        });
        assert!(matches!(same_session, Err(CommandError::SessionRequestConflict(_))));
        let other_session = registry.register_foreground(OwnerIdentity {
            session_id: "session-b".to_string(), project_id: None, request_id: Some("user-b".to_string()),
            run_id: None, subagent_id: None, server_id: None, parent_session_id: None,
        }).unwrap();

        scheduled.finish();
        assert!(registry.request_owner("scheduled-a").is_none());
        assert_eq!(registry.request_owner("user-b").unwrap().session_id, "session-b");
        registry.finish_request(&other_session.owner).unwrap();
    }

    #[test]
    fn repeated_deferred_staging_does_not_mutate_session_history() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "automation-turn-test".to_string(),
            source,
        );
        paths.ensure_directories().unwrap();
        crate::sessions::ensure_session(&paths, "sess-deferred", "Deferred").unwrap();
        let before = crate::sessions::session_model_messages(&paths, "sess-deferred").unwrap();

        for attempt in 0..5 {
            let _staged = stage_scheduled_user_message(
                &format!("deferred-{attempt}"),
                "check the PRs",
            );
        }

        let after = crate::sessions::session_model_messages(&paths, "sess-deferred").unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn dropping_scheduled_guard_releases_only_its_exact_request() {
        let registry = SessionRuntimeRegistry::default();
        let scheduled = ScheduledForegroundGuard::acquire(&registry, "session-a", "scheduled-a").unwrap();
        let other = registry.register_foreground(OwnerIdentity {
            session_id: "session-b".to_string(), project_id: None, request_id: Some("user-b".to_string()),
            run_id: None, subagent_id: None, server_id: None, parent_session_id: None,
        }).unwrap();

        drop(scheduled);

        assert!(registry.request_owner("scheduled-a").is_none());
        assert_eq!(registry.request_owner("user-b").unwrap().session_id, "session-b");
        registry.finish_request(&other.owner).unwrap();
    }
}
