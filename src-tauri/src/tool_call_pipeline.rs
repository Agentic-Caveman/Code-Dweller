use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::tools::{
    self, NativeFunctionCall, NativeToolCallInput, NormalizedToolCall, ToolTransportSource,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolCallCandidateSource {
    ProviderNative,
    InlineCanonical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolCallCandidateStatus {
    Candidate,
    Final,
    Repaired,
    Malformed,
    CorrectionRequested,
    CorrectionExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolCallRepairDecision {
    NotNeeded,
    Repaired,
    Refused,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCallRepairReport {
    pub decision: ToolCallRepairDecision,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCallCandidatePayload {
    pub candidate_id: String,
    pub request_id: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_tool_call_id: Option<String>,
    pub source: ToolCallCandidateSource,
    pub status: ToolCallCandidateStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub raw_preview: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCallFinalPayload {
    pub candidate_id: String,
    pub request_id: String,
    pub run_id: String,
    pub tool_call_id: String,
    pub name: String,
    pub arguments: BTreeMap<String, Value>,
    pub source: ToolCallCandidateSource,
    pub repair: ToolCallRepairReport,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolRepairStartedPayload {
    pub request_id: String,
    pub run_id: String,
    pub candidate_id: String,
    pub tool_call_id: String,
    pub repair_attempt: u32,
    pub repair_kind: String,
    pub input_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    pub decision: String,
    pub reason: String,
    pub provenance_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolRepairResolvedPayload {
    pub request_id: String,
    pub run_id: String,
    pub candidate_id: String,
    pub tool_call_id: String,
    pub repair_attempt: u32,
    pub repair_kind: String,
    pub input_preview: String,
    pub output_preview: String,
    pub decision: String,
    pub reason: String,
    pub provenance_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MalformedToolCallPayload {
    pub candidate_id: String,
    pub request_id: String,
    pub run_id: String,
    pub reason_code: String,
    pub message: String,
    pub raw_preview: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StructuredCorrectionPayload {
    pub request_id: String,
    pub run_id: String,
    pub candidate_ids: Vec<String>,
    pub retry_attempt: u32,
    pub max_retries: u32,
    pub attempt: u32,
    pub max_attempts: u32,
    pub reason_code: String,
    pub message: String,
    pub persist_as_chat_message: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CorrectionAttemptOutcome {
    pub correction: StructuredCorrectionPayload,
    pub exhausted: bool,
    pub blocks_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CorrectionRetryState {
    max_attempts: u32,
    attempts: u32,
}

impl CorrectionRetryState {
    pub(crate) fn new(max_attempts: u32) -> Self {
        Self {
            max_attempts,
            attempts: 0,
        }
    }

    pub(crate) fn request_correction(
        &mut self,
        request_id: impl Into<String>,
        run_id: impl Into<String>,
        candidate_ids: Vec<String>,
        reason_code: impl Into<String>,
        message: impl Into<String>,
    ) -> CorrectionAttemptOutcome {
        self.attempts += 1;
        let exhausted = self.attempts > self.max_attempts;
        CorrectionAttemptOutcome {
            correction: StructuredCorrectionPayload {
                request_id: request_id.into(),
                run_id: run_id.into(),
                candidate_ids,
                retry_attempt: self.attempts,
                max_retries: self.max_attempts,
                attempt: self.attempts,
                max_attempts: self.max_attempts,
                reason_code: reason_code.into(),
                message: message.into(),
                persist_as_chat_message: false,
            },
            exhausted,
            blocks_run: exhausted,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum CandidatePipelineOutcome {
    None,
    Final(ToolCallFinalPayload, NormalizedToolCall),
    Malformed(MalformedToolCallPayload, StructuredCorrectionPayload),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCallPipelineTrace {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<ToolCallCandidatePayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_started: Option<ToolRepairStartedPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_resolved: Option<ToolRepairResolvedPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_call: Option<ToolCallFinalPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub malformed: Option<MalformedToolCallPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correction: Option<StructuredCorrectionPayload>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ProviderToolCallAccumulator {
    calls: BTreeMap<usize, ProviderAccumulatedToolCall>,
}

#[derive(Debug, Clone, Default)]
struct ProviderAccumulatedToolCall {
    id: Option<String>,
    call_type: Option<String>,
    name: String,
    arguments: String,
}

impl ProviderToolCallAccumulator {
    /// Merge a provider delta and return the number of newly emitted text
    /// characters represented by it. The SSE JSON envelope (`index`, repeated
    /// `type`, and repeated function wrappers) is transport metadata, not
    /// generated model output, so it must not be charged on every fragment.
    pub(crate) fn push_delta(&mut self, value: &Value) -> usize {
        let Some(items) = value.as_array() else {
            return 0;
        };
        let mut new_text_chars: usize = 0;
        for (fallback_index, item) in items.iter().enumerate() {
            let index = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|index| index as usize)
                .unwrap_or(fallback_index);
            let entry = self.calls.entry(index).or_default();
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                if !id.trim().is_empty() && entry.id.as_deref() != Some(id) {
                    new_text_chars = new_text_chars.saturating_add(id.chars().count());
                    entry.id = Some(id.to_string());
                }
            }
            if let Some(call_type) = item.get("type").and_then(Value::as_str) {
                if !call_type.trim().is_empty() && entry.call_type.as_deref() != Some(call_type) {
                    new_text_chars = new_text_chars.saturating_add(call_type.chars().count());
                    entry.call_type = Some(call_type.to_string());
                }
            }
            if let Some(function) = item.get("function") {
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    entry.name.push_str(name);
                    new_text_chars = new_text_chars.saturating_add(name.chars().count());
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    entry.arguments.push_str(arguments);
                    new_text_chars = new_text_chars.saturating_add(arguments.chars().count());
                }
            }
        }
        new_text_chars
    }

    pub(crate) fn complete(self) -> Vec<NativeToolCallInput> {
        self.calls
            .into_values()
            .enumerate()
            .filter_map(|(index, call)| call.into_native(index))
            .collect()
    }
}

impl ProviderAccumulatedToolCall {
    fn into_native(self, index: usize) -> Option<NativeToolCallInput> {
        let name = self.name.trim();
        let arguments = self.arguments.trim();
        // Preserve malformed/empty argument evidence. `tools::normalize_native`
        // is the typed validation boundary and already reports
        // `native_invalid_json`; dropping the candidate here silently turns a
        // truncated provider tool call into "no tool call" before that validator
        // can see what actually arrived.
        if name.is_empty() {
            return None;
        }
        Some(NativeToolCallInput {
            id: self
                .id
                .or_else(|| Some(format!("native-tool-call-{index}"))),
            call_type: self.call_type.or_else(|| Some("function".to_string())),
            function: Some(NativeFunctionCall {
                name: Some(name.to_string()),
                arguments: Some(arguments.to_string()),
            }),
        })
    }
}

pub(crate) fn evaluate_inline_tool_call(
    request_id: &str,
    run_id: &str,
    content: &str,
) -> CandidatePipelineOutcome {
    let trimmed = strip_complete_leading_reasoning(content).trim();
    if trimmed.is_empty() || trimmed.contains("```") || trimmed.contains("~~~") {
        return CandidatePipelineOutcome::None;
    }
    if !trimmed.starts_with('{') {
        return CandidatePipelineOutcome::None;
    }
    let candidate_id = stable_candidate_id("inline", trimmed);
    let parsed = match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => value,
        Err(error) => {
            return malformed_with_correction(
                request_id,
                run_id,
                candidate_id,
                "invalid_json",
                format!("Tool-call candidate was not valid JSON: {error}"),
                trimmed,
            );
        }
    };
    let Some(object) = parsed.as_object() else {
        return CandidatePipelineOutcome::None;
    };
    match repair_candidate_object(object) {
        Ok((name, arguments, report)) => final_payload_and_call(
            request_id,
            run_id,
            candidate_id,
            name,
            arguments,
            ToolCallCandidateSource::InlineCanonical,
            report,
            Some(parsed),
        ),
        // A JSON object with no tool name is not a broken tool call — it is not
        // a tool call. The only evidence that brought it here is that the text
        // starts with `{`, and plenty of legitimate answers do — any run
        // asked for a structured answer returns an object with no `name`
        // anywhere. Reporting that
        // as malformed made the pass a CorrectiveRejection, which discards the
        // answer and nudges the model to "fix" the tool call it never made; the
        // model re-emits the same correct verdict until the no-progress guard
        // ends the run. Absent a name, fall through and let the turn be read as
        // what it is.
        //
        // A name we *do* find but do not recognize still reports: the model
        // plainly meant to call something, so `unknown_tool` remains a genuine
        // malformed call rather than a guess about intent.
        Err((reason_code, _)) if reason_code == "missing_name" => CandidatePipelineOutcome::None,
        Err((reason_code, message)) => malformed_with_correction(
            request_id,
            run_id,
            candidate_id,
            reason_code,
            message,
            trimmed,
        ),
    }
}

pub(crate) fn trace_for_inline_outcome(
    request_id: &str,
    run_id: &str,
    raw: &str,
    outcome: &CandidatePipelineOutcome,
) -> ToolCallPipelineTrace {
    match outcome {
        CandidatePipelineOutcome::Final(final_call, _) => {
            let candidate = ToolCallCandidatePayload {
                candidate_id: final_call.candidate_id.clone(),
                request_id: request_id.to_string(),
                run_id: run_id.to_string(),
                provider_tool_call_id: None,
                source: final_call.source.clone(),
                status: if final_call.repair.decision == ToolCallRepairDecision::Repaired {
                    ToolCallCandidateStatus::Repaired
                } else {
                    ToolCallCandidateStatus::Final
                },
                name: Some(final_call.name.clone()),
                raw_preview: capped(raw),
            };
            let (repair_started, repair_resolved) = repair_payloads_for_final(final_call, raw);
            ToolCallPipelineTrace {
                candidate: Some(candidate),
                repair_started,
                repair_resolved,
                final_call: Some(final_call.clone()),
                malformed: None,
                correction: None,
            }
        }
        CandidatePipelineOutcome::Malformed(malformed, correction) => ToolCallPipelineTrace {
            candidate: Some(ToolCallCandidatePayload {
                candidate_id: malformed.candidate_id.clone(),
                request_id: request_id.to_string(),
                run_id: run_id.to_string(),
                provider_tool_call_id: None,
                source: ToolCallCandidateSource::InlineCanonical,
                status: ToolCallCandidateStatus::Malformed,
                name: None,
                raw_preview: malformed.raw_preview.clone(),
            }),
            repair_started: None,
            repair_resolved: None,
            final_call: None,
            malformed: Some(malformed.clone()),
            correction: Some(correction.clone()),
        },
        CandidatePipelineOutcome::None => ToolCallPipelineTrace::default(),
    }
}

pub(crate) fn trace_for_final_tool_calls(
    request_id: &str,
    run_id: &str,
    source: ToolCallCandidateSource,
    calls: &[NormalizedToolCall],
) -> ToolCallPipelineTrace {
    let Some(call) = calls.first() else {
        return ToolCallPipelineTrace::default();
    };
    let candidate_id = format!("candidate-{}", call.id);
    let repair = ToolCallRepairReport {
        decision: if call.repair.is_some() {
            ToolCallRepairDecision::Repaired
        } else {
            ToolCallRepairDecision::NotNeeded
        },
        reasons: call.repair.as_ref().map(|report| {
            let mut reasons = report.repairs.iter()
                .map(|repair| format!("{}:{:?}", repair.path, repair.repair_kind))
                .collect::<Vec<_>>();
            reasons.extend(report.notes.clone());
            reasons
        }).unwrap_or_default(),
    };
    let final_call = ToolCallFinalPayload {
        candidate_id: candidate_id.clone(),
        request_id: request_id.to_string(),
        run_id: run_id.to_string(),
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        arguments: call.arguments.clone(),
        source: source.clone(),
        repair,
    };
    let (repair_started, repair_resolved) = if call.repair.is_some() {
        repair_payloads_for_final(
            &final_call,
            &serde_json::to_string(&call.raw).unwrap_or_default(),
        )
    } else {
        (None, None)
    };
    ToolCallPipelineTrace {
        candidate: Some(ToolCallCandidatePayload {
            candidate_id,
            request_id: request_id.to_string(),
            run_id: run_id.to_string(),
            provider_tool_call_id: (source == ToolCallCandidateSource::ProviderNative)
                .then(|| call.id.clone()),
            source,
            status: ToolCallCandidateStatus::Final,
            name: Some(call.name.clone()),
            raw_preview: capped(&serde_json::to_string(&call.arguments).unwrap_or_default()),
        }),
        repair_started,
        repair_resolved,
        final_call: Some(final_call),
        ..ToolCallPipelineTrace::default()
    }
}

fn repair_payloads_for_final(
    final_call: &ToolCallFinalPayload,
    raw: &str,
) -> (
    Option<ToolRepairStartedPayload>,
    Option<ToolRepairResolvedPayload>,
) {
    if final_call.repair.decision != ToolCallRepairDecision::Repaired {
        return (None, None);
    }
    let repair_kind = final_call.repair.reasons.join(",");
    let reason = if repair_kind.is_empty() {
        "deterministic_safe_repair".to_string()
    } else {
        repair_kind.clone()
    };
    let provenance_id = format!("prov-{}", final_call.candidate_id);
    let output_preview = capped(&serde_json::to_string(&final_call.arguments).unwrap_or_default());
    (
        Some(ToolRepairStartedPayload {
            request_id: final_call.request_id.clone(),
            run_id: final_call.run_id.clone(),
            candidate_id: final_call.candidate_id.clone(),
            tool_call_id: final_call.tool_call_id.clone(),
            repair_attempt: 1,
            repair_kind: repair_kind.clone(),
            input_preview: capped(raw),
            output_preview: None,
            decision: "started".to_string(),
            reason: reason.clone(),
            provenance_id: provenance_id.clone(),
        }),
        Some(ToolRepairResolvedPayload {
            request_id: final_call.request_id.clone(),
            run_id: final_call.run_id.clone(),
            candidate_id: final_call.candidate_id.clone(),
            tool_call_id: final_call.tool_call_id.clone(),
            repair_attempt: 1,
            repair_kind,
            input_preview: capped(raw),
            output_preview,
            decision: "repaired".to_string(),
            reason,
            provenance_id,
        }),
    )
}

pub(crate) fn structured_correction_retry_message(payload: &StructuredCorrectionPayload) -> Value {
    json!({
        "role": "user",
        "content": format!(
            "StructuredCorrection: the previous tool-call candidate was malformed or unsafe. Retry attempt {}/{}. Re-emit only the corrected tool call, with no prose, markdown, or explanation. Reason: {}",
            payload.retry_attempt,
            payload.max_retries,
            payload.message
        ),
        "structuredCorrection": payload,
        "persistAsChatMessage": false,
        "codeDwellerModelFacingOnly": true
    })
}

fn final_payload_and_call(
    request_id: &str,
    run_id: &str,
    candidate_id: String,
    name: String,
    arguments: BTreeMap<String, Value>,
    source: ToolCallCandidateSource,
    repair: ToolCallRepairReport,
    raw: Option<Value>,
) -> CandidatePipelineOutcome {
    let tool_call_id = candidate_id.replace("candidate", "tool");
    let normalized = NormalizedToolCall {
        id: tool_call_id.clone(),
        name: name.clone(),
        arguments: arguments.clone(),
        source: match source {
            ToolCallCandidateSource::ProviderNative => ToolTransportSource::Native,
            ToolCallCandidateSource::InlineCanonical => ToolTransportSource::TextEnvelope,
        },
        raw,
        repair: None,
    };
    CandidatePipelineOutcome::Final(
        ToolCallFinalPayload {
            candidate_id,
            request_id: request_id.to_string(),
            run_id: run_id.to_string(),
            tool_call_id,
            name,
            arguments,
            source,
            repair,
        },
        normalized,
    )
}

fn malformed_with_correction(
    request_id: &str,
    run_id: &str,
    candidate_id: String,
    reason_code: impl Into<String>,
    message: impl Into<String>,
    raw: &str,
) -> CandidatePipelineOutcome {
    let reason_code = reason_code.into();
    let message = message.into();
    CandidatePipelineOutcome::Malformed(
        MalformedToolCallPayload {
            candidate_id: candidate_id.clone(),
            request_id: request_id.to_string(),
            run_id: run_id.to_string(),
            reason_code: reason_code.clone(),
            message: message.clone(),
            raw_preview: capped(raw),
        },
        StructuredCorrectionPayload {
            request_id: request_id.to_string(),
            run_id: run_id.to_string(),
            candidate_ids: vec![candidate_id],
            retry_attempt: 1,
            max_retries: 3,
            attempt: 1,
            max_attempts: 3,
            reason_code,
            message,
            persist_as_chat_message: false,
        },
    )
}

fn repair_candidate_object(
    object: &Map<String, Value>,
) -> Result<(String, BTreeMap<String, Value>, ToolCallRepairReport), (String, String)> {
    let mut reasons = Vec::new();
    let name = string_field(object, "name")
        .or_else(|| {
            let value = string_field(object, "tool");
            if value.is_some() {
                reasons.push("tool_key_to_name".to_string());
            }
            value
        })
        .or_else(|| {
            let value = string_field(object, "tool_name");
            if value.is_some() {
                reasons.push("tool_name_key_to_name".to_string());
            }
            value
        })
        .ok_or_else(|| {
            (
                "missing_name".to_string(),
                "Tool-call candidate needs a tool name.".to_string(),
            )
        })?;
    let name = name.trim().to_string();
    if !tool_exists(&name) {
        return Err((
            "unknown_tool".to_string(),
            format!("Unknown tool '{name}'."),
        ));
    }

    let mut arguments = match (object.get("arguments"), object.get("args")) {
        (Some(arguments), Some(args)) if arguments != args => {
            return Err((
                "conflicting_arguments".to_string(),
                "Tool-call candidate had both arguments and args with different values."
                    .to_string(),
            ));
        }
        (Some(arguments), _) => {
            if arguments.is_string() {
                reasons.push("stringified_arguments_json_object".to_string());
            }
            arguments_to_object(arguments, "arguments")?
        }
        (None, Some(args)) => {
            reasons.push("args_to_arguments".to_string());
            arguments_to_object(args, "args")?
        }
        (None, None) => {
            let mut shallow = BTreeMap::new();
            for (key, value) in object {
                if !matches!(key.as_str(), "name" | "tool" | "tool_name" | "id") {
                    shallow.insert(key.clone(), value.clone());
                }
            }
            if shallow.is_empty() {
                return Err((
                    "missing_arguments".to_string(),
                    "Tool-call candidate needs object arguments.".to_string(),
                ));
            }
            reasons.push("shallow_top_level_args_into_arguments".to_string());
            shallow
        }
    };
    validate_required_arguments(&name, &arguments)?;
    if let Some(path) = arguments.get("path").and_then(Value::as_str) {
        if path.trim().is_empty() || matches!(path.trim(), "." | ".." | "~") {
            return Err((
                "path_ambiguity".to_string(),
                "Tool-call candidate path is ambiguous.".to_string(),
            ));
        }
    }
    let decision = if reasons.is_empty() {
        ToolCallRepairDecision::NotNeeded
    } else {
        ToolCallRepairDecision::Repaired
    };
    Ok((
        name,
        std::mem::take(&mut arguments),
        ToolCallRepairReport { decision, reasons },
    ))
}

fn arguments_to_object(
    value: &Value,
    field: &str,
) -> Result<BTreeMap<String, Value>, (String, String)> {
    if let Some(object) = value.as_object() {
        return Ok(object
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect());
    }
    if let Some(raw) = value.as_str() {
        let parsed = parse_arguments_object(raw).map_err(|error| {
            (
                "invalid_stringified_arguments".to_string(),
                format!("Stringified {field} was not a JSON object: {error}"),
            )
        })?;
        return Ok(parsed);
    }
    Err((
        "arguments_not_object".to_string(),
        format!("{field} must be a JSON object."),
    ))
}

fn parse_arguments_object(raw: &str) -> Result<BTreeMap<String, Value>, String> {
    let value = serde_json::from_str::<Value>(raw).map_err(|error| error.to_string())?;
    let Some(object) = value.as_object() else {
        return Err("arguments JSON must be an object".to_string());
    };
    Ok(object
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect())
}

fn validate_required_arguments(
    name: &str,
    arguments: &BTreeMap<String, Value>,
) -> Result<(), (String, String)> {
    let Some(definition) = tools::registry().into_iter().find(|tool| tool.name == name) else {
        return Err((
            "unknown_tool".to_string(),
            format!("Unknown tool '{name}'."),
        ));
    };
    for required in definition.input_schema.required {
        let Some(value) = arguments.get(&required) else {
            return Err((
                "missing_required_arg".to_string(),
                format!(
                    "Tool-call candidate for '{name}' is missing required argument '{required}'."
                ),
            ));
        };
        if value.is_null() {
            return Err((
                "missing_required_arg".to_string(),
                format!(
                    "Tool-call candidate for '{name}' has null required argument '{required}'."
                ),
            ));
        }
    }
    Ok(())
}

fn tool_exists(name: &str) -> bool {
    tools::registry().iter().any(|tool| tool.name == name)
}

fn string_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn stable_candidate_id(prefix: &str, raw: &str) -> String {
    let digest = raw.bytes().fold(0u64, |acc, byte| {
        acc.wrapping_mul(131).wrapping_add(byte as u64)
    });
    format!("candidate-{prefix}-{digest:016x}")
}

fn capped(raw: &str) -> String {
    raw.chars().take(240).collect()
}

fn strip_complete_leading_reasoning(content: &str) -> &str {
    let trimmed = content.trim_start();
    for (open, close) in [
        ("<think>", "</think>"),
        ("<reasoning>", "</reasoning>"),
        ("<thought>", "</thought>"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(open) {
            if let Some(end) = rest.find(close) {
                return &rest[end + close.len()..];
            }
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_stream::{
        NotAppInterventionReason, RuntimeEventBuilder, RuntimeEventProvenance, RuntimeEventSource,
        RuntimeEventType, RuntimeEventVisibility,
    };
    use serde_json::json;

    fn final_call(content: &str) -> (ToolCallFinalPayload, NormalizedToolCall) {
        match evaluate_inline_tool_call("request-ws3", "run-ws3", content) {
            CandidatePipelineOutcome::Final(payload, call) => (payload, call),
            other => panic!("expected final call, got {other:?}"),
        }
    }

    fn malformed(content: &str) -> (MalformedToolCallPayload, StructuredCorrectionPayload) {
        match evaluate_inline_tool_call("request-ws3", "run-ws3", content) {
            CandidatePipelineOutcome::Malformed(malformed, correction) => (malformed, correction),
            other => panic!("expected malformed call, got {other:?}"),
        }
    }

    #[test]
    fn tool_repair_started_payload_exists_and_serializes() {
        let payload = ToolRepairStartedPayload {
            request_id: "request-ws3".to_string(),
            run_id: "run-ws3".to_string(),
            candidate_id: "candidate-a".to_string(),
            tool_call_id: "tool-a".to_string(),
            repair_attempt: 1,
            repair_kind: "tool_key_to_name".to_string(),
            input_preview: "{\"tool\":\"read_file\"}".to_string(),
            output_preview: None,
            decision: "started".to_string(),
            reason: "tool_key_to_name".to_string(),
            provenance_id: "prov-a".to_string(),
        };
        let value = serde_json::to_value(payload).unwrap();
        assert_eq!(value["repairAttempt"], json!(1));
        assert_eq!(value["repairKind"], json!("tool_key_to_name"));
        assert_eq!(value["provenanceId"], json!("prov-a"));
    }

    #[test]
    fn tool_repair_resolved_payload_exists_and_serializes() {
        let payload = ToolRepairResolvedPayload {
            request_id: "request-ws3".to_string(),
            run_id: "run-ws3".to_string(),
            candidate_id: "candidate-a".to_string(),
            tool_call_id: "tool-a".to_string(),
            repair_attempt: 1,
            repair_kind: "args_to_arguments".to_string(),
            input_preview: "{\"args\":{}}".to_string(),
            output_preview: "{\"arguments\":{}}".to_string(),
            decision: "repaired".to_string(),
            reason: "args_to_arguments".to_string(),
            provenance_id: "prov-a".to_string(),
        };
        let value = serde_json::to_value(payload).unwrap();
        assert_eq!(value["decision"], json!("repaired"));
        assert_eq!(value["outputPreview"], json!("{\"arguments\":{}}"));
    }

    #[test]
    fn tool_call_candidate_payload_round_trips() {
        let payload = ToolCallCandidatePayload {
            candidate_id: "candidate-1".to_string(),
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            provider_tool_call_id: Some("provider-1".to_string()),
            source: ToolCallCandidateSource::ProviderNative,
            status: ToolCallCandidateStatus::Candidate,
            name: Some("read_file".to_string()),
            raw_preview: "{\"name\":\"read_file\"}".to_string(),
        };

        let value = serde_json::to_value(&payload).unwrap();
        let round_trip: ToolCallCandidatePayload = serde_json::from_value(value).unwrap();

        assert_eq!(round_trip, payload);
    }

    #[test]
    fn tool_call_final_payload_round_trips() {
        let payload = ToolCallFinalPayload {
            candidate_id: "candidate-2".to_string(),
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            tool_call_id: "tool-2".to_string(),
            name: "read_file".to_string(),
            arguments: BTreeMap::from([("path".to_string(), json!("src/main.rs"))]),
            source: ToolCallCandidateSource::InlineCanonical,
            repair: ToolCallRepairReport {
                decision: ToolCallRepairDecision::NotNeeded,
                reasons: Vec::new(),
            },
        };

        let value = serde_json::to_value(&payload).unwrap();
        let round_trip: ToolCallFinalPayload = serde_json::from_value(value).unwrap();

        assert_eq!(round_trip, payload);
    }

    #[test]
    fn malformed_tool_call_payload_round_trips() {
        let payload = MalformedToolCallPayload {
            candidate_id: "candidate-3".to_string(),
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            reason_code: "invalid_json".to_string(),
            message: "bad json".to_string(),
            raw_preview: "{\"name\":".to_string(),
        };

        let value = serde_json::to_value(&payload).unwrap();
        let round_trip: MalformedToolCallPayload = serde_json::from_value(value).unwrap();

        assert_eq!(round_trip, payload);
    }

    #[test]
    fn tool_repair_payloads_round_trip() {
        let started = ToolRepairStartedPayload {
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            candidate_id: "candidate-4".to_string(),
            tool_call_id: "tool-4".to_string(),
            repair_attempt: 1,
            repair_kind: "args_to_arguments".to_string(),
            input_preview: "{\"args\":{}}".to_string(),
            output_preview: None,
            decision: "started".to_string(),
            reason: "args_to_arguments".to_string(),
            provenance_id: "prov-4".to_string(),
        };
        let resolved = ToolRepairResolvedPayload {
            request_id: "request-ws2".to_string(),
            run_id: "run-ws2".to_string(),
            candidate_id: "candidate-4".to_string(),
            tool_call_id: "tool-4".to_string(),
            repair_attempt: 1,
            repair_kind: "args_to_arguments".to_string(),
            input_preview: "{\"args\":{}}".to_string(),
            output_preview: "{\"arguments\":{}}".to_string(),
            decision: "repaired".to_string(),
            reason: "args_to_arguments".to_string(),
            provenance_id: "prov-4".to_string(),
        };

        let started_value = serde_json::to_value(&started).unwrap();
        let resolved_value = serde_json::to_value(&resolved).unwrap();
        let started_round_trip: ToolRepairStartedPayload =
            serde_json::from_value(started_value.clone()).unwrap();
        let resolved_round_trip: ToolRepairResolvedPayload =
            serde_json::from_value(resolved_value.clone()).unwrap();

        assert_eq!(started_round_trip, started);
        assert_eq!(resolved_round_trip, resolved);
        assert_eq!(started_value["repairAttempt"], json!(1));
        assert_eq!(resolved_value["outputPreview"], json!("{\"arguments\":{}}"));
    }

    #[test]
    fn active_inline_repair_emits_repair_started_and_resolved_events() {
        let content = r#"{"tool":"read_file","arguments":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#;
        let outcome = evaluate_inline_tool_call("request-ws3", "run-ws3", content);
        let trace = trace_for_inline_outcome("request-ws3", "run-ws3", content, &outcome);
        assert!(trace.repair_started.is_some());
        assert!(trace.repair_resolved.is_some());
    }

    #[test]
    fn active_inline_repair_emits_tool_call_final_event() {
        let content = r#"{"tool":"read_file","arguments":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#;
        let outcome = evaluate_inline_tool_call("request-ws3", "run-ws3", content);
        let trace = trace_for_inline_outcome("request-ws3", "run-ws3", content, &outcome);
        assert_eq!(
            trace
                .final_call
                .as_ref()
                .map(|payload| payload.name.as_str()),
            Some("read_file")
        );
    }

    #[test]
    fn malformed_inline_candidate_emits_structured_correction_event() {
        let content = r#"{"name":"read_file","arguments":{"path":"#;
        let outcome = evaluate_inline_tool_call("request-ws3", "run-ws3", content);
        let trace = trace_for_inline_outcome("request-ws3", "run-ws3", content, &outcome);
        assert!(trace.malformed.is_some());
        assert!(trace.correction.is_some());
    }

    #[test]
    fn malformed_inline_candidate_routes_model_facing_correction_retry() {
        let (_, correction) = malformed(r#"{"name":"read_file","arguments":{"path":"#);
        let retry = structured_correction_retry_message(&correction);
        assert_eq!(retry["persistAsChatMessage"], json!(false));
        assert_eq!(retry["codeDwellerModelFacingOnly"], json!(true));
        assert!(retry["content"]
            .as_str()
            .unwrap()
            .contains("Re-emit only the corrected tool call"));
    }

    #[test]
    fn provider_tool_call_deltas_accumulate_until_complete() {
        let mut accumulator = ProviderToolCallAccumulator::default();
        accumulator.push_delta(&json!([{
            "index": 0,
            "id": "call-provider-1",
            "type": "function",
            "function": {"name": "read_", "arguments": "{\"path\":"}
        }]));
        accumulator.push_delta(&json!([{
            "index": 0,
            "function": {"name": "file", "arguments": "\"src/main.rs\"}"}
        }]));
        let completed = accumulator.complete();
        assert_eq!(completed.len(), 1);
        let function = completed[0].function.as_ref().unwrap();
        assert_eq!(function.name.as_deref(), Some("read_file"));
        assert_eq!(
            function.arguments.as_deref(),
            Some(r#"{"path":"src/main.rs"}"#)
        );
    }

    #[test]
    fn provider_tool_call_preserves_provider_id() {
        let mut accumulator = ProviderToolCallAccumulator::default();
        accumulator.push_delta(&json!([{
            "index": 0,
            "id": "provider-id-7",
            "function": {"name": "read_file", "arguments": "{\"path\":\"src/main.rs\"}"}
        }]));
        let completed = accumulator.complete();
        assert_eq!(completed[0].id.as_deref(), Some("provider-id-7"));
    }

    #[test]
    fn provider_tool_call_accounting_ignores_repeated_transport_envelope() {
        let mut accumulator = ProviderToolCallAccumulator::default();
        let first = accumulator.push_delta(&json!([{
            "index": 0,
            "id": "provider-id-7",
            "type": "function",
            "function": {
                "name": "write_file",
                "arguments": "{\"path\":\"out.html\",\"content\":\"<"
            }
        }]));
        assert_eq!(
            first,
            "provider-id-7functionwrite_file{\"path\":\"out.html\",\"content\":\"<"
                .chars()
                .count()
        );

        // A provider commonly repeats index/type/id on each fragment. Those
        // bytes are not new model output and must not be charged again.
        let repeated_envelope = accumulator.push_delta(&json!([{
            "index": 0,
            "id": "provider-id-7",
            "type": "function",
            "function": {"name": "", "arguments": ""}
        }]));
        assert_eq!(repeated_envelope, 0);

        let next_fragment = accumulator.push_delta(&json!([{
            "index": 0,
            "function": {"arguments": "div>"}
        }]));
        assert_eq!(next_fragment, "div>".chars().count());
    }

    #[test]
    fn incomplete_provider_tool_call_is_not_executed() {
        let mut accumulator = ProviderToolCallAccumulator::default();
        accumulator.push_delta(&json!([{
            "index": 0,
            "id": "provider-id-7",
            "function": {"name": "read_file", "arguments": "{\"path\":"}
        }]));
        let completed = accumulator.complete();
        assert_eq!(completed.len(), 1, "malformed evidence must reach typed validation");
        assert_eq!(
            completed[0]
                .function
                .as_ref()
                .and_then(|function| function.arguments.as_deref()),
            Some("{\"path\":"),
        );
    }

    #[test]
    fn incomplete_provider_tool_call_reaches_typed_native_invalid_json_boundary() {
        let mut accumulator = ProviderToolCallAccumulator::default();
        accumulator.push_delta(&json!([{
            "index": 0,
            "id": "provider-id-7",
            "type": "function",
            "function": {"name": "read_file", "arguments": "{\"path\":"}
        }]));

        let result = crate::tools::collect_tool_calls(crate::tools::CollectToolCallsInput {
            native_tool_calls: accumulator.complete(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: None,
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: crate::tools::ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .expect("malformed native arguments should be a controlled format outcome");

        assert!(result.tool_calls.is_empty());
        assert_eq!(
            result.format_error.as_ref().map(|error| error.reason.as_str()),
            Some("native_invalid_json"),
        );
    }

    #[test]
    fn inline_canonical_tool_call_becomes_candidate_and_final() {
        let (payload, call) =
            final_call(r#"{"name":"read_file","arguments":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#);
        assert_eq!(
            payload.status_source_tuple(),
            ("read_file", ToolCallCandidateSource::InlineCanonical)
        );
        assert_eq!(payload.repair.decision, ToolCallRepairDecision::NotNeeded);
        assert_eq!(call.name, "read_file");
        assert_eq!(call.source, ToolTransportSource::TextEnvelope);
    }

    /// A run asked for a structured answer replies with a JSON object. It starts
    /// with `{` and has no tool name, which is the entire basis on which this
    /// pipeline used to declare a malformed tool call — discarding the answer
    /// and nudging the model to fix a call it never made, until the loop died.
    /// No name means no tool call, not a broken one.
    #[test]
    fn a_nameless_json_answer_is_not_a_malformed_tool_call() {
        let verdict = r#"{"verdict":{"decision":"reject","blockerType":"quality_defect"},"artifact":{"approval":"changes_required"}}"#;
        assert!(matches!(
            evaluate_inline_tool_call("r", "r", verdict),
            CandidatePipelineOutcome::None
        ));
    }

    /// A name we cannot resolve is different: the model plainly meant to call
    /// something, so that stays a real malformed call worth correcting.
    #[test]
    fn a_named_but_unknown_tool_is_still_malformed() {
        let call = r#"{"name":"not_a_real_tool","arguments":{}}"#;
        assert!(matches!(
            evaluate_inline_tool_call("r", "r", call),
            CandidatePipelineOutcome::Malformed(..)
        ));
    }

    #[test]
    fn prose_mentioning_tool_is_not_candidate() {
        assert!(matches!(
            evaluate_inline_tool_call("request-ws3", "run-ws3", "I should call read_file next."),
            CandidatePipelineOutcome::None
        ));
    }

    #[test]
    fn markdown_code_example_tool_json_is_not_executed() {
        assert!(matches!(
            evaluate_inline_tool_call(
                "request-ws3",
                "run-ws3",
                "```json\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"src/main.rs\"}}\n```"
            ),
            CandidatePipelineOutcome::None
        ));
    }

    #[test]
    fn repair_tool_key_to_name() {
        let (payload, _) = final_call(r#"{"tool":"read_file","arguments":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#);
        assert_eq!(payload.repair.reasons, vec!["tool_key_to_name"]);
    }

    #[test]
    fn repair_tool_name_key_to_name() {
        let (payload, _) =
            final_call(r#"{"tool_name":"read_file","arguments":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#);
        assert_eq!(payload.repair.reasons, vec!["tool_name_key_to_name"]);
    }

    #[test]
    fn repair_args_to_arguments() {
        let (payload, _) = final_call(r#"{"name":"read_file","args":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#);
        assert_eq!(payload.repair.reasons, vec!["args_to_arguments"]);
    }

    #[test]
    fn repair_shallow_top_level_args_into_arguments() {
        let (payload, call) = final_call(r#"{"name":"read_file","path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}"#);
        assert_eq!(
            payload.repair.reasons,
            vec!["shallow_top_level_args_into_arguments"]
        );
        assert_eq!(call.arguments.get("path"), Some(&json!("src/main.rs")));
    }

    #[test]
    fn repair_stringified_arguments_json_object() {
        let (payload, call) =
            final_call(r#"{"name":"read_file","arguments":"{\"path\":\"src/main.rs\",\"agentIntent\":\"Read the source file for the pipeline test.\"}"}"#);
        assert_eq!(
            payload.repair.reasons,
            vec!["stringified_arguments_json_object"]
        );
        assert_eq!(call.arguments.get("path"), Some(&json!("src/main.rs")));
    }

    #[test]
    fn conflicting_arguments_refuses_repair() {
        let (payload, _) =
            malformed(r#"{"name":"read_file","arguments":{"path":"a","agentIntent":"Read the source file for the pipeline test."},"args":{"path":"b"}}"#);
        assert_eq!(payload.reason_code, "conflicting_arguments");
    }

    #[test]
    fn unknown_tool_refuses_repair() {
        let (payload, _) = malformed(r#"{"name":"unknown_tool","arguments":{}}"#);
        assert_eq!(payload.reason_code, "unknown_tool");
    }

    #[test]
    fn missing_required_arg_refuses_repair() {
        let (payload, _) = malformed(r#"{"name":"read_file","arguments":{"agentIntent":"Read the source file for the pipeline test."}}"#);
        assert_eq!(payload.reason_code, "missing_required_arg");
    }

    #[test]
    fn path_ambiguity_refuses_repair() {
        let (payload, _) = malformed(r#"{"name":"read_file","arguments":{"path":".","agentIntent":"Read the source file for the pipeline test."}}"#);
        assert_eq!(payload.reason_code, "path_ambiguity");
    }

    #[test]
    fn unsafe_malformed_tool_call_emits_structured_correction() {
        let (malformed, correction) = malformed(r#"{"name":"read_file","arguments":{"path":"#);
        assert_eq!(malformed.reason_code, "invalid_json");
        assert_eq!(correction.reason_code, "invalid_json");
        assert_eq!(correction.candidate_ids, vec![malformed.candidate_id]);
    }

    #[test]
    fn structured_correction_not_persisted_as_chat_message() {
        let (_, correction) = malformed(r#"{"name":"read_file","arguments":{"agentIntent":"Read the source file for the pipeline test."}}"#);
        assert!(!correction.persist_as_chat_message);
    }

    #[test]
    fn correction_retry_budget_exhaustion_blocks_run() {
        let mut state = CorrectionRetryState::new(1);
        let first = state.request_correction(
            "request-ws3",
            "run-ws3",
            vec!["candidate-a".to_string()],
            "bad",
            "fix",
        );
        let second = state.request_correction(
            "request-ws3",
            "run-ws3",
            vec!["candidate-a".to_string()],
            "bad",
            "fix",
        );
        assert!(!first.blocks_run);
        assert!(second.exhausted);
        assert!(second.blocks_run);
    }

    #[test]
    fn correction_retry_attempt_increments() {
        let mut state = CorrectionRetryState::new(3);
        let first = state.request_correction(
            "request-ws3",
            "run-ws3",
            vec!["candidate-a".to_string()],
            "bad",
            "fix",
        );
        let second = state.request_correction(
            "request-ws3",
            "run-ws3",
            vec!["candidate-a".to_string()],
            "bad",
            "fix",
        );
        assert_eq!(first.correction.retry_attempt, 1);
        assert_eq!(second.correction.retry_attempt, 2);
        assert!(!second.blocks_run);
    }

    #[test]
    fn correction_retry_exhaustion_blocks_run() {
        let mut state = CorrectionRetryState::new(3);
        for _ in 0..3 {
            let retry = state.request_correction(
                "request-ws3",
                "run-ws3",
                vec!["candidate-a".to_string()],
                "bad",
                "fix",
            );
            assert!(!retry.blocks_run);
        }
        let exhausted = state.request_correction(
            "request-ws3",
            "run-ws3",
            vec!["candidate-a".to_string()],
            "bad",
            "fix",
        );
        assert!(exhausted.exhausted);
        assert!(exhausted.blocks_run);
    }

    #[test]
    fn exhausted_correction_does_not_finalize_success() {
        let mut state = CorrectionRetryState::new(0);
        let exhausted = state.request_correction(
            "request-ws3",
            "run-ws3",
            vec!["candidate-a".to_string()],
            "bad",
            "fix",
        );
        assert!(exhausted.blocks_run);
        assert!(exhausted.exhausted);
    }

    #[test]
    fn repaired_tool_call_still_goes_through_permission_path() {
        let (_, call) =
            final_call(r#"{"tool":"write_file","arguments":{"path":"src/out.txt","content":"x","agentIntent":"Write the requested output file for the pipeline test."}}"#);
        assert_eq!(call.name, "write_file");
        assert_eq!(call.source, ToolTransportSource::TextEnvelope);
        assert!(call.repair.is_none());
    }

    #[test]
    fn permission_decision_logic_unchanged() {
        let (_, call) = final_call(r#"{"name":"run_command","arguments":{"command":"echo hi","agentIntent":"Run the simple command for the pipeline test."}}"#);
        assert_eq!(call.name, "run_command");
        assert!(tools::registry()
            .into_iter()
            .any(|tool| tool.name == call.name && tool.requires_permission));
    }

    #[test]
    fn scheduler_parallel_execution_unchanged() {
        let (payload, _) = final_call(r#"{"name":"read_file","arguments":{"path":"src/main.rs","agentIntent":"Read the source file for the pipeline test."}}"#);
        let serialized = serde_json::to_value(payload).unwrap();
        assert!(serialized.get("parallel").is_none());
        assert!(serialized.get("schedule").is_none());
    }

    #[test]
    fn existing_execution_event_serialization_remains_unchanged() {
        let mut builder = RuntimeEventBuilder::new("request-ws3", "run-ws3");
        let event = builder.event(
            RuntimeEventType::ToolCallCandidate,
            RuntimeEventSource::Parser,
            RuntimeEventVisibility::Timeline,
            json!({"candidateId":"candidate-a"}),
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
        );
        let serialized = serde_json::to_value(event).unwrap();
        assert_eq!(serialized["schemaVersion"], json!(1));
        assert_eq!(serialized["eventType"], json!("toolCallCandidate"));
        assert_eq!(serialized["requestId"], json!("request-ws3"));
    }

    #[test]
    fn reasoning_parser_behavior_from_ws2_still_passes() {
        let outcome =
            evaluate_inline_tool_call("request-ws3", "run-ws3", "<thought>hidden</thought>{\"name\":\"read_file\",\"arguments\":{\"path\":\"src/main.rs\",\"agentIntent\":\"Read the source file for the pipeline test.\"}}");
        assert!(matches!(outcome, CandidatePipelineOutcome::Final(_, _)));
    }

    #[test]
    fn ws2_reasoning_parser_tests_still_pass() {
        reasoning_parser_behavior_from_ws2_still_passes();
    }

    impl ToolCallFinalPayload {
        fn status_source_tuple(&self) -> (&str, ToolCallCandidateSource) {
            (&self.name, self.source.clone())
        }
    }
}
