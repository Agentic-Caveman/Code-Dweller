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
pub(crate) const PULSE_FALLBACK_BLOCKED_PRIOR_TURN_PROGRESS: &str = "pulse_fallback_blocked_prior_turn_progress";

/// The deadline covers the scheduled turn after its normal inference
/// recovery attempts. A later Pulse model may be tried only when the
/// progress guard below confirms the prior attempt did not start work.
fn scheduled_hard_timeout_error() -> CommandError {
    crate::commands::InferenceCallFailure::new(
        crate::commands::InferenceFailureCode::ProviderTimeout,
        None,
        None,
        "scheduled session turn reached its 30-minute execution deadline",
    )
}

fn guard_pulse_fallback_after_turn_progress(
    error: CommandError,
    is_pulse: bool,
    had_prior_turn_progress: bool,
) -> CommandError {
    if is_pulse && had_prior_turn_progress {
        CommandError::InferenceFailed(format!(
            "{PULSE_FALLBACK_BLOCKED_PRIOR_TURN_PROGRESS}: the model emitted content or reasoning, or a tool was attempted; refusing to replay the turn without a resumable checkpoint"
        ))
    } else {
        error
    }
}

/// Display-only host diagnosis. A provider error's `detail` can contain the
/// complete HTTP response (including secrets), so never interpolate it into a
/// durable session or a later model prompt. Keep only stable typed failure
/// codes and the numeric HTTP status that the backend already classified.
fn safe_scheduled_failure_summary(error: &CommandError, had_progress: bool) -> String {
    let (reason, http_status) = match error {
        CommandError::InferenceCallFailed(failure) => (
            match failure.code {
                crate::commands::InferenceFailureCode::ProviderQuotaExhausted => "provider quota or payment limit exhausted",
                crate::commands::InferenceFailureCode::ProviderAuthenticationRejected => "provider rejected authentication",
                crate::commands::InferenceFailureCode::ProviderRateLimited => "provider rate limit reached",
                crate::commands::InferenceFailureCode::ProviderUnavailable => "provider unavailable",
                crate::commands::InferenceFailureCode::ProviderTimeout => "provider request timed out",
                crate::commands::InferenceFailureCode::TransportDisconnected => "provider connection disconnected",
                crate::commands::InferenceFailureCode::RouteUnavailable => "model route unavailable",
                crate::commands::InferenceFailureCode::UserCancelled => "request cancelled",
                _ => "model request failed",
            },
            failure.http_status,
        ),
        CommandError::ContextCapacityExhausted(_) | CommandError::CompactFailed(_) =>
            ("context capacity or compaction could not complete", None),
        CommandError::LocalModelCapacityExhausted(_) | CommandError::LocalModelStartResourceFailure(_) =>
            ("local model capacity unavailable", None),
        CommandError::ModelProviderDisconnected(_) | CommandError::ModelLoadFailed(_)
            | CommandError::ModelProfileFailed(_) => ("model unavailable", None),
        _ => ("model execution failed", None),
    };
    let http = http_status.map_or_else(String::new, |status| format!(" (HTTP {status})"));
    let progress = if had_progress {
        " Automatic fallback was blocked because output or tool activity had already begun."
    } else { "" };
    format!("Pulse model attempt failed: {reason}{http}. No assistant answer was committed.{progress}")
}

pub(crate) struct AutomationTurnOutcome {
    pub request_id: String,
    pub summary: String,
    /// The route that actually generated this successful turn, not whatever
    /// binding the session might hold after a concurrent settings change.
    pub completed_model_id: String,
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

fn stage_scheduled_user_message(
    request_id: &str,
    payload: &str,
    pulse_execution_id: Option<&str>,
) -> PersistedMessage {
    PersistedMessage::agent_turn(
        format!("automation-user:{}", pulse_execution_id.unwrap_or(request_id)),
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
    // Scheduled turns bypass the ordinary chat entry point that normally
    // resolves the session's per-role reasoning choice. Pass the stored Main
    // choice explicitly so each Pulse fallback rank uses its own configured
    // reasoning setting rather than a previous model's global/default value.
    let selected_reasoning_effort =
        sessions::stored_session_bindings(paths.inner(), session_id).caveman_reasoning_effort;
    autonomous.seed_permission_mode(session_id, &permission_mode);

    let assistant_message_id = format!("automation-assistant:{request_id}");
    let staged_user_message = stage_scheduled_user_message(&request_id, &payload, pulse_execution_id);

    let system_prompt = match interaction_mode.as_str() {
        "agentic" => crate::boot::agentic_caveman_prompt_for_paths(paths.inner()),
        "code" => crate::boot::code_dweller_prompt_for_paths(paths.inner()),
        _ => crate::boot::caveman_prompt_for_paths(paths.inner()),
    }
    .unwrap_or_else(|_| "You are CAVEMAN in an ordinary Code Dweller session.".to_string());
    let mut messages = if let Some(execution_id) = pulse_execution_id {
        // Same Pulse tick, different ranked model: earlier provider send has
        // already persisted the user prompt under this execution identity.
        // Reuse it in history instead of adding a second user turn.
        sessions::pulse_attempt_model_messages(paths.inner(), session_id, execution_id, &payload)?
    } else {
        let mut messages = sessions::session_model_messages(paths.inner(), session_id)?;
        messages.push(json!({"role": "user", "content": payload}));
        messages
    };
    messages.insert(0, json!({"role": "system", "content": system_prompt}));

    crate::execution_stream::register_scheduled_request_tool_activity(&request_id);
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
            // Pulse owns terminal model recovery and its future schedule.
            // A provider-level terminal hold must not preempt ranked fallback
            // or permanently block the next scheduled tick at rank #1.
            pulse_model_fallback: pulse_execution_id.is_some(),
            reasoning_effort: selected_reasoning_effort,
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
            Err(scheduled_hard_timeout_error())
        }
    };

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            // This marker now includes ALL emitted model content/reasoning and
            // any started tool call. A new request cannot replay any of it.
            let had_prior_turn_progress = crate::execution_stream::take_scheduled_tool_activity(&request_id);
            // Scheduled user input is persisted before the first provider
            // send. A terminal rejection (HTTP 402 included) otherwise leaves
            // only that prompt in the session; success is the sole caller of
            // complete_automation_turn. Persist a clearly host-owned failure
            // record, never synthetic assistant text or raw provider detail.
            let evidence_write = if pulse_execution_id.is_some() {
                sessions::record_automation_turn_failure(
                    paths.inner(), session_id, &assistant_message_id, &request_id,
                    &safe_scheduled_failure_summary(&error, had_prior_turn_progress),
                    "Host runtime diagnosis; not an assistant response",
                )
            } else { Ok(()) };
            if let Some(execution_id) = pulse_execution_id {
                sidecar.pool.release_session_slot(session_id);
                inference::release_scheduled_session_local_residency(inference_state.inner(), session_id);
                sidecar::finalize_pulse_execution(app, paths.inner(), sidecar.inner(), execution_id).await;
            }
            foreground.finish();
            evidence_write?;
            return Err(guard_pulse_fallback_after_turn_progress(
                error, pulse_execution_id.is_some(), had_prior_turn_progress,
            ));
        }
    };
    if outcome.done.finish_reason.as_deref() == Some("abort") {
        crate::execution_stream::take_scheduled_tool_activity(&request_id);
        let evidence_write = if pulse_execution_id.is_some() {
            sessions::record_automation_turn_failure(
                paths.inner(), session_id, &assistant_message_id, &request_id,
                "Pulse model attempt cancelled. No assistant answer was committed.",
                "Host cancellation record; not an assistant response",
            )
        } else { Ok(()) };
        if let Some(execution_id) = pulse_execution_id {
            sidecar.pool.release_session_slot(session_id);
            inference::release_scheduled_session_local_residency(inference_state.inner(), session_id);
            sidecar::finalize_pulse_execution(app, paths.inner(), sidecar.inner(), execution_id).await;
        }
        foreground.finish();
        evidence_write?;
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
    let completed_model_id = outcome.route_binding.model_id.clone();
    let commit = sessions::complete_automation_turn(
        paths.inner(),
        session_id,
        PersistedMessage::agent_turn_with_execution(
            assistant_message_id,
            "assistant",
            &summary,
            Some(outcome.generated_reasoning),
            outcome.done.native_tool_transcript,
        ).with_request_id(Some(request_id.clone())),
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
    crate::execution_stream::take_scheduled_tool_activity(&request_id);
    commit?;
    Ok(AutomationTurnOutcome { request_id, summary, completed_model_id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_402_is_visible_as_code_only_host_diagnostic_without_provider_secrets() {
        let failure = crate::commands::InferenceCallFailure::provider(
            402, None,
            r#"{"error":{"message":"Payment required for account sk-test-secret123"}}"#,
        );
        let summary = safe_scheduled_failure_summary(&failure, false);
        assert!(summary.contains("HTTP 402"));
        assert!(summary.contains("quota or payment limit exhausted"));
        assert!(summary.contains("No assistant answer was committed"));
        assert!(!summary.contains("sk-test-secret123"));
        assert!(!summary.contains("Payment required for account"));
        let unsafe_to_replay = safe_scheduled_failure_summary(&failure, true);
        assert!(unsafe_to_replay.contains("Automatic fallback was blocked"));
    }

    #[test]
    fn unknown_error_text_is_not_copied_into_persisted_pulse_diagnostics() {
        let error = CommandError::InferenceFailed("secret=unknown-secret-value".to_string());
        let summary = safe_scheduled_failure_summary(&error, false);
        assert_eq!(summary, "Pulse model attempt failed: model execution failed. No assistant answer was committed.");
        assert!(!summary.contains("unknown-secret-value"));
    }

    #[test]
    fn ranked_attempts_share_one_durable_pulse_prompt_identity() {
        let first = stage_scheduled_user_message(
            "automation-session-first", "check", Some("pulse-execution-tick-1"),
        );
        let next = stage_scheduled_user_message(
            "automation-session-next", "check", Some("pulse-execution-tick-1"),
        );
        let other_tick = stage_scheduled_user_message(
            "automation-session-third", "check", Some("pulse-execution-tick-2"),
        );
        assert_eq!(first.id(), "automation-user:pulse-execution-tick-1");
        assert_eq!(first.id(), next.id());
        assert_ne!(first.id(), other_tick.id());
        assert_ne!(serde_json::to_value(&first).unwrap()["requestId"],
            serde_json::to_value(&next).unwrap()["requestId"],
            "each provider attempt keeps its own request accounting");
        let ordinary = stage_scheduled_user_message("automation-loop-1", "check", None);
        assert_eq!(ordinary.id(), "automation-user:automation-loop-1");
    }

    #[test]
    fn scheduled_timeout_is_typed_and_retryable_only_before_turn_progress() {
        let no_progress_id = "automation-test-no-progress-timeout";
        crate::execution_stream::register_scheduled_request_tool_activity(no_progress_id);
        let no_progress = crate::execution_stream::take_scheduled_tool_activity(no_progress_id);
        assert!(!no_progress);
        let error = guard_pulse_fallback_after_turn_progress(
            scheduled_hard_timeout_error(), true, no_progress,
        );
        assert!(matches!(error, CommandError::InferenceCallFailed(ref failure)
            if failure.code == crate::commands::InferenceFailureCode::ProviderTimeout));

        let text_id = "automation-test-content-timeout";
        crate::execution_stream::register_scheduled_request_tool_activity(text_id);
        // Called by inference::emit_token for content and reasoning alike.
        crate::execution_stream::note_scheduled_model_progress(text_id);
        let progressed = crate::execution_stream::take_scheduled_tool_activity(text_id);
        assert!(progressed);
        let blocked = guard_pulse_fallback_after_turn_progress(
            scheduled_hard_timeout_error(), true, progressed,
        );
        assert!(matches!(blocked, CommandError::InferenceFailed(ref detail)
            if detail.starts_with(PULSE_FALLBACK_BLOCKED_PRIOR_TURN_PROGRESS)));
    }

    #[test]
    fn reasoning_progress_also_blocks_retry_without_contaminating_other_requests() {
        let reasoning_id = "automation-test-reasoning-progress";
        let untouched_id = "automation-test-unrelated-request";
        crate::execution_stream::register_scheduled_request_tool_activity(reasoning_id);
        crate::execution_stream::register_scheduled_request_tool_activity(untouched_id);
        crate::execution_stream::note_scheduled_model_progress(reasoning_id);
        assert!(crate::execution_stream::take_scheduled_tool_activity(reasoning_id));
        assert!(!crate::execution_stream::take_scheduled_tool_activity(untouched_id));
        assert!(!crate::execution_stream::take_scheduled_tool_activity(reasoning_id));
    }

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
                None,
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
