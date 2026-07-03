use crate::execution_stream::{
    NotAppInterventionReason, ProvenanceDecision, ProvenanceEnvelope, ProvenanceSourceComponent,
    ProvenanceTrigger, RedactionState, RuntimeEvent, RuntimeEventBuilder, RuntimeEventProvenance,
    RuntimeEventSource, RuntimeEventType, RuntimeEventVisibility,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const REASONING_TAGS: [(&str, &str); 3] = [
    ("<think>", "</think>"),
    ("<reasoning>", "</reasoning>"),
    ("<thought>", "</thought>"),
];
const PLANNER_START: &str = "%%plan_start%%";
const PLANNER_END: &str = "%%plan_end%%";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VisibleTextPayload {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReasoningPayload {
    pub text: String,
    pub origin: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolNarrationPayload {
    pub text: String,
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeNormalizedPayload {
    pub reason: String,
    pub input_preview: Option<String>,
    pub output_preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunStatusChangedPayload {
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct StreamNormalizerFinish {
    pub visible_text: String,
    pub reasoning_text: String,
    pub planner_control_text: String,
    pub unterminated_reasoning: bool,
    pub block_reason: Option<String>,
    pub events: Vec<RuntimeEvent>,
}

#[derive(Debug)]
pub(crate) struct StreamNormalizer {
    builder: RuntimeEventBuilder,
    pending: String,
    active_reasoning_close: Option<&'static str>,
    active_planner_control: bool,
    visible_text: String,
    reasoning_text: String,
    planner_control_text: String,
}

impl StreamNormalizer {
    pub(crate) fn new(request_id: impl Into<String>, run_id: impl Into<String>) -> Self {
        Self {
            builder: RuntimeEventBuilder::new(request_id, run_id),
            pending: String::new(),
            active_reasoning_close: None,
            active_planner_control: false,
            visible_text: String::new(),
            reasoning_text: String::new(),
            planner_control_text: String::new(),
        }
    }

    pub(crate) fn consume_visible_delta(&mut self, text: &str) -> Vec<RuntimeEvent> {
        self.pending.push_str(text);
        self.drain(false)
    }

    pub(crate) fn consume_provider_reasoning(&mut self, reasoning: &str) -> Vec<RuntimeEvent> {
        self.emit_reasoning(reasoning, "provider_metadata")
    }

    pub(crate) fn finish(&mut self) -> StreamNormalizerFinish {
        let mut events = self.drain(true);
        let unterminated_reasoning = self.active_reasoning_close.take().is_some();
        if unterminated_reasoning {
            events.extend(self.emit_status("blocked", Some("unterminated_reasoning_block")));
            events.push(self.normalized_event(
                "unterminated_reasoning_block",
                Some(self.pending.clone()),
                None,
            ));
            if !self.pending.is_empty() {
                let pending = std::mem::take(&mut self.pending);
                events.extend(self.emit_reasoning(&pending, "local_tag"));
            }
        }

        StreamNormalizerFinish {
            visible_text: self.visible_text.clone(),
            reasoning_text: self.reasoning_text.clone(),
            planner_control_text: self.planner_control_text.clone(),
            unterminated_reasoning,
            block_reason: unterminated_reasoning
                .then(|| "unterminated_reasoning_block".to_string()),
            events,
        }
    }

    fn drain(&mut self, final_chunk: bool) -> Vec<RuntimeEvent> {
        let mut events = Vec::new();
        loop {
            if self.pending.is_empty() {
                break;
            }

            if let Some(close_tag) = self.active_reasoning_close {
                let lower = self.pending.to_ascii_lowercase();
                if let Some(close_at) = lower.find(close_tag) {
                    let reasoning = self.pending[..close_at].to_string();
                    self.pending = self.pending[close_at + close_tag.len()..].to_string();
                    events.extend(self.emit_reasoning(&reasoning, "local_tag"));
                    self.active_reasoning_close = None;
                    continue;
                }

                let keep = if final_chunk {
                    0
                } else {
                    longest_suffix_prefix_len(&self.pending, close_tag)
                };
                let take_len = self.pending.len().saturating_sub(keep);
                if take_len > 0 {
                    let reasoning = self.pending[..take_len].to_string();
                    self.pending = self.pending[take_len..].to_string();
                    events.extend(self.emit_reasoning(&reasoning, "local_tag"));
                }
                break;
            }

            if self.active_planner_control {
                let lower = self.pending.to_ascii_lowercase();
                if let Some(close_at) = lower.find(PLANNER_END) {
                    let planner = self.pending[..close_at + PLANNER_END.len()].to_string();
                    self.pending = self.pending[close_at + PLANNER_END.len()..].to_string();
                    events.push(self.emit_planner_control(&planner));
                    self.active_planner_control = false;
                    continue;
                }

                let keep = if final_chunk {
                    0
                } else {
                    longest_suffix_prefix_len(&self.pending, PLANNER_END)
                };
                let take_len = self.pending.len().saturating_sub(keep);
                if take_len > 0 {
                    let planner = self.pending[..take_len].to_string();
                    self.pending = self.pending[take_len..].to_string();
                    events.push(self.emit_planner_control(&planner));
                }
                break;
            }

            let open_match = find_earliest_open_tag(&self.pending);
            let planner_match = find_planner_start(&self.pending);
            let next_hidden = match (open_match, planner_match) {
                (Some((idx, open, close)), Some(plan_idx)) if plan_idx < idx => {
                    Some((plan_idx, open, close, true))
                }
                (Some((idx, open, close)), _) => Some((idx, open, close, false)),
                (None, Some(plan_idx)) => Some((plan_idx, PLANNER_START, PLANNER_END, true)),
                (None, None) => None,
            };
            if let Some((start, open, close, is_planner)) = next_hidden {
                if start > 0 {
                    let visible = self.pending[..start].to_string();
                    events.extend(self.emit_visible(&visible));
                }
                self.pending = self.pending[start + open.len()..].to_string();
                if is_planner {
                    self.active_planner_control = true;
                    events.push(self.normalized_event(
                        "planner_control_stripped",
                        Some(open.to_string()),
                        None,
                    ));
                    if close == PLANNER_END {
                        self.pending = format!("{open}{}", self.pending);
                    }
                } else {
                    self.active_reasoning_close = Some(close);
                    events.push(self.normalized_event(
                        "reasoning_tag_stripped",
                        Some(open.to_string()),
                        None,
                    ));
                }
                continue;
            }

            let keep = if final_chunk {
                0
            } else {
                REASONING_TAGS
                    .iter()
                    .map(|(open, _)| longest_suffix_prefix_len(&self.pending, open))
                    .chain(std::iter::once(longest_suffix_prefix_len(
                        &self.pending,
                        PLANNER_START,
                    )))
                    .max()
                    .unwrap_or(0)
            };
            let take_len = self.pending.len().saturating_sub(keep);
            if take_len > 0 {
                let visible = self.pending[..take_len].to_string();
                self.pending = self.pending[take_len..].to_string();
                events.extend(self.emit_visible(&visible));
            }
            break;
        }
        events
    }

    fn emit_visible(&mut self, text: &str) -> Vec<RuntimeEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        self.visible_text.push_str(text);
        vec![self.event(
            RuntimeEventType::VisibleText,
            RuntimeEventSource::Model,
            RuntimeEventVisibility::Chat,
            VisibleTextPayload {
                text: text.to_string(),
            },
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
        )]
    }

    fn emit_reasoning(&mut self, text: &str, origin: &str) -> Vec<RuntimeEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        self.reasoning_text.push_str(text);
        vec![self.event(
            RuntimeEventType::Reasoning,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::Debug,
            ReasoningPayload {
                text: text.to_string(),
                origin: origin.to_string(),
            },
            self.provenance(
                ProvenanceTrigger::ParserBoundary,
                ProvenanceDecision::Routed,
                "reasoning routed away from visible assistant content",
                Some(text),
                None,
            ),
        )]
    }

    fn emit_planner_control(&mut self, text: &str) -> RuntimeEvent {
        self.planner_control_text.push_str(text);
        self.normalized_event("planner_control_routed", Some(text.to_string()), None)
    }

    pub(crate) fn emit_status(&mut self, status: &str, reason: Option<&str>) -> Vec<RuntimeEvent> {
        vec![self.event(
            RuntimeEventType::RunStatusChanged,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::Timeline,
            RunStatusChangedPayload {
                status: status.to_string(),
                reason: reason.map(str::to_string),
            },
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::RuntimeStatus),
        )]
    }

    fn normalized_event(
        &mut self,
        reason: &str,
        input_preview: Option<String>,
        output_preview: Option<String>,
    ) -> RuntimeEvent {
        self.event(
            RuntimeEventType::RuntimeNormalized,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::ProvenanceOnly,
            RuntimeNormalizedPayload {
                reason: reason.to_string(),
                input_preview: input_preview.clone(),
                output_preview: output_preview.clone(),
            },
            self.provenance(
                ProvenanceTrigger::RuntimeNormalization,
                ProvenanceDecision::Normalized,
                reason,
                input_preview.as_deref(),
                output_preview.as_deref(),
            ),
        )
    }

    fn event<T: Serialize>(
        &mut self,
        event_type: RuntimeEventType,
        source: RuntimeEventSource,
        visibility: RuntimeEventVisibility,
        payload: T,
        provenance: RuntimeEventProvenance,
    ) -> RuntimeEvent {
        self.builder.event(
            event_type,
            source,
            visibility,
            serde_json::to_value(payload).unwrap_or_else(|_| json!({})),
            provenance,
        )
    }

    fn provenance(
        &self,
        trigger: ProvenanceTrigger,
        decision: ProvenanceDecision,
        allowed_reason: &str,
        raw_input: Option<&str>,
        output: Option<&str>,
    ) -> RuntimeEventProvenance {
        let mut envelope = ProvenanceEnvelope::app_intervention(
            self.builder.request_id(),
            self.builder.run_id(),
            self.builder.next_sequence_preview(),
            trigger,
            decision,
            ProvenanceSourceComponent::Runtime,
        );
        envelope.allowed_reason = Some(allowed_reason.to_string());
        envelope.raw_input_preview =
            raw_input.map(|value| ProvenanceEnvelope::capped_preview("input", value));
        envelope.output_preview =
            output.map(|value| ProvenanceEnvelope::capped_preview("output", value));
        envelope.redaction_state = RedactionState::Redacted;
        RuntimeEventProvenance::Envelope(envelope)
    }
}

fn find_planner_start(value: &str) -> Option<usize> {
    value.to_ascii_lowercase().find(PLANNER_START)
}

fn find_earliest_open_tag(value: &str) -> Option<(usize, &'static str, &'static str)> {
    let lower = value.to_ascii_lowercase();
    REASONING_TAGS
        .iter()
        .filter_map(|(open, close)| lower.find(open).map(|idx| (idx, *open, *close)))
        .min_by_key(|(idx, _, _)| *idx)
}

fn longest_suffix_prefix_len(value: &str, prefix: &str) -> usize {
    let lower = value.to_ascii_lowercase();
    let target = prefix.to_ascii_lowercase();
    let max = lower.len().min(target.len().saturating_sub(1));
    for len in (1..=max).rev() {
        let start = lower.len() - len;
        if !lower.is_char_boundary(start) {
            continue;
        }
        if target.starts_with(&lower[start..]) {
            return len;
        }
    }
    0
}

pub(crate) fn provider_reasoning_from_delta(delta: &Value) -> Option<&str> {
    delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .or_else(|| delta.get("thinking"))
        .or_else(|| delta.get("thinking_delta"))
        .and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_stream::{
        NotAppInterventionReason, RuntimeEventProvenance, RuntimeEventType,
    };

    fn event_text(event: &crate::execution_stream::RuntimeEvent) -> String {
        event
            .payload
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    fn visible(events: &[crate::execution_stream::RuntimeEvent]) -> String {
        events
            .iter()
            .filter(|event| event.event_type == RuntimeEventType::VisibleText)
            .map(event_text)
            .collect::<Vec<_>>()
            .join("")
    }

    fn reasoning(events: &[crate::execution_stream::RuntimeEvent]) -> String {
        events
            .iter()
            .filter(|event| event.event_type == RuntimeEventType::Reasoning)
            .map(event_text)
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn tool_narration_payload_round_trips() {
        let payload = ToolNarrationPayload {
            text: "Between-tool narration".to_string(),
            tool_call_id: Some("tool-123".to_string()),
        };

        let value = serde_json::to_value(&payload).unwrap();
        let decoded: ToolNarrationPayload = serde_json::from_value(value).unwrap();

        assert_eq!(decoded, payload);
    }

    #[test]
    fn visible_text_passes_through() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let events = normalizer.consume_visible_delta("Hello world");

        assert_eq!(visible(&events), "Hello world");
        assert_eq!(events[0].event_type, RuntimeEventType::VisibleText);
        assert!(matches!(
            events[0].provenance,
            RuntimeEventProvenance::NotAppIntervention {
                reason: NotAppInterventionReason::PassThrough
            }
        ));
    }

    #[test]
    fn provider_reasoning_content_becomes_reasoning_event() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let events = normalizer.consume_provider_reasoning("hidden provider thought");

        assert_eq!(reasoning(&events), "hidden provider thought");
        assert!(visible(&events).is_empty());
        assert!(matches!(
            events[0].provenance,
            RuntimeEventProvenance::Envelope(_)
        ));
    }

    #[test]
    fn local_think_tag_single_chunk_is_reasoning_not_visible() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let events = normalizer.consume_visible_delta("<think>hidden</think>Answer");

        assert_eq!(reasoning(&events), "hidden");
        assert_eq!(visible(&events), "Answer");
    }

    #[test]
    fn local_think_tag_split_across_chunks_is_reasoning_not_visible() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let mut events = normalizer.consume_visible_delta("<thi");
        events.extend(normalizer.consume_visible_delta("nk>hid"));
        events.extend(normalizer.consume_visible_delta("den</thi"));
        events.extend(normalizer.consume_visible_delta("nk>Answer"));

        assert_eq!(reasoning(&events), "hidden");
        assert_eq!(visible(&events), "Answer");
    }

    #[test]
    fn local_reasoning_and_thought_tags_are_supported() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let mut events = normalizer.consume_visible_delta("<reasoning>a</reasoning>");
        events.extend(normalizer.consume_visible_delta("<thought>b</thought>c"));

        assert_eq!(reasoning(&events), "ab");
        assert_eq!(visible(&events), "c");
    }

    #[test]
    fn planner_payload_is_control_not_visible_text() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let mut events = normalizer.consume_visible_delta("%%PLAN_START%%{\"tasks\":[]}");
        events.extend(normalizer.consume_visible_delta("%%PLAN_END%%Final"));
        let finish = normalizer.finish();

        assert_eq!(visible(&events), "Final");
        let planner = finish.planner_control_text.to_ascii_lowercase();
        assert!(planner.contains("%%plan_start%%"));
        assert!(planner.contains("%%plan_end%%"));
        assert!(!finish.visible_text.contains("%%PLAN_START%%"));
    }

    #[test]
    fn visible_text_before_and_after_reasoning_is_preserved() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let events = normalizer.consume_visible_delta("Before <think>hidden</think> after");

        assert_eq!(reasoning(&events), "hidden");
        assert_eq!(visible(&events), "Before  after");
    }

    #[test]
    fn unterminated_reasoning_tag_blocks_clean_finalization() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let mut events = normalizer.consume_visible_delta("Answer<think>hidden");
        let finish = normalizer.finish();
        events.extend(finish.events);

        assert_eq!(visible(&events), "Answer");
        assert!(finish.unterminated_reasoning);
        assert_eq!(
            finish.block_reason.as_deref(),
            Some("unterminated_reasoning_block")
        );
        assert!(events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::RunStatusChanged));
    }

    #[test]
    fn parser_does_not_execute_tool_like_prose() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let events = normalizer.consume_visible_delta("Please call read_file on Cargo.toml");

        assert_eq!(visible(&events), "Please call read_file on Cargo.toml");
        assert!(!events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::ToolCallCandidate));
    }

    #[test]
    fn malformed_tool_call_is_not_repaired_in_ws2() {
        let mut normalizer = StreamNormalizer::new("request-ws2", "run-ws2");
        let events = normalizer.consume_visible_delta("<tool_call>{bad json");

        assert!(!events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::StructuredCorrection));
        assert!(!events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::ToolRepairStarted));
    }
}
