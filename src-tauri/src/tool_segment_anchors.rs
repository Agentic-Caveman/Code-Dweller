//! WS8 — Periodic Synthesis Anchors for local tool loops.
//!
//! Deterministic segment metadata is authoritative; the model-authored
//! synthesis is advisory and validated against it. Accepted syntheses live
//! in-band as plain assistant messages (the anchor at the recency position),
//! which the mechanical tool-workspace checkpoint never collapses — the full
//! chain therefore survives every compaction for the life of the run
//! (losslessness invariant: the chain is never truncated or rolled up; the
//! per-anchor size bound is the only cost control).

use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;

/// Trigger ladder (prototype numbers from the WS8 spec).
const GATE_CALL_INTERVAL: u32 = 8;
const GATE_PRESSURE_PERCENT: u32 = 55;
const GATE_PRESSURE_MIN_CALLS: u32 = 6;
const GATE_FORCE_PERCENT: u32 = 68;
/// Per-anchor size bounds (chars ≈ 4/token): target ~350 tokens, reject ~700.
const SYNTHESIS_REJECT_CHARS: usize = 2_800;
/// Bounded persistence: stop appending past this file size.
const ANCHOR_FILE_MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentToolCall {
    pub id: String,
    pub name: String,
    pub ok: bool,
}

/// Model-authored synthesis fields — advisory until validated.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSynthesis {
    #[serde(default)]
    pub user_goal: String,
    #[serde(default)]
    pub current_objective: String,
    #[serde(default)]
    pub tools_used_summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub evidence_refs_used: Vec<String>,
    #[serde(default)]
    pub ruled_out_theories: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub do_not_repeat: Vec<String>,
    #[serde(default)]
    pub next_intended_step: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorRecord {
    pub anchor_id: String,
    pub session_id: Option<String>,
    pub request_id: String,
    pub run_id: String,
    pub task_id: Option<String>,
    pub agent_id: Option<String>,
    pub route: String,
    pub created_at: String,
    pub segment_index: u32,
    pub previous_anchor_id: Option<String>,
    pub tool_calls: Vec<SegmentToolCall>,
    pub evidence_refs: Vec<String>,
    pub context_pressure_at_creation: u32,
    pub trigger_reason: String,
    /// "valid" | "deterministic_only"
    pub validation_status: String,
    /// Advisory, model-authored; present only when validated.
    pub model_synthesis: Option<ModelSynthesis>,
}

/// Gate state machine phase within the tool loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatePhase {
    /// Normal tool-loop operation.
    Idle,
    /// Synthesis instruction injected; next pass output is the synthesis.
    AwaitingSynthesis,
    /// First synthesis rejected; one repair retry outstanding.
    AwaitingRepair,
    /// Finalization instruction injected; next pass output is the final answer.
    AwaitingFinalAnswer,
}

#[derive(Debug)]
pub struct SegmentAnchorState {
    pub phase: GatePhase,
    pub anchors: Vec<AnchorRecord>,
    /// Tool calls executed in the current (un-anchored) segment.
    pub segment_tool_calls: Vec<SegmentToolCall>,
    pub calls_at_last_anchor: u32,
    pub pending_trigger: Option<&'static str>,
    pub finalization_attempted: bool,
    eligible: bool,
    session_id: Option<String>,
    task_id: Option<String>,
    agent_id: Option<String>,
    request_id: String,
    route_name: String,
}

impl SegmentAnchorState {
    pub fn new(
        eligible: bool,
        request_id: &str,
        route_name: &str,
        session_id: Option<String>,
        task_id: Option<String>,
        agent_id: Option<String>,
    ) -> Self {
        Self {
            phase: GatePhase::Idle,
            anchors: Vec::new(),
            segment_tool_calls: Vec::new(),
            calls_at_last_anchor: 0,
            pending_trigger: None,
            finalization_attempted: false,
            eligible,
            session_id,
            task_id,
            agent_id,
            request_id: request_id.to_string(),
            route_name: route_name.to_string(),
        }
    }

    pub fn record_executed_calls(&mut self, calls: impl IntoIterator<Item = SegmentToolCall>) {
        self.segment_tool_calls.extend(calls);
    }

    fn calls_since_last_anchor(&self, total_calls: u32) -> u32 {
        total_calls.saturating_sub(self.calls_at_last_anchor)
    }

    /// Trigger ladder. `None` when no gate should fire this turn.
    pub fn should_fire_gate(
        &self,
        total_calls: u32,
        projected_tokens: u32,
        context_max: u32,
    ) -> Option<&'static str> {
        if !self.eligible || self.phase != GatePhase::Idle {
            return None;
        }
        let since = self.calls_since_last_anchor(total_calls);
        if since == 0 {
            return None;
        }
        let pressure_percent = if context_max == 0 {
            0
        } else {
            (projected_tokens.saturating_mul(100)) / context_max
        };
        if pressure_percent >= GATE_FORCE_PERCENT {
            return Some("pre_compact_force");
        }
        if pressure_percent >= GATE_PRESSURE_PERCENT && since >= GATE_PRESSURE_MIN_CALLS {
            return Some("context_pressure");
        }
        if since >= GATE_CALL_INTERVAL {
            return Some("call_count");
        }
        None
    }

    /// Build the deterministic part of the next anchor from the current segment.
    fn deterministic_record(
        &self,
        trigger_reason: &str,
        pressure_percent: u32,
        validation_status: &str,
        synthesis: Option<ModelSynthesis>,
    ) -> AnchorRecord {
        let mut evidence_refs: Vec<String> = self
            .segment_tool_calls
            .iter()
            .map(|call| format!("toolCall:{}", call.id))
            .collect();
        if let Some(task_id) = &self.task_id {
            evidence_refs.push(format!("taskObservations:{task_id}"));
        }
        AnchorRecord {
            anchor_id: format!("anchor-{}", uuid::Uuid::new_v4()),
            session_id: self.session_id.clone(),
            request_id: self.request_id.clone(),
            run_id: self.request_id.clone(),
            task_id: self.task_id.clone(),
            agent_id: self.agent_id.clone(),
            route: self.route_name.clone(),
            created_at: chrono::Local::now().to_rfc3339(),
            segment_index: self.anchors.len() as u32 + 1,
            previous_anchor_id: self.anchors.last().map(|anchor| anchor.anchor_id.clone()),
            tool_calls: self.segment_tool_calls.clone(),
            evidence_refs,
            context_pressure_at_creation: pressure_percent,
            trigger_reason: trigger_reason.to_string(),
            validation_status: validation_status.to_string(),
            model_synthesis: synthesis,
        }
    }

    /// Close the current segment into an anchor (valid synthesis or
    /// deterministic-only), reset segment counters, return the record.
    pub fn commit_anchor(
        &mut self,
        trigger_reason: &str,
        pressure_percent: u32,
        synthesis: Option<ModelSynthesis>,
        total_calls: u32,
    ) -> AnchorRecord {
        let status = if synthesis.is_some() {
            "valid"
        } else {
            "deterministic_only"
        };
        let record = self.deterministic_record(trigger_reason, pressure_percent, status, synthesis);
        self.anchors.push(record.clone());
        self.segment_tool_calls.clear();
        self.calls_at_last_anchor = total_calls;
        self.phase = GatePhase::Idle;
        self.pending_trigger = None;
        record
    }
}

/// Validate a model-authored synthesis against the deterministic segment
/// metadata. Errors are repair instructions.
pub fn validate_synthesis(
    raw: &str,
    segment_tool_calls: &[SegmentToolCall],
) -> Result<ModelSynthesis, String> {
    // Reasoning models wrap the synthesis in prose, code fences, and sometimes
    // emit a second concatenated object. Reuse the planner's string-aware
    // balanced-brace scan — it stops at the first complete object and ignores
    // trailing bytes, unlike whole-string parsing which dies on any trailing
    // content. Prefer an object carrying a synthesis-shaped key so a stray
    // brace in surrounding prose can't be mistaken for the synthesis.
    let value = crate::agentic_planner::extract_json_object_with_key(raw, "currentObjective")
        .or_else(|| crate::agentic_planner::extract_first_json_object(raw))
        .ok_or_else(|| "no JSON object found in synthesis output".to_string())?;
    // The size cap bounds the synthesis object itself, not the (possibly long)
    // reasoning noise surrounding it.
    let object_len = serde_json::to_string(&value)
        .map(|text| text.len())
        .unwrap_or(0);
    if object_len > SYNTHESIS_REJECT_CHARS {
        return Err(format!(
            "synthesis too large ({object_len} chars; cap {SYNTHESIS_REJECT_CHARS}). Emit a tighter JSON object."
        ));
    }
    let synthesis: ModelSynthesis = serde_json::from_value(value)
        .map_err(|error| format!("synthesis JSON did not parse: {error}"))?;
    if synthesis.current_objective.trim().is_empty() {
        return Err("missing required field currentObjective".to_string());
    }
    if synthesis.next_intended_step.trim().is_empty() {
        return Err("missing required field nextIntendedStep".to_string());
    }
    if synthesis.findings.iter().all(|f| f.trim().is_empty()) {
        return Err("missing required field findings (at least one non-empty entry)".to_string());
    }
    if !synthesis.findings.is_empty() && synthesis.evidence_refs_used.is_empty() {
        return Err(
            "findings claimed without evidenceRefsUsed; cite the tool calls that support them"
                .to_string(),
        );
    }
    // Refs must point inside the segment: known tool-call ids or tool names.
    for reference in &synthesis.evidence_refs_used {
        let reference = reference.trim();
        if reference.is_empty() {
            continue;
        }
        let known = segment_tool_calls
            .iter()
            .any(|call| reference.contains(&call.id) || reference.contains(call.name.as_str()));
        if !known {
            return Err(format!(
                "evidence ref \"{reference}\" references tool calls outside this segment"
            ));
        }
    }
    Ok(synthesis)
}

/// The in-band gate instruction for the segment just completed.
pub fn synthesis_gate_instruction(segment_index: u32, repair_reason: Option<&str>) -> String {
    let repair = repair_reason
        .map(|reason| format!("\nYour previous synthesis was rejected: {reason}. Correct it.\n"))
        .unwrap_or_default();
    format!(
        "SYNTHESIS GATE — pause the task. Summarize ONLY the work segment just completed as periodic synthesis {segment_index}.{repair}\nReturn a single JSON object, no prose, with fields: userGoal, currentObjective, toolsUsedSummary, findings (array, cite evidence), evidenceRefsUsed (array of tool call ids/names from this segment), ruledOutTheories (array), openQuestions (array), doNotRepeat (array of work that must not be redone), nextIntendedStep. Keep it under 350 tokens. Do not call tools. Do not answer the task itself."
    )
}

/// The continuation instruction after an anchor is committed.
pub fn continuation_instruction(accepted: bool) -> String {
    if accepted {
        "Synthesis recorded. Continue the delegated work from your synthesis. Do not repeat work listed in doNotRepeat; proceed with nextIntendedStep.".to_string()
    } else {
        "Synthesis rejected; a deterministic segment record was kept instead. Continue the task from where you left off without repeating completed work.".to_string()
    }
}

/// The answer-only finalization instruction (diagram: "sum of all summaries
/// and calls").
pub fn finalization_instruction(anchor_count: u32) -> String {
    format!(
        "FINALIZE — tool use is over. Using your {anchor_count} periodic synthesis message(s) above and the most recent tool results, produce the final answer for the task now. Answer only; do not call tools; do not emit another synthesis."
    )
}

/// The accepted synthesis rendered as the in-band anchor message content.
pub fn render_anchor_message(record: &AnchorRecord) -> String {
    let synthesis = match &record.model_synthesis {
        Some(synthesis) => synthesis,
        None => {
            return format!(
                "[PERIODIC SYNTHESIS {} — deterministic record] Segment executed {} tool call(s): {}. Model synthesis unavailable for this segment.",
                record.segment_index,
                record.tool_calls.len(),
                record
                    .tool_calls
                    .iter()
                    .map(|call| call.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
    };
    let join = |items: &[String]| -> String {
        items
            .iter()
            .filter(|item| !item.trim().is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")
    };
    let mut rendered = format!(
        "[PERIODIC SYNTHESIS {}]\nObjective: {}\nFindings: {}",
        record.segment_index,
        synthesis.current_objective.trim(),
        join(&synthesis.findings),
    );
    let ruled_out = join(&synthesis.ruled_out_theories);
    if !ruled_out.is_empty() {
        rendered.push_str(&format!("\nRuled out: {ruled_out}"));
    }
    let open = join(&synthesis.open_questions);
    if !open.is_empty() {
        rendered.push_str(&format!("\nOpen questions: {open}"));
    }
    let do_not_repeat = join(&synthesis.do_not_repeat);
    if !do_not_repeat.is_empty() {
        rendered.push_str(&format!("\nDo not repeat: {do_not_repeat}"));
    }
    rendered.push_str(&format!(
        "\nNext step: {}",
        synthesis.next_intended_step.trim()
    ));
    rendered
}

/// Append-only bounded JSONL persistence beside session evidence.
pub fn persist_anchor(paths: &CodeDwellerPaths, record: &AnchorRecord) {
    let dir = paths.sessions.join("anchors");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let file = dir.join(format!("{}.jsonl", record.request_id));
    if let Ok(metadata) = fs::metadata(&file) {
        if metadata.len() > ANCHOR_FILE_MAX_BYTES {
            return;
        }
    }
    if let Ok(line) = serde_json::to_string(record) {
        use std::io::Write;
        if let Ok(mut handle) = fs::OpenOptions::new().create(true).append(true).open(&file) {
            let _ = writeln!(handle, "{line}");
        }
    }
}

/// Event payload shared by the anchor lifecycle events.
pub fn anchor_event_payload(record: &AnchorRecord) -> Value {
    json!({
        "anchorId": record.anchor_id,
        "requestId": record.request_id,
        "runId": record.run_id,
        "triggerReason": record.trigger_reason,
        "toolCallCount": record.tool_calls.len(),
        "evidenceRefCount": record.evidence_refs.len(),
        "validationStatus": record.validation_status,
        "segmentIndex": record.segment_index,
        "contextPressureAtCreation": record.context_pressure_at_creation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls() -> Vec<SegmentToolCall> {
        vec![
            SegmentToolCall {
                id: "call-1".to_string(),
                name: "read_file".to_string(),
                ok: true,
            },
            SegmentToolCall {
                id: "call-2".to_string(),
                name: "search_files".to_string(),
                ok: true,
            },
        ]
    }

    fn state(eligible: bool) -> SegmentAnchorState {
        SegmentAnchorState::new(
            eligible,
            "req-1",
            "local",
            None,
            Some("task-1".into()),
            None,
        )
    }

    #[test]
    fn gate_fires_on_call_count_pressure_and_force_but_not_when_ineligible() {
        let mut s = state(true);
        s.record_executed_calls(calls());
        // Below every threshold: no gate.
        assert_eq!(s.should_fire_gate(2, 10_000, 80_000), None);
        // 8 completed calls fires the interval trigger.
        assert_eq!(s.should_fire_gate(8, 10_000, 80_000), Some("call_count"));
        // 55% pressure + >=6 calls since anchor fires the pressure trigger.
        assert_eq!(
            s.should_fire_gate(6, 45_000, 80_000),
            Some("context_pressure")
        );
        // 68% pressure forces regardless of call count (>=1 call).
        assert_eq!(
            s.should_fire_gate(1, 55_000, 80_000),
            Some("pre_compact_force")
        );
        // Ineligible runs never gate.
        let mut ineligible = state(false);
        ineligible.record_executed_calls(calls());
        assert_eq!(ineligible.should_fire_gate(20, 70_000, 80_000), None);
        // No calls since last anchor: nothing to summarize.
        let empty = state(true);
        assert_eq!(empty.should_fire_gate(0, 70_000, 80_000), None);
    }

    #[test]
    fn commit_anchor_chains_and_resets_segment() {
        let mut s = state(true);
        s.record_executed_calls(calls());
        let first = s.commit_anchor("call_count", 20, None, 8);
        assert_eq!(first.segment_index, 1);
        assert_eq!(first.validation_status, "deterministic_only");
        assert_eq!(first.previous_anchor_id, None);
        assert_eq!(first.tool_calls.len(), 2);
        assert!(first
            .evidence_refs
            .iter()
            .any(|r| r == "taskObservations:task-1"));
        assert!(s.segment_tool_calls.is_empty());
        // Next segment chains to the first anchor.
        s.record_executed_calls(calls());
        let second = s.commit_anchor(
            "context_pressure",
            60,
            Some(ModelSynthesis {
                current_objective: "obj".into(),
                findings: vec!["found x".into()],
                evidence_refs_used: vec!["call-1".into()],
                next_intended_step: "next".into(),
                ..ModelSynthesis::default()
            }),
            16,
        );
        assert_eq!(second.segment_index, 2);
        assert_eq!(second.validation_status, "valid");
        assert_eq!(second.previous_anchor_id, Some(first.anchor_id));
    }

    #[test]
    fn synthesis_validation_enforces_fields_refs_and_size() {
        let seg = calls();
        // Valid synthesis (fenced, with leading prose) parses.
        let ok = validate_synthesis(
            "Here is the synthesis: {\"currentObjective\":\"audit auth\",\"findings\":[\"JWT unsigned\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"check sessions\"}",
            &seg,
        );
        assert!(ok.is_ok(), "{ok:?}");
        // Findings without refs rejected.
        assert!(validate_synthesis(
            "{\"currentObjective\":\"x\",\"findings\":[\"y\"],\"nextIntendedStep\":\"z\"}",
            &seg,
        )
        .is_err());
        // Refs outside the segment rejected.
        assert!(validate_synthesis(
            "{\"currentObjective\":\"x\",\"findings\":[\"y\"],\"evidenceRefsUsed\":[\"call-99\"],\"nextIntendedStep\":\"z\"}",
            &seg,
        )
        .is_err());
        // Missing required fields rejected.
        assert!(validate_synthesis("{\"findings\":[\"y\"]}", &seg).is_err());
        // Oversize rejected.
        let huge = format!(
            "{{\"currentObjective\":\"x\",\"findings\":[\"{}\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"z\"}}",
            "a".repeat(SYNTHESIS_REJECT_CHARS)
        );
        assert!(validate_synthesis(&huge, &seg).is_err());
        // No JSON at all rejected.
        assert!(validate_synthesis("I could not summarize.", &seg).is_err());
    }

    #[test]
    fn synthesis_tolerates_concatenated_objects_and_trailing_prose() {
        let seg = calls();
        // A reasoning model emitted a valid synthesis, then concatenated a
        // second object and trailing prose. Whole-string parsing died on the
        // trailing bytes; the balanced-brace scan must accept the first object.
        let raw = "Reasoning: here is my synthesis.\n\
            {\"currentObjective\":\"audit auth\",\"findings\":[\"JWT unsigned\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"check sessions\"}\
            {\"userGoal\":\"noise\"}\nThe gate keeps rejecting because...";
        let parsed = validate_synthesis(raw, &seg);
        assert!(parsed.is_ok(), "{parsed:?}");
        assert_eq!(parsed.unwrap().current_objective, "audit auth");
    }

    #[test]
    fn rendered_anchor_is_bounded_and_carries_the_chain_payload() {
        let mut s = state(true);
        s.record_executed_calls(calls());
        let record = s.commit_anchor(
            "call_count",
            30,
            Some(ModelSynthesis {
                current_objective: "map the auth surface".into(),
                findings: vec!["login handler lacks rate limit".into()],
                do_not_repeat: vec!["re-reading package.json".into()],
                evidence_refs_used: vec!["call-1".into()],
                next_intended_step: "inspect session store".into(),
                ..ModelSynthesis::default()
            }),
            8,
        );
        let rendered = render_anchor_message(&record);
        assert!(rendered.starts_with("[PERIODIC SYNTHESIS 1]"));
        assert!(rendered.contains("Do not repeat: re-reading package.json"));
        assert!(rendered.contains("Next step: inspect session store"));
        // Deterministic-only render still names the segment's work.
        let deterministic = s.commit_anchor("call_count", 30, None, 8);
        let fallback = render_anchor_message(&deterministic);
        assert!(fallback.contains("deterministic record"));
    }
}
