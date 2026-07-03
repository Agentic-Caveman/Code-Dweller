use crate::execution_stream::{
    ProvenanceDecision, ProvenanceEnvelope, ProvenanceSourceComponent, ProvenanceTrigger,
    RedactionState, RuntimeEvent, RuntimeEventBuilder, RuntimeEventProvenance, RuntimeEventSource,
    RuntimeEventType, RuntimeEventVisibility,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone)]
pub(crate) struct NormalizedStreamForFinalization {
    pub request_id: String,
    pub run_id: String,
    pub visible_text: String,
    pub reasoning_text: String,
    pub tool_narration_text: String,
    pub planner_control_text: String,
    pub tool_control_text: String,
    pub block_reason: Option<String>,
    pub events: Vec<RuntimeEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssistantFinalizationStatus {
    Completed,
    Blocked,
}

impl AssistantFinalizationStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AssistantFinalizedPayload {
    pub status: String,
    pub reason: Option<String>,
    pub committed: bool,
    pub visible_char_count: usize,
    pub reasoning_suppressed: bool,
    pub tool_narration_suppressed: bool,
    pub planner_control_suppressed: bool,
    pub tool_control_suppressed: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct FinalizedAssistantMessage {
    pub assistant_content: Option<String>,
    pub status: AssistantFinalizationStatus,
    pub reason: Option<String>,
    pub events: Vec<RuntimeEvent>,
}

pub(crate) fn finalize_assistant_message(
    normalized: NormalizedStreamForFinalization,
) -> FinalizedAssistantMessage {
    let mut builder = RuntimeEventBuilder::new(&normalized.request_id, &normalized.run_id);
    let visible = normalized.visible_text.clone();
    let trimmed_visible = visible.trim();
    let inherited_block = normalized.block_reason.clone();
    let hidden_only = trimmed_visible.is_empty()
        && (!normalized.reasoning_text.is_empty()
            || !normalized.tool_narration_text.is_empty()
            || !normalized.planner_control_text.is_empty()
            || !normalized.tool_control_text.is_empty());
    let guard_reason = final_answer_guard_reason(trimmed_visible, &normalized);
    let reason = inherited_block
        .or(guard_reason)
        .or_else(|| hidden_only.then(|| "missing_visible_final_answer".to_string()));
    let status = if reason.is_some() {
        AssistantFinalizationStatus::Blocked
    } else {
        AssistantFinalizationStatus::Completed
    };
    let assistant_content = (status == AssistantFinalizationStatus::Completed).then_some(visible);
    let payload = AssistantFinalizedPayload {
        status: status.as_str().to_string(),
        reason: reason.clone(),
        committed: assistant_content.is_some(),
        visible_char_count: assistant_content
            .as_ref()
            .map(|content| content.chars().count())
            .unwrap_or(0),
        reasoning_suppressed: !normalized.reasoning_text.is_empty(),
        tool_narration_suppressed: !normalized.tool_narration_text.is_empty(),
        planner_control_suppressed: !normalized.planner_control_text.is_empty(),
        tool_control_suppressed: !normalized.tool_control_text.is_empty(),
    };
    let provenance = finalization_provenance(&builder, &normalized, &payload);
    let mut events = normalized.events;
    events.push(builder.event(
        RuntimeEventType::AssistantFinalized,
        RuntimeEventSource::Finalizer,
        RuntimeEventVisibility::Timeline,
        serde_json::to_value(&payload).unwrap_or_else(|_| json!({})),
        provenance,
    ));

    FinalizedAssistantMessage {
        assistant_content,
        status,
        reason,
        events,
    }
}

fn final_answer_guard_reason(
    trimmed_visible: &str,
    normalized: &NormalizedStreamForFinalization,
) -> Option<String> {
    if trimmed_visible.is_empty() {
        return None;
    }
    let lower = trimmed_visible.to_ascii_lowercase();
    let contains_control = [
        "%%plan_start%%",
        "%%plan_end%%",
        "<tool_call",
        "</tool_call",
        "<tool_code",
        "</tool_code",
        "runtime_normalized",
        "assistantfinalized",
        "provenance",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if contains_control {
        return Some("non_user_facing_control_content".to_string());
    }
    let has_reasoning_tag = [
        "<think>",
        "</think>",
        "<reasoning>",
        "</reasoning>",
        "<thought>",
        "</thought>",
    ]
    .iter()
    .any(|tag| lower.contains(tag));
    if has_reasoning_tag {
        return Some("reasoning_tag_in_visible_content".to_string());
    }
    let starts_internal = [
        "we need answer to user",
        "need inspect",
        "need to inspect",
        "let's inspect",
        "lets inspect",
        "let's ",
        "we need ",
        "i need ",
    ]
    .iter()
    .any(|prefix| lower.trim_start().starts_with(prefix));
    let has_control_lane = !normalized.planner_control_text.is_empty()
        || !normalized.tool_control_text.is_empty()
        || !normalized.tool_narration_text.is_empty();
    if starts_internal && has_control_lane {
        return Some("internal_reasoning_progress_not_final_answer".to_string());
    }
    None
}

fn finalization_provenance(
    builder: &RuntimeEventBuilder,
    normalized: &NormalizedStreamForFinalization,
    payload: &AssistantFinalizedPayload,
) -> RuntimeEventProvenance {
    let mut envelope = ProvenanceEnvelope::app_intervention(
        builder.request_id(),
        builder.run_id(),
        builder.next_sequence_preview(),
        ProvenanceTrigger::Finalization,
        if payload.committed {
            ProvenanceDecision::Finalized
        } else {
            ProvenanceDecision::Suppressed
        },
        ProvenanceSourceComponent::Finalizer,
    );
    envelope.raw_input_preview = Some(ProvenanceEnvelope::capped_preview(
        "visible",
        &normalized.visible_text,
    ));
    envelope.output_preview = payload
        .committed
        .then(|| ProvenanceEnvelope::capped_preview("assistant", &normalized.visible_text));
    envelope.allowed_reason = Some(
        payload
            .reason
            .clone()
            .unwrap_or_else(|| "final visible assistant content selected".to_string()),
    );
    envelope.redaction_state = RedactionState::Redacted;
    RuntimeEventProvenance::Envelope(envelope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_stream::{
        ExecutionEvent, ExecutionEventType, RuntimeEventProvenance, RuntimeEventType,
    };
    use crate::stream_normalizer::StreamNormalizer;

    fn normalized_from(chunks: &[&str]) -> NormalizedStreamForFinalization {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let mut events = Vec::new();
        for chunk in chunks {
            events.extend(normalizer.consume_visible_delta(chunk));
        }
        let finish = normalizer.finish();
        events.extend(finish.events);
        NormalizedStreamForFinalization {
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            visible_text: finish.visible_text,
            reasoning_text: finish.reasoning_text,
            tool_narration_text: String::new(),
            planner_control_text: finish.planner_control_text,
            tool_control_text: String::new(),
            block_reason: finish.block_reason,
            events,
        }
    }

    #[test]
    fn final_answer_excludes_reasoning() {
        let normalized = normalized_from(&["Answer <think>hidden</think>"]);
        let finalized = finalize_assistant_message(normalized);

        assert_eq!(finalized.assistant_content.as_deref(), Some("Answer "));
        assert!(!finalized.assistant_content.unwrap().contains("hidden"));
    }

    #[test]
    fn final_answer_excludes_reasoning_tags() {
        let normalized = normalized_from(&["<reasoning>hidden</reasoning>Final"]);
        let finalized = finalize_assistant_message(normalized);

        assert_eq!(finalized.assistant_content.as_deref(), Some("Final"));
        assert!(!finalized.assistant_content.unwrap().contains("<reasoning>"));
    }

    #[test]
    fn hidden_only_output_does_not_commit_blank_assistant_message() {
        let normalized = normalized_from(&["<think>hidden only</think>"]);
        let finalized = finalize_assistant_message(normalized);

        assert_eq!(finalized.assistant_content, None);
        assert_eq!(finalized.status, AssistantFinalizationStatus::Blocked);
        assert_eq!(
            finalized.reason.as_deref(),
            Some("missing_visible_final_answer")
        );
    }

    #[test]
    fn finalizer_blocks_permission_continuation_plan_payload() {
        let finalized = finalize_assistant_message(NormalizedStreamForFinalization {
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            visible_text: "</think>\n\n%%PLAN_START%%{\"tasks\":[]}%%PLAN_END%%".to_string(),
            reasoning_text: String::new(),
            tool_narration_text: String::new(),
            planner_control_text: String::new(),
            tool_control_text: String::new(),
            block_reason: None,
            events: Vec::new(),
        });

        assert_eq!(finalized.assistant_content, None);
        assert_eq!(finalized.status, AssistantFinalizationStatus::Blocked);
        assert_eq!(
            finalized.reason.as_deref(),
            Some("non_user_facing_control_content")
        );
    }

    #[test]
    fn finalizer_blocks_internal_progress_when_control_lanes_present() {
        let finalized = finalize_assistant_message(NormalizedStreamForFinalization {
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            visible_text: "We need answer to user. Need inspect files first.".to_string(),
            reasoning_text: String::new(),
            tool_narration_text: "calling read_file".to_string(),
            planner_control_text: String::new(),
            tool_control_text: String::new(),
            block_reason: None,
            events: Vec::new(),
        });

        assert_eq!(finalized.assistant_content, None);
        assert_eq!(finalized.status, AssistantFinalizationStatus::Blocked);
    }

    #[test]
    fn finalizer_blocks_tool_turn_narration_from_assistant_commit() {
        let finalized = finalize_assistant_message(NormalizedStreamForFinalization {
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            visible_text: "I will inspect the file first.".to_string(),
            reasoning_text: String::new(),
            tool_narration_text: String::new(),
            planner_control_text: String::new(),
            tool_control_text: "tool_call_turn_not_final_answer".to_string(),
            block_reason: Some("tool_call_turn_not_final_answer".to_string()),
            events: Vec::new(),
        });

        assert_eq!(finalized.assistant_content, None);
        assert_eq!(
            finalized.reason.as_deref(),
            Some("tool_call_turn_not_final_answer")
        );
    }

    #[test]
    fn assistant_finalized_event_contains_visible_final_answer_metadata() {
        let normalized = normalized_from(&["Final answer"]);
        let finalized = finalize_assistant_message(normalized);

        let event = finalized
            .events
            .iter()
            .find(|event| event.event_type == RuntimeEventType::AssistantFinalized)
            .expect("assistant finalized event");
        assert_eq!(event.payload["visibleCharCount"], 12);
        assert_eq!(event.payload["status"], "completed");
        assert_eq!(event.payload["committed"], true);
    }

    #[test]
    fn finalization_records_provenance_for_suppression() {
        let normalized = normalized_from(&["<think>hidden</think>Final"]);
        let finalized = finalize_assistant_message(normalized);

        let event = finalized
            .events
            .iter()
            .find(|event| event.event_type == RuntimeEventType::AssistantFinalized)
            .expect("assistant finalized event");
        assert!(matches!(
            event.provenance,
            RuntimeEventProvenance::Envelope(_)
        ));
        assert_eq!(event.payload["reasoningSuppressed"], true);
    }

    #[test]
    fn existing_execution_event_serialization_remains_unchanged() {
        let event = ExecutionEvent {
            event_type: ExecutionEventType::ReasoningStep,
            payload: serde_json::json!({
                "requestId": "request-ws2",
                "content": "reasoning"
            }),
        };
        let value = serde_json::to_value(event).unwrap();

        assert_eq!(value["type"], "reasoningStep");
        assert_eq!(value["requestId"], "request-ws2");
        assert!(value.get("eventType").is_none());
        assert!(value.get("schemaVersion").is_none());
    }
}
