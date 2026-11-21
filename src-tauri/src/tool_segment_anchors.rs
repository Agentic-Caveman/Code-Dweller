//! WS8 — Periodic Synthesis Anchors for local tool loops.
//!
//! Deterministic segment metadata is authoritative; the model-authored
//! synthesis is advisory and validated against it. Accepted syntheses live
//! in-band as plain assistant messages (the anchor at the recency position),
//! which the mechanical tool-workspace checkpoint does not collapse. A session
//! compaction retains a budgeted subset for future model replay, while the full
//! original synthesis chain stays append-only on disk for historical evidence.

use crate::generation_config::{ContinuityThresholds, ContinuityTier};
use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use tauri::State;

/// Per-anchor size bounds (chars ≈ 4/token): target ~350 tokens, reject ~700.
/// Hard cap on the synthesis object, bounding per-anchor context growth. Sized
/// with headroom over what models actually emit: a rejection costs a full
/// regeneration round, so rejecting an object a few dozen chars over the line
/// spends far more than it saves. The gate instruction quotes this constant, so
/// the model aims at the number it is measured by.
const SYNTHESIS_REJECT_CHARS: usize = 4_000;
/// Bounded persistence: stop appending past this file size.
const ANCHOR_FILE_MAX_BYTES: u64 = 512 * 1024;
/// A session can accumulate many anchors over a long-running project. The
/// read-side command is deliberately bounded so reopening a session cannot
/// allocate an unbounded renderer payload even if an older file was written
/// before the persistence cap existed.
const MAX_SESSION_ANCHOR_RECORDS: usize = 256;
const MAX_ANCHOR_KEY_CHARS: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentToolCall {
    pub id: String,
    pub name: String,
    pub ok: bool,
}

/// Structured provenance for the model view that an anchor relied on.
///
/// `evidence_refs` remains the stable, human-readable tool-call address list
/// used by synthesis validation and older persisted anchors. These additive
/// records preserve the view boundary so a later reader cannot mistake a
/// summary or bounded range for complete source content.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorEvidenceReference {
    pub tool_call_id: String,
    pub view_kind: String,
    pub source: String,
    pub coverage: Value,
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
    /// The plan checklist task this segment worked, as the `task-N` id
    /// `plan_accepted_instruction` teaches the model. Optional and never
    /// validated: anchors fire on every tool-loop segment and most segments are
    /// not plan work. Absent deserializes to `None` and serializes as `null`,
    /// matching the rest of `AnchorRecord`.
    #[serde(default)]
    pub current_plan_task: Option<String>,
}

/// Safe, non-content diagnostics for synthesis normalization. These counters
/// are persisted/emitted with the anchor so a repair decision can be audited
/// without retaining the model's raw response.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SynthesisNormalization {
    #[serde(default)]
    pub coerced_entries: u32,
    #[serde(default)]
    pub trimmed_chars: u32,
}

#[derive(Debug, Clone)]
pub struct ValidatedSynthesis {
    pub synthesis: ModelSynthesis,
    pub normalization: SynthesisNormalization,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorRecord {
    pub anchor_id: String,
    pub session_id: Option<String>,
    pub request_id: String,
    pub run_id: String,
    pub agent_id: Option<String>,
    pub route: String,
    pub created_at: String,
    pub segment_index: u32,
    pub previous_anchor_id: Option<String>,
    pub tool_calls: Vec<SegmentToolCall>,
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_views: Vec<AnchorEvidenceReference>,
    pub context_pressure_at_creation: u32,
    /// Conversation/tool-work tokens already covered by this anchor. Older
    /// records omit this field and establish a fresh baseline when reopened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_tokens_at_creation: Option<u32>,
    pub trigger_reason: String,
    /// "valid" | "deterministic_only"
    pub validation_status: String,
    /// Advisory, model-authored; present only when validated.
    pub model_synthesis: Option<ModelSynthesis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis_normalization: Option<SynthesisNormalization>,
}

/// Read-side projection for session reopen. The UI needs lifecycle metrics,
/// not the model-authored synthesis or tool-result bodies that remain in the
/// private append-only record. Keeping this DTO narrow also makes the bounded
/// IPC response proportional to row count rather than anchor content size.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentAnchorRecordSummary {
    pub anchor_id: String,
    pub session_id: Option<String>,
    pub request_id: String,
    pub run_id: String,
    pub route: String,
    pub created_at: String,
    pub segment_index: u32,
    pub tool_call_count: u32,
    pub evidence_ref_count: u32,
    pub context_pressure_at_creation: u32,
    pub trigger_reason: String,
    pub validation_status: String,
}

impl From<&AnchorRecord> for SegmentAnchorRecordSummary {
    fn from(record: &AnchorRecord) -> Self {
        Self {
            anchor_id: record.anchor_id.clone(),
            session_id: record.session_id.clone(),
            request_id: record.request_id.clone(),
            run_id: record.run_id.clone(),
            route: record.route.clone(),
            created_at: record.created_at.clone(),
            segment_index: record.segment_index,
            tool_call_count: record.tool_calls.len() as u32,
            evidence_ref_count: record.evidence_refs.len() as u32,
            context_pressure_at_creation: record.context_pressure_at_creation,
            trigger_reason: record.trigger_reason.clone(),
            validation_status: record.validation_status.clone(),
        }
    }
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
    pub work_tokens_at_creation: Option<u32>,
    pub anchors: Vec<AnchorRecord>,
    /// Tool calls executed in the current (un-anchored) segment.
    pub segment_tool_calls: Vec<SegmentToolCall>,
    /// Model-facing evidence views used by the current segment.
    pub segment_evidence_views: Vec<AnchorEvidenceReference>,
    pub calls_at_last_anchor: u32,
    pub pending_trigger: Option<&'static str>,
    /// Full serialized request measurement captured before tools were withheld
    /// for synthesis. None for tool-loop recovery gates that are not pressure-driven.
    pub pending_request_tokens: Option<u32>,
    pub finalization_attempted: bool,
    eligible: bool,
    /// Continuity tier captured ONCE at run start (see `SegmentAnchorState::new`
    /// callers in `inference.rs`) so a mid-run settings-UI change never
    /// retroactively alters an already-running loop's active policy.
    tier: ContinuityTier,
    thresholds: ContinuityThresholds,
    session_id: Option<String>,
    agent_id: Option<String>,
    request_id: String,
    route_name: String,
}

impl SegmentAnchorState {
    /// §6.3 session-scope carry: seeded with anchors
    /// already committed in EARLIER turns of the same session (loaded via
    /// `load_session_anchors`). Seeding only sets `segment_index` continuation
    /// and `previous_anchor_id` chaining for the next anchor this run commits
    /// — carried anchors themselves are never rewritten here or anywhere else
    /// (append-only invariant); this constructor only extends the chain.
    pub fn with_carried_anchors(
        eligible: bool,
        request_id: &str,
        route_name: &str,
        route_is_frontier: bool,
        session_id: Option<String>,
        agent_id: Option<String>,
        tier: ContinuityTier,
        carried_anchors: Vec<AnchorRecord>,
    ) -> Self {
        Self {
            phase: GatePhase::Idle,
            work_tokens_at_creation: None,
            anchors: carried_anchors,
            segment_tool_calls: Vec::new(),
            segment_evidence_views: Vec::new(),
            calls_at_last_anchor: 0,
            pending_trigger: None,
            pending_request_tokens: None,
            finalization_attempted: false,
            // Off disables periodic gating outright, same as `eligible: false`
            // for the purposes of should_fire_gate, but the tier is still kept
            // separate so finalization-pass logic can check it precisely.
            eligible: eligible && !matches!(tier, ContinuityTier::Off),
            tier,
            thresholds: tier.thresholds_for_route(route_is_frontier),
            session_id,
            agent_id,
            request_id: request_id.to_string(),
            route_name: route_name.to_string(),
        }
    }

    /// The continuity tier captured for this run. Public accessor for callers
    /// (and future telemetry/UI surfaces) that need to read back the
    /// snapshotted tier rather than recompute it; not currently called
    /// in-crate because `inference.rs` records the tier via
    /// `tool_loop::record_anchor_tier` right where it snapshots the config,
    /// before this state even exists.
    #[allow(dead_code)]
    pub fn tier(&self) -> ContinuityTier {
        self.tier
    }

    /// Whether synthesis-anchor repair retries are enabled for this run's tier.
    pub fn synthesis_repair_enabled(&self) -> bool {
        self.thresholds.synthesis_repair_enabled
    }

    pub fn record_executed_calls(&mut self, calls: impl IntoIterator<Item = SegmentToolCall>) {
        self.segment_tool_calls.extend(calls);
    }

    /// Record additive view metadata without copying source bodies into the
    /// anchor chain. Duplicate tool-call entries are ignored so parallel
    /// result bookkeeping cannot inflate the durable anchor payload.
    pub fn record_evidence_views(
        &mut self,
        views: impl IntoIterator<Item = AnchorEvidenceReference>,
    ) {
        for view in views {
            if self
                .segment_evidence_views
                .iter()
                .any(|existing| existing.tool_call_id == view.tool_call_id)
            {
                continue;
            }
            self.segment_evidence_views.push(view);
        }
    }

    fn calls_since_last_anchor(&self, total_calls: u32) -> u32 {
        total_calls.saturating_sub(self.calls_at_last_anchor)
    }

    /// Trigger ladder. `None` when no gate should fire this turn.
    ///
    /// Fires on one condition only: the projected request crossing the
    /// anchor line derived from the auto-compact boundary (see
    /// `anchor_trigger_line_tokens`). The old percent-tier ladder — pressure
    /// at 55/60%, force at 68%, unconditional call-count cadence — anchored
    /// far too early and kept rewriting healthy cache lineages; firing late
    /// is the design, and the forced full-checkpoint path remains the wall
    /// guard below.
    pub fn should_fire_gate(
        &self,
        total_calls: u32,
        projected_tokens: u32,
        context_max: u32,
        anchor_line_tokens: u32,
    ) -> Option<&'static str> {
        if !self.eligible || self.phase != GatePhase::Idle {
            return None;
        }
        // Off tier: anchoring disabled by config. Detected by the same
        // all-None threshold shape the old ladder matched on.
        if self.thresholds.gate_force_percent.is_none()
            && self.thresholds.gate_pressure_percent.is_none()
        {
            return None;
        }
        if context_max == 0 || anchor_line_tokens == 0 {
            return None;
        }
        let since = self.calls_since_last_anchor(total_calls);
        if since == 0 {
            return None;
        }
        if projected_tokens >= anchor_line_tokens {
            return Some("context_pressure");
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
        synthesis_normalization: Option<SynthesisNormalization>,
    ) -> AnchorRecord {
        let evidence_refs: Vec<String> = self
            .segment_tool_calls
            .iter()
            .map(|call| format!("toolCall:{}", call.id))
            .collect();
        AnchorRecord {
            anchor_id: format!("anchor-{}", uuid::Uuid::new_v4()),
            session_id: self.session_id.clone(),
            request_id: self.request_id.clone(),
            run_id: self.request_id.clone(),
            agent_id: self.agent_id.clone(),
            route: self.route_name.clone(),
            created_at: chrono::Local::now().to_rfc3339(),
            segment_index: self.anchors.len() as u32 + 1,
            previous_anchor_id: self.anchors.last().map(|anchor| anchor.anchor_id.clone()),
            tool_calls: self.segment_tool_calls.clone(),
            evidence_refs,
            evidence_views: self.segment_evidence_views.clone(),
            context_pressure_at_creation: pressure_percent,
            work_tokens_at_creation: self.work_tokens_at_creation,
            trigger_reason: trigger_reason.to_string(),
            validation_status: validation_status.to_string(),
            model_synthesis: synthesis,
            synthesis_normalization,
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
        self.commit_anchor_with_normalization(
            trigger_reason,
            pressure_percent,
            synthesis,
            total_calls,
            None,
        )
    }

    pub fn commit_anchor_with_normalization(
        &mut self,
        trigger_reason: &str,
        pressure_percent: u32,
        synthesis: Option<ModelSynthesis>,
        total_calls: u32,
        synthesis_normalization: Option<SynthesisNormalization>,
    ) -> AnchorRecord {
        let status = if synthesis.is_some() {
            "valid"
        } else {
            "deterministic_only"
        };
        let record = self.deterministic_record(
            trigger_reason,
            pressure_percent,
            status,
            synthesis,
            synthesis_normalization,
        );
        self.anchors.push(record.clone());
        self.segment_tool_calls.clear();
        self.segment_evidence_views.clear();
        self.calls_at_last_anchor = total_calls;
        self.phase = GatePhase::Idle;
        self.pending_trigger = None;
        self.pending_request_tokens = None;
        record
    }
}

fn synthesis_json_error_reason(error: &serde_json::Error) -> String {
    let kind = match error.classify() {
        serde_json::error::Category::Io => "I/O error",
        serde_json::error::Category::Syntax => "invalid JSON syntax",
        serde_json::error::Category::Data => "unexpected JSON value/type",
        serde_json::error::Category::Eof => "unexpected end of JSON",
    };

    format!(
        "synthesis JSON did not parse: {kind} at line {}, column {}",
        error.line(),
        error.column(),
    )
}

fn compact_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(object) => {
            let preferred = ["finding", "evidence", "path", "result"];
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort_by_key(|key| {
                preferred
                    .iter()
                    .position(|candidate| candidate == &key.as_str())
                    .map(|index| (0u8, index.to_string()))
                    .unwrap_or((1u8, key.to_string()))
            });
            keys.into_iter()
                .map(|key| format!("{key}: {}", compact_value(&object[key])))
                .collect::<Vec<_>>()
                .join("; ")
        }
        _ => serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
    }
}

fn normalize_synthesis_value(mut value: Value) -> Result<(Value, u32), String> {
    let Some(object) = value.as_object_mut() else {
        return Err("synthesis root must be a JSON object".to_string());
    };
    let array_fields = [
        "findings",
        "evidenceRefsUsed",
        "ruledOutTheories",
        "openQuestions",
        "doNotRepeat",
    ];
    let string_fields = [
        "userGoal",
        "currentObjective",
        "toolsUsedSummary",
        "nextIntendedStep",
    ];
    let mut coerced_entries = 0u32;
    for field in array_fields {
        let Some(raw_field) = object.get(field).cloned() else {
            continue;
        };
        let values = match raw_field {
            Value::Array(values) => values,
            Value::Null => {
                object.insert(field.to_string(), Value::Null);
                continue;
            }
            // Keep a non-array field intact so serde emits the typed shape
            // error (and the existing redacted diagnostic) rather than
            // silently turning a malformed whole field into one entry.
            _ => continue,
        };
        let normalized = values
            .into_iter()
            .map(|entry| {
                if entry.is_string() {
                    entry.as_str().unwrap_or_default().to_string()
                } else {
                    coerced_entries = coerced_entries.saturating_add(1);
                    compact_value(&entry)
                }
            })
            .map(Value::String)
            .collect();
        object.insert(field.to_string(), Value::Array(normalized));
    }
    for field in string_fields {
        let Some(raw_field) = object.get(field).cloned() else {
            continue;
        };
        if !raw_field.is_string() && !raw_field.is_null() {
            coerced_entries = coerced_entries.saturating_add(1);
            object.insert(field.to_string(), Value::String(compact_value(&raw_field)));
        }
    }
    Ok((value, coerced_entries))
}

fn synthesis_size(synthesis: &ModelSynthesis) -> usize {
    serde_json::to_string(synthesis)
        .map(|text| text.len())
        .unwrap_or(usize::MAX)
}

fn trim_synthesis_tail(synthesis: &mut ModelSynthesis) -> u32 {
    let before = synthesis_size(synthesis);
    while synthesis_size(synthesis) > SYNTHESIS_REJECT_CHARS {
        if synthesis.findings.len() > 1 {
            synthesis.findings.pop();
        } else if !synthesis.ruled_out_theories.is_empty() {
            synthesis.ruled_out_theories.pop();
        } else if !synthesis.do_not_repeat.is_empty() {
            synthesis.do_not_repeat.pop();
        } else if !synthesis.open_questions.is_empty() {
            synthesis.open_questions.pop();
        } else if !synthesis.tools_used_summary.is_empty() {
            synthesis.tools_used_summary.clear();
        } else if !synthesis.user_goal.is_empty() {
            synthesis.user_goal.clear();
        } else if synthesis.current_plan_task.is_some() {
            synthesis.current_plan_task = None;
        } else {
            break;
        }
    }
    before.saturating_sub(synthesis_size(synthesis)) as u32
}

fn validate_synthesis_fields(
    synthesis: &ModelSynthesis,
    segment_tool_calls: &[SegmentToolCall],
    prior_anchors: &[AnchorRecord],
) -> Result<(), String> {
    if synthesis.current_objective.trim().is_empty() {
        return Err("missing required field currentObjective".to_string());
    }
    if synthesis.next_intended_step.trim().is_empty() {
        return Err("missing required field nextIntendedStep".to_string());
    }
    if synthesis.findings.iter().all(|f| f.trim().is_empty()) {
        return Err("missing required field findings (at least one non-empty entry)".to_string());
    }
    if !segment_tool_calls.is_empty()
        && !synthesis.findings.is_empty()
        && synthesis.evidence_refs_used.is_empty()
    {
        return Err(
            "findings claimed without evidenceRefsUsed; cite the tool calls that support them"
                .to_string(),
        );
    }
    for reference in &synthesis.evidence_refs_used {
        let reference = reference.trim();
        if reference.is_empty() {
            continue;
        }
        let known = segment_tool_calls
            .iter()
            .chain(prior_anchors.iter().flat_map(|anchor| anchor.tool_calls.iter()))
            .any(|call| reference.contains(&call.id) || reference == call.name);
        if !known {
            return Err(format!(
                "evidence ref \"{reference}\" is not in this segment or any verified earlier anchor"
            ));
        }
    }
    Ok(())
}

/// Detailed synthesis validation with coercion and bounded tail trimming.
/// The production path uses validate_synthesis_detailed_with_history instead.
#[cfg(test)]
pub fn validate_synthesis_detailed(
    raw: &str,
    segment_tool_calls: &[SegmentToolCall],
) -> Result<ValidatedSynthesis, String> {
    validate_synthesis_detailed_with_history(raw, segment_tool_calls, &[])
}

/// Previous, session-verified anchors remain valid evidence even after their
/// original tool pairs have been compacted into anchored context. A current
/// synthesis must not reject a real citation solely for being older.
pub fn validate_synthesis_detailed_with_history(
    raw: &str,
    segment_tool_calls: &[SegmentToolCall],
    prior_anchors: &[AnchorRecord],
) -> Result<ValidatedSynthesis, String> {
    // Reasoning models wrap the synthesis in prose, code fences, and sometimes
    // emit a second concatenated object. Reuse the planner's string-aware
    // balanced-brace scan — it stops at the first complete object and ignores
    // trailing bytes, unlike whole-string parsing which dies on any trailing
    // content. Prefer an object carrying a synthesis-shaped key so a stray
    // brace in surrounding prose can't be mistaken for the synthesis.
    let value = extract_json_object_with_key(raw, "currentObjective")
        .or_else(|| extract_first_json_object(raw))
        .ok_or_else(|| "no JSON object found in synthesis output".to_string())?;
    let (value, coerced_entries) = normalize_synthesis_value(value)?;
    let mut synthesis: ModelSynthesis = serde_json::from_value(value)
        .map_err(|error| synthesis_json_error_reason(&error))?;
    validate_synthesis_fields(&synthesis, segment_tool_calls, prior_anchors)?;
    let trimmed_chars = trim_synthesis_tail(&mut synthesis);
    if synthesis_size(&synthesis) > SYNTHESIS_REJECT_CHARS {
        return Err(format!(
            "synthesis too large ({chars} chars; cap {SYNTHESIS_REJECT_CHARS}). Required content cannot be trimmed safely.",
            chars = synthesis_size(&synthesis),
        ));
    }
    validate_synthesis_fields(&synthesis, segment_tool_calls, prior_anchors)?;
    Ok(ValidatedSynthesis {
        synthesis,
        normalization: SynthesisNormalization {
            coerced_entries,
            trimmed_chars,
        },
    })
}

/// Validate a model-authored synthesis against deterministic segment metadata.
/// This compatibility wrapper preserves the original API for callers that do
/// not need normalization diagnostics.
#[cfg(test)]
pub fn validate_synthesis(
    raw: &str,
    segment_tool_calls: &[SegmentToolCall],
) -> Result<ModelSynthesis, String> {
    validate_synthesis_detailed(raw, segment_tool_calls).map(|validated| validated.synthesis)
}

/// The in-band gate instruction for the segment just completed.
pub fn synthesis_gate_instruction(segment_index: u32, repair_reason: Option<&str>) -> String {
    let repair = repair_reason
        .map(|reason| format!("\nYour previous synthesis was rejected: {reason}. Correct it.\n"))
        .unwrap_or_default();
    format!(
        "SYNTHESIS GATE — pause the task. Summarize ONLY the work segment just completed as periodic synthesis {segment_index}.{repair}\nReturn a single JSON object, no prose.\nString fields: userGoal, currentObjective, toolsUsedSummary, nextIntendedStep.\nArray-of-string fields (each entry a plain string, never an object): findings (cite evidence when tool evidence exists), evidenceRefsUsed (exact verified tool call ids from this segment OR earlier recorded anchors; use [] when no tool evidence exists), ruledOutTheories, openQuestions, doNotRepeat (work that must not be redone).\nOlder verified evidence is allowed; invented or unanchored tool call IDs are not.\nOptional: currentPlanTask — the plan checklist task id (\"task-N\") this segment worked on. Omit it or use null when the work is not part of a plan checklist.\nThe object is rejected past {SYNTHESIS_REJECT_CHARS} characters — stay well under that. Do not call tools. Do not answer the task itself."
    )
}

pub fn synthesis_gate_instruction_with_evidence(
    segment_index: u32,
    repair_reason: Option<&str>,
    segment_tool_calls: &[SegmentToolCall],
    prior_anchors: &[AnchorRecord],
) -> String {
    let mut instruction = synthesis_gate_instruction(segment_index, repair_reason);
    // Bound feedback to keep it useful under pressure. The validator still
    // accepts ALL verified historic call IDs, not only the displayed subset.
    let recent = segment_tool_calls.iter().rev()
        .chain(prior_anchors.iter().rev().flat_map(|anchor| anchor.tool_calls.iter().rev()))
        .take(20)
        .map(|call| call.id.as_str())
        .collect::<Vec<_>>();
    if !recent.is_empty() {
        instruction.push_str("\nExamples of allowed evidence IDs (newest first): ");
        instruction.push_str(&recent.join(", "));
        instruction.push_str(". Other IDs from previously recorded anchors are also allowed.");
    }
    instruction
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
    // §6.5 applies to anchors too: an anchor's findings must themselves be
    // traceable to the operations that produced them, or the mechanism
    // becomes a compounding record of unverified belief (§6.3 invariant).
    // The synthesis's own evidenceRefsUsed field is model-authored and
    // already validated against this segment's real tool call ids
    // (`validate_synthesis`); render it in-band so the citation is visible
    // to the model on the NEXT turn, not just checked at commit time.
    let cited = join(&synthesis.evidence_refs_used);
    if !cited.is_empty() {
        rendered.push_str(&format!("\nCited: {cited}"));
    }
    rendered
}

/// The stable file key anchors accumulate under. §6.3 extends anchors from
/// in-turn to session scope, which means the persistence key must be the
/// SESSION identifier, not the per-turn `request_id` — otherwise every new
/// turn starts a fresh file and nothing ever carries. Falls back to
/// `request_id` only when no session id is available (e.g. a bare/ungrouped
/// run), matching the prior in-turn-only behaviour for that case.
pub fn anchor_file_key(session_id: Option<&str>, request_id: &str) -> String {
    session_id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(request_id)
        .to_string()
}

/// Append-only bounded JSONL persistence beside session evidence, keyed by
/// `anchor_file_key` so every turn in a session appends to the SAME file
/// (§6.3: session scope, append-only — never rewritten, never rolled up).
pub fn persist_anchor(paths: &CodeDwellerPaths, record: &AnchorRecord) {
    let dir = paths.sessions.join("anchors");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let key = anchor_file_key(record.session_id.as_deref(), &record.request_id);
    let Some(key) = safe_anchor_storage_key(&key) else {
        return;
    };
    let file = dir.join(format!("{key}.jsonl"));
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

fn safe_anchor_storage_key(key: &str) -> Option<String> {
    if key.is_empty() || key.chars().count() > MAX_ANCHOR_KEY_CHARS {
        return None;
    }
    if !key
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    Some(key.to_string())
}

fn valid_anchor_record(record: &AnchorRecord, requested_session_id: Option<&str>) -> bool {
    if record.anchor_id.trim().is_empty()
        || record.request_id.trim().is_empty()
        || record.run_id.trim().is_empty()
        || record.route.trim().is_empty()
        || record.created_at.trim().is_empty()
        || record.segment_index == 0
    {
        return false;
    }
    match requested_session_id {
        Some(session_id) => record.session_id.as_deref() == Some(session_id),
        None => record.session_id.is_none(),
    }
}

/// Compaction retires anchors from model replay without deleting the original
/// append-only evidence. Each checkpoint appends one retirement batch.
fn retired_anchor_ids(
    paths: &CodeDwellerPaths,
    key: &str,
) -> CommandResult<std::collections::HashSet<String>> {
    let path = paths.sessions.join("anchors").join(format!("{key}.retired.jsonl"));
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(CommandError::CompactFailed(format!(
            "read anchor retirement ledger {}: {error}", path.display()
        ))),
    };
    let mut retired = std::collections::HashSet::new();
    for (index, line) in raw.lines().enumerate() {
        let batch: Vec<String> = serde_json::from_str(line).map_err(|error| {
            CommandError::CompactFailed(format!(
                "invalid anchor retirement ledger {} line {}: {error}",
                path.display(),
                index + 1
            ))
        })?;
        retired.extend(batch);
    }
    Ok(retired)
}

pub fn retire_session_anchors(
    paths: &CodeDwellerPaths,
    session_id: &str,
    anchor_ids: &[String],
) -> CommandResult<()> {
    if anchor_ids.is_empty() {
        return Ok(());
    }
    let key = safe_anchor_storage_key(session_id).ok_or_else(|| {
        CommandError::InvalidInput("invalid session id for anchor retirement".to_string())
    })?;
    // Refuse a corrupt/unreadable ledger instead of pretending anchors were retired.
    let already_retired = retired_anchor_ids(paths, &key)?;
    let additions: Vec<&String> = anchor_ids
        .iter()
        .filter(|id| !already_retired.contains(id.as_str()))
        .collect();
    if additions.is_empty() {
        return Ok(());
    }
    let dir = paths.sessions.join("anchors");
    fs::create_dir_all(&dir).map_err(|error| {
        CommandError::CompactFailed(format!("create anchor retirement directory: {error}"))
    })?;
    let path = dir.join(format!("{key}.retired.jsonl"));
    let line = serde_json::to_string(&additions).map_err(|error| {
        CommandError::CompactFailed(format!("serialize anchor retirement: {error}"))
    })?;
    use std::io::Write;
    let mut handle = fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|error| {
        CommandError::CompactFailed(format!("open anchor retirement ledger {}: {error}", path.display()))
    })?;
    writeln!(handle, "{line}").map_err(|error| {
        CommandError::CompactFailed(format!("append anchor retirement ledger {}: {error}", path.display()))
    })?;
    handle.sync_all().map_err(|error| {
        CommandError::CompactFailed(format!("sync anchor retirement ledger {}: {error}", path.display()))
    })
}

/// Load the newest bounded set of anchors for a scope and return them in
/// segment order. The request-ID fallback is intentionally retained for
/// explicitly unscoped background/test runs; a session-scoped read always
/// filters records whose embedded owner does not match that session.
pub fn load_session_anchors(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    request_id: &str,
) -> CommandResult<Vec<AnchorRecord>> {
    load_session_anchors_with_retired(paths, session_id, request_id, false)
}

/// Model replay excludes retired anchors; historical UI hydration includes
/// them. Retirement never deletes evidence or rewrites the chat timeline.
fn load_session_anchors_with_retired(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    request_id: &str,
    include_retired: bool,
) -> CommandResult<Vec<AnchorRecord>> {
    let key = anchor_file_key(session_id, request_id);
    let Some(key) = safe_anchor_storage_key(&key) else {
        return Ok(Vec::new());
    };
    // Validate the retirement ledger even if the original anchor file is
    // absent. Corrupt checkpoint metadata must never look like an empty chain.
    let retired = retired_anchor_ids(paths, &key)?;
    let file = paths.sessions.join("anchors").join(format!("{key}.jsonl"));
    let raw = match fs::read_to_string(&file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(CommandError::CompactFailed(format!(
            "read session anchors {}: {error}", file.display()
        ))),
    };
    let mut records: Vec<AnchorRecord> = raw
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<AnchorRecord>(line).ok())
        .filter(|record| valid_anchor_record(record, session_id))
        .filter(|record| include_retired || !retired.contains(&record.anchor_id))
        .take(MAX_SESSION_ANCHOR_RECORDS)
        .collect();
    records.sort_by(|left, right| {
        left.segment_index
            .cmp(&right.segment_index)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.anchor_id.cmp(&right.anchor_id))
    });
    Ok(records)
}

/// Read-only session-scoped anchor hydration command. The caller supplies an
/// opaque session id, never a filesystem path; strict key validation prevents
/// traversal or arbitrary-file reads while keeping the returned records
/// bounded and owner-filtered.
#[tauri::command]
pub fn segment_anchors_for_session(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<Vec<SegmentAnchorRecordSummary>> {
    let session_id = session_id.trim();
    if safe_anchor_storage_key(session_id).is_none() {
        return Err(CommandError::InvalidInput(
            "sessionId must be a non-empty opaque session identifier".to_string(),
        ));
    }
    Ok(load_session_anchors_with_retired(paths.inner(), Some(session_id), "", true)?
        .iter()
        .map(SegmentAnchorRecordSummary::from)
        .collect())
}

/// Event payload shared by the anchor lifecycle events.
pub fn anchor_event_payload(record: &AnchorRecord) -> Value {
    let mut payload = json!({
        "anchorId": record.anchor_id,
        "sessionId": record.session_id,
        "requestId": record.request_id,
        "runId": record.run_id,
        "triggerReason": record.trigger_reason,
        "toolCallCount": record.tool_calls.len(),
        "evidenceRefCount": record.evidence_refs.len(),
        "validationStatus": record.validation_status,
        "segmentIndex": record.segment_index,
        "contextPressureAtCreation": record.context_pressure_at_creation,
    });
    if let Some(normalization) = &record.synthesis_normalization {
        if let Some(object) = payload.as_object_mut() {
            object.insert(
                "synthesisNormalization".to_string(),
                serde_json::to_value(normalization).unwrap_or(Value::Null),
            );
        }
    }
    payload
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
        state_with_tier(eligible, ContinuityTier::Aggressive)
    }

    fn state_with_tier(eligible: bool, tier: ContinuityTier) -> SegmentAnchorState {
        SegmentAnchorState::with_carried_anchors(
            eligible,
            "req-1",
            "local",
            false,
            None,
            None,
            tier,
            Vec::new(),
        )
    }

    #[test]
    fn gate_fires_only_when_the_anchor_line_is_crossed() {
        let mut s = state(true);
        s.record_executed_calls(calls());
        // Below the line: no gate, whatever the call count.
        assert_eq!(s.should_fire_gate(2, 10_000, 80_000, 68_000), None);
        assert_eq!(s.should_fire_gate(40, 10_000, 80_000, 68_000), None);
        // At/above the line: the pressure trigger fires (>= 1 call since).
        assert_eq!(
            s.should_fire_gate(6, 68_000, 80_000, 68_000),
            Some("context_pressure")
        );
        assert_eq!(
            s.should_fire_gate(1, 71_000, 80_000, 68_000),
            Some("context_pressure")
        );
        // Ineligible runs never gate.
        let mut ineligible = state(false);
        ineligible.record_executed_calls(calls());
        assert_eq!(ineligible.should_fire_gate(20, 70_000, 80_000, 68_000), None);
        // No calls since last anchor: nothing to summarize.
        let empty = state(true);
        assert_eq!(empty.should_fire_gate(0, 70_000, 80_000, 68_000), None);
    }

    #[test]
    fn off_tier_never_fires_a_gate() {
        let mut s = state_with_tier(true, ContinuityTier::Off);
        s.record_executed_calls(calls());
        // Even overwhelming pressure/call-count never fires: Off has no thresholds.
        assert_eq!(s.should_fire_gate(1000, 100_000, 80_000, 68_000), None);
    }

    fn frontier_state(eligible: bool, tier: ContinuityTier) -> SegmentAnchorState {
        SegmentAnchorState::with_carried_anchors(
            eligible,
            "req-frontier",
            "frontier-subscription",
            true,
            None,
            None,
            tier,
            Vec::new(),
        )
    }

    #[test]
    fn frontier_routes_gate_on_pressure_never_on_call_count() {
        let mut s = frontier_state(true, ContinuityTier::Balanced);
        s.record_executed_calls(calls());
        // The exact observed frontier failure mode: 91 calls at 43% of a 272k
        // window. The line is the only trigger (line set to 150k, ~55% of the
        // window), so call volume alone never fires, no matter how many calls
        // accumulate.
        assert_eq!(s.should_fire_gate(24, 60_000, 272_000, 150_000), None);
        assert_eq!(s.should_fire_gate(48, 100_000, 272_000, 150_000), None);
        assert_eq!(s.should_fire_gate(91, 116_000, 272_000, 150_000), None);
        // Crossing the line fires regardless of call count.
        assert_eq!(
            s.should_fire_gate(12, 170_000, 272_000, 150_000),
            Some("context_pressure")
        );
        assert_eq!(
            s.should_fire_gate(2, 200_000, 272_000, 150_000),
            Some("context_pressure")
        );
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
    fn committed_anchor_preserves_evidence_view_semantics() {
        let mut s = state(true);
        s.record_executed_calls(calls());
        s.record_evidence_views([
            AnchorEvidenceReference {
                tool_call_id: "call-1".into(),
                view_kind: "summary".into(),
                source: "src/main.rs".into(),
                coverage: json!({
                    "sourceComplete": false,
                    "selectionComplete": false,
                    "sourceBytes": 1_000_000,
                    "returnedBytes": 4_096,
                }),
            },
            AnchorEvidenceReference {
                tool_call_id: "call-2".into(),
                view_kind: "range".into(),
                source: "src/lib.rs".into(),
                coverage: json!({
                    "sourceComplete": false,
                    "selectionComplete": true,
                    "startLine": 10,
                    "endLine": 20,
                }),
            },
        ]);

        let record = s.commit_anchor("call_count", 20, None, 8);

        assert_eq!(record.evidence_views.len(), 2);
        assert_eq!(record.evidence_views[0].view_kind, "summary");
        assert_eq!(record.evidence_views[0].coverage["sourceComplete"], false);
        assert_eq!(record.evidence_views[1].view_kind, "range");
        assert_eq!(record.evidence_views[1].coverage["selectionComplete"], true);
        assert!(s.segment_evidence_views.is_empty());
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
        // A synthesis in the size range models actually emit is accepted, not
        // burned on a repair round to reclaim a few dozen characters.
        let realistic = format!(
            "{{\"currentObjective\":\"x\",\"findings\":[\"{}\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"z\"}}",
            "a".repeat(3_700)
        );
        let accepted = validate_synthesis(&realistic, &seg);
        assert!(accepted.is_ok(), "{accepted:?}");
        // No JSON at all rejected.
        assert!(validate_synthesis("I could not summarize.", &seg).is_err());
    }

    #[test]
    fn synthesis_without_tool_calls_can_checkpoint_non_tool_context() {
        let raw = r#"{"currentObjective":"continue the session","findings":["The current direction and constraints are preserved."],"evidenceRefsUsed":[],"nextIntendedStep":"continue"}"#;
        let validated = validate_synthesis_detailed(raw, &[])
            .expect("pre-compaction synthesis must work even when the segment has no tool calls");
        assert!(validated.synthesis.evidence_refs_used.is_empty());
        assert_eq!(validated.synthesis.next_intended_step, "continue");
    }

    #[test]
    fn synthesis_accepts_real_evidence_from_prior_anchored_segment() {
        let mut anchored = state(true);
        anchored.record_executed_calls(calls());
        let earlier = anchored.commit_anchor("context_pressure", 81, None, 2);
        let current = vec![SegmentToolCall {
            id: "call-current".to_string(), name: "git_diff".to_string(), ok: true,
        }];
        let raw = r#"{"currentObjective":"audit","findings":["Earlier finding remains relevant"],"evidenceRefsUsed":["call-1 / read_file"],"nextIntendedStep":"report"}"#;
        assert!(validate_synthesis_detailed(raw, &current).is_err());
        assert!(validate_synthesis_detailed_with_history(raw, &current, &[earlier.clone()]).is_ok());
        let fabricated = raw.replace("call-1 / read_file", "call-invented / read_file");
        assert!(validate_synthesis_detailed_with_history(&fabricated, &current, &[earlier]).is_err());
    }

    #[test]
    fn synthesis_normalizes_object_nested_and_scalar_entries() {
        let seg = calls();
        let raw = json!({
            "currentObjective": "audit auth",
            "findings": [
                {"evidence": "call-1", "finding": "JWT unsigned", "path": "src/auth.rs"},
                ["nested", 7, true],
                42
            ],
            "evidenceRefsUsed": ["call-1"],
            "nextIntendedStep": "check sessions"
        })
        .to_string();
        let validated = validate_synthesis_detailed(&raw, &seg).expect("coercion should succeed");
        assert_eq!(validated.normalization.coerced_entries, 3);
        assert!(validated.synthesis.findings[0].starts_with("finding: JWT unsigned"));
        assert!(validated.synthesis.findings[1].contains("nested"));
        assert_eq!(validated.synthesis.findings[2], "42");
    }

    #[test]
    fn synthesis_trims_optional_tail_entries_but_preserves_required_fields() {
        let seg = calls();
        let raw = json!({
            "currentObjective": "objective",
            "findings": ["required finding", "old finding one", "old finding two"],
            "evidenceRefsUsed": ["call-1"],
            "ruledOutTheories": ["r1", "r2", "r3"],
            "doNotRepeat": ["done-1", "done-2"],
            "openQuestions": ["q1", "q2"],
            "toolsUsedSummary": "x".repeat(4_000),
            "userGoal": "goal",
            "nextIntendedStep": "next"
        })
        .to_string();
        let validated = validate_synthesis_detailed(&raw, &seg).expect("tail should be bounded");
        assert!(validated.normalization.trimmed_chars > 0);
        assert!(!validated.synthesis.findings.is_empty());
        assert_eq!(validated.synthesis.current_objective, "objective");
        assert_eq!(validated.synthesis.next_intended_step, "next");
        assert!(synthesis_size(&validated.synthesis) <= SYNTHESIS_REJECT_CHARS);
    }

    #[test]
    fn synthesis_keeps_unicode_entries_as_whole_values() {
        let seg = calls();
        let unicode = "🧪界".repeat(120);
        let raw = json!({
            "currentObjective": "unicode",
            "findings": [{"finding": unicode, "evidence": "call-1"}],
            "evidenceRefsUsed": ["call-1"],
            "nextIntendedStep": "next"
        })
        .to_string();
        let validated = validate_synthesis_detailed(&raw, &seg).expect("unicode should parse");
        assert!(validated.synthesis.findings[0].contains("🧪界"));
    }

    #[test]
    fn gate_instruction_states_the_enforced_budget_and_field_shapes() {
        let instruction = synthesis_gate_instruction(1, None);
        // The model must be told the number it is actually measured by; a token
        // budget it cannot map to the char cap produces near-miss rejections.
        assert!(
            instruction.contains(&SYNTHESIS_REJECT_CHARS.to_string()),
            "{instruction}"
        );
        assert!(!instruction.contains("350 tokens"), "{instruction}");
        assert!(instruction.contains("String fields:"), "{instruction}");
        assert!(instruction.contains("Array-of-string fields"), "{instruction}");
        assert!(instruction.contains("currentPlanTask"), "{instruction}");
    }

    #[test]
    fn current_plan_task_is_optional_on_the_synthesis() {
        let seg = calls();
        // Anchors fire on every segment, most of which are not plan work — a
        // synthesis without the field must never be rejected.
        let without = validate_synthesis(
            "{\"currentObjective\":\"x\",\"findings\":[\"y\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"z\"}",
            &seg,
        )
        .expect("synthesis without currentPlanTask must be accepted");
        assert_eq!(without.current_plan_task, None);
        // An explicit null is equally acceptable, and so is a task id.
        let null = validate_synthesis(
            "{\"currentObjective\":\"x\",\"findings\":[\"y\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"z\",\"currentPlanTask\":null}",
            &seg,
        )
        .expect("explicit null must be accepted");
        assert_eq!(null.current_plan_task, None);
        let carried = validate_synthesis(
            "{\"currentObjective\":\"x\",\"findings\":[\"y\"],\"evidenceRefsUsed\":[\"call-1\"],\"nextIntendedStep\":\"z\",\"currentPlanTask\":\"task-3\"}",
            &seg,
        )
        .expect("a task id must be accepted");
        assert_eq!(carried.current_plan_task.as_deref(), Some("task-3"));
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

    #[test]
    fn rendered_anchor_cites_the_evidence_it_used() {
        // §6.5 applies to anchors: a finding without a citation is exactly
        // the unverifiable-summary failure mode §2 warns against.
        let mut s = state(true);
        s.record_executed_calls(calls());
        let record = s.commit_anchor(
            "call_count",
            10,
            Some(ModelSynthesis {
                current_objective: "audit config".into(),
                findings: vec!["repeatPenalty defaults to 1.1".into()],
                evidence_refs_used: vec!["call-1".into()],
                next_intended_step: "check callers".into(),
                ..ModelSynthesis::default()
            }),
            2,
        );
        let rendered = render_anchor_message(&record);
        assert!(rendered.contains("Cited: call-1"), "{rendered}");
    }

    fn temp_anchor_paths(tag: &str) -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-anchors-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"))
    }

    #[test]
    fn anchor_file_key_prefers_session_id_over_request_id() {
        assert_eq!(anchor_file_key(Some("sess-1"), "req-9"), "sess-1");
        assert_eq!(anchor_file_key(None, "req-9"), "req-9");
        assert_eq!(anchor_file_key(Some(""), "req-9"), "req-9");
    }

    #[test]
    fn persisted_anchors_from_different_turns_of_the_same_session_accumulate_in_one_file() {
        // §6.3: session scope, not in-turn scope — two DIFFERENT request_ids
        // in the SAME session must land in the same append-only file.
        let paths = temp_anchor_paths("carry");
        let mut s1 = SegmentAnchorState::with_carried_anchors(
            true, "req-turn-1", "local", false, Some("sess-carry".into()), None,
            ContinuityTier::Aggressive, Vec::new(),
        );
        s1.record_executed_calls(calls());
        let first = s1.commit_anchor("call_count", 20, None, 8);
        persist_anchor(&paths, &first);

        let mut s2 = SegmentAnchorState::with_carried_anchors(
            true, "req-turn-2", "local", false, Some("sess-carry".into()), None,
            ContinuityTier::Aggressive, Vec::new(),
        );
        s2.record_executed_calls(calls());
        let second = s2.commit_anchor("call_count", 20, None, 8);
        persist_anchor(&paths, &second);

        let loaded = load_session_anchors(&paths, Some("sess-carry"), "req-turn-2").unwrap();
        assert_eq!(loaded.len(), 2, "both turns' anchors must accumulate");
        assert_eq!(loaded[0].anchor_id, first.anchor_id);
        assert_eq!(loaded[1].anchor_id, second.anchor_id);
        let _ = std::fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn retired_anchors_remain_on_disk_but_never_replay_after_compaction() {
        let paths = temp_anchor_paths("retirement");
        let mut state = SegmentAnchorState::with_carried_anchors(
            true, "req-1", "local", false, Some("sess-retire".into()), None,
            ContinuityTier::Aggressive, Vec::new(),
        );
        state.record_executed_calls(calls());
        let first = state.commit_anchor("call_count", 10, None, 8);
        persist_anchor(&paths, &first);
        let second = state.commit_anchor("call_count", 10, None, 8);
        persist_anchor(&paths, &second);
        retire_session_anchors(&paths, "sess-retire", &[first.anchor_id.clone()]).unwrap();
        // An idempotent retry must not duplicate the retirement.
        retire_session_anchors(&paths, "sess-retire", &[first.anchor_id.clone()]).unwrap();
        let active = load_session_anchors(&paths, Some("sess-retire"), "req-2").unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].anchor_id, second.anchor_id);
        let visible = load_session_anchors_with_retired(&paths, Some("sess-retire"), "", true).unwrap();
        assert_eq!(visible.len(), 2, "compaction retirement must not erase historical UI anchors");
        assert!(visible.iter().any(|anchor| anchor.anchor_id == first.anchor_id));
        let summary = SegmentAnchorRecordSummary::from(&visible[0]);
        let serialized = serde_json::to_value(&summary).unwrap();
        assert_eq!(serialized["runId"], json!(visible[0].run_id));
        assert_eq!(serialized["route"], json!(visible[0].route));
        let historical = std::fs::read_to_string(
            paths.sessions.join("anchors").join("sess-retire.jsonl")
        ).unwrap();
        assert!(historical.contains(&first.anchor_id), "retirement must preserve evidence");
        // Fresh anchors written after compaction are still visible.
        let third = state.commit_anchor("call_count", 10, None, 8);
        persist_anchor(&paths, &third);
        let active = load_session_anchors(&paths, Some("sess-retire"), "req-3").unwrap();
        assert_eq!(active.len(), 2);
        assert!(active.iter().any(|anchor| anchor.anchor_id == third.anchor_id));
        let _ = std::fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn corrupt_retirement_ledger_does_not_silently_resurrect_anchors() {
        let paths = temp_anchor_paths("retirement-corrupt");
        let dir = paths.sessions.join("anchors");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sess-corrupt.retired.jsonl"), b"invalid-json\n").unwrap();
        let error = load_session_anchors(&paths, Some("sess-corrupt"), "").unwrap_err();
        assert!(format!("{error:?}").contains("invalid anchor retirement ledger"));
        let _ = std::fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn session_anchor_reads_are_bounded_validated_and_owner_filtered() {
        use std::io::Write;

        let paths = temp_anchor_paths("bounded");
        let dir = paths.sessions.join("anchors");
        std::fs::create_dir_all(&dir).unwrap();
        let mut seed = state(true);
        seed.record_executed_calls(calls());
        let template = seed.commit_anchor("call_count", 20, None, 8);
        let file = dir.join("sess-bounded.jsonl");
        let mut handle = std::fs::File::create(&file).unwrap();
        for segment in 1..=300_u32 {
            let mut record = template.clone();
            record.anchor_id = format!("anchor-{segment}");
            record.request_id = format!("request-{segment}");
            record.run_id = record.request_id.clone();
            record.session_id = Some("sess-bounded".to_string());
            record.segment_index = segment;
            writeln!(handle, "{}", serde_json::to_string(&record).unwrap()).unwrap();
        }
        let mut foreign = template;
        foreign.anchor_id = "anchor-foreign".to_string();
        foreign.session_id = Some("sess-other".to_string());
        foreign.segment_index = 999;
        writeln!(handle, "{}", serde_json::to_string(&foreign).unwrap()).unwrap();

        let loaded = load_session_anchors(&paths, Some("sess-bounded"), "ignored").unwrap();
        assert_eq!(loaded.len(), MAX_SESSION_ANCHOR_RECORDS);
        assert_eq!(loaded.first().map(|record| record.segment_index), Some(45));
        assert_eq!(loaded.last().map(|record| record.segment_index), Some(300));
        assert!(loaded.iter().all(|record| record.session_id.as_deref() == Some("sess-bounded")));
        assert!(safe_anchor_storage_key("..\\outside").is_none());
        let _ = std::fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn synthesis_json_error_reason_sanitizes_model_payload() {
        let sentinel = "THIS_MODEL_TEXT_MUST_NOT_REACH_THE_UI";
        let raw = format!(r#"{{"currentObjective": "{sentinel}", "findings": "not_an_array_type"}}"#);
        let res = validate_synthesis(&raw, &[]);
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert!(err.contains("synthesis JSON did not parse"), "{err}");
        assert!(err.contains("line"), "{err}");
        assert!(err.contains("column"), "{err}");
        assert!(!err.contains(sentinel), "raw model text must not be interpolated into error reason");
    }

    #[test]
    fn carried_anchors_seed_chaining_for_the_next_commit() {
        // A new turn seeded with a prior turn's anchor must chain its own
        // next anchor onto it (previous_anchor_id) and continue the segment
        // index, rather than restarting at 1 — the whole point of extending
        // scope from in-turn to session.
        let mut prior = SegmentAnchorState::with_carried_anchors(
            true, "req-1", "local", false, Some("sess-chain".into()), None,
            ContinuityTier::Aggressive, Vec::new(),
        );
        prior.record_executed_calls(calls());
        let earlier = prior.commit_anchor("call_count", 20, None, 8);

        let mut next_turn = SegmentAnchorState::with_carried_anchors(
            true, "req-2", "local", false, Some("sess-chain".into()), None,
            ContinuityTier::Aggressive, vec![earlier.clone()],
        );
        next_turn.record_executed_calls(calls());
        let chained = next_turn.commit_anchor("call_count", 20, None, 8);
        assert_eq!(chained.segment_index, 2);
        assert_eq!(chained.previous_anchor_id, Some(earlier.anchor_id));
    }
}

// ---------------------------------------------------------------------------
// String-aware balanced-brace JSON extraction.
//
// Reasoning models wrap structured output in prose, fences, and sometimes a
// second concatenated object, so whole-string parsing dies on trailing bytes.
// This stops at the first complete object and ignores the rest. It lived in
// the planner until the planner was removed; nothing about it was ever
// plan-specific.
// ---------------------------------------------------------------------------

fn match_balanced_brace(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
}


/// Find the first parseable JSON object in `raw` whose top level contains
/// `key`. Noise (prose, fences, reasoning) around the object is expected.
pub(crate) fn extract_json_object_with_key(raw: &str, key: &str) -> Option<Value> {
    let bytes = raw.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'{' {
            index += 1;
            continue;
        }
        if let Some(end) = match_balanced_brace(bytes, index) {
            if let Ok(parsed) = serde_json::from_slice::<Value>(&bytes[index..=end]) {
                if parsed
                    .as_object()
                    .is_some_and(|object| object.contains_key(key))
                {
                    return Some(parsed);
                }
            }
        }
        index += 1;
    }
    None
}

/// Find the first parseable JSON object in noisy output regardless of keys
/// (used by intake triage proposals).
pub(crate) fn extract_first_json_object(raw: &str) -> Option<Value> {
    let bytes = raw.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'{' {
            index += 1;
            continue;
        }
        if let Some(end) = match_balanced_brace(bytes, index) {
            if let Ok(parsed) = serde_json::from_slice::<Value>(&bytes[index..=end]) {
                if parsed.is_object() {
                    return Some(parsed);
                }
            }
        }
        index += 1;
    }
    None
}
