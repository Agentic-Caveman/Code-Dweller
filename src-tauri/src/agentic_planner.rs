//! Agentic planner transaction (Electron parity: `inferenceIpc.ts` agentic
//! branch + `agenticPlanParser.materializePlan`).
//!
//! For a task-worthy Agentic Caveman message the frontend calls
//! `agentic_plan_request`. This module:
//!   1. runs a CAVEMAN planning inference (tools OFF, never token-streamed to
//!      chat) with the Agentic Planning Skill read from disk,
//!   2. extracts the first JSON object containing a `phases` key from the
//!      (possibly noisy) model output,
//!   3. normalizes Electron-skill field shapes into the Tauri `PlanEnvelope`
//!      wire shape (string criteria → `{ summary }`, `deliverables` string
//!      arrays → `expectedDeliverables`, legacy dependsOn strings → arrays),
//!   4. hands the envelope to the existing validated intake
//!      (`task_board::intake_agentic_plan`),
//!   5. stamps the chat host message id onto the created records so worker
//!      tool events correlate to the originating bubble, and
//!   6. wakes the task executor so eligible first-phase subtasks spawn.
//!
//! Failure never synthesizes fake work: parse failures create a single
//! non-executable `needs_planning_review` item; validation failures go through
//! intake's own needs-review path; resolution failures create nothing.

use crate::agentic_types::PlanningRepairContext;
use crate::{
    agentic_plan::PlanEnvelope,
    autonomous::AutonomousState,
    boot,
    browser_controller::BrowserControllerState,
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    inference::{self, GenerateParams, InferenceToolConfig},
    paths::CodeDwellerPaths,
    sidecar::LlamaSidecarState,
    subscription::SubscriptionState,
    task_board::{
        create_planning_parse_failure_parent, emit_task_event, intake_agentic_plan,
        stamp_host_message_id, IntakeOutcome, TaskBoardState,
    },
    task_executor::{wake_from_app, QueueWakeTrigger, TaskExecutorState},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const PLANNER_MAX_TOKENS: u32 = 4096;
/// Generic JSON grammar shared by non-plan structured lanes. Plan generation
/// itself uses `agentic_plan_grammar`, whose task productions are derived from
/// the capability matrix and therefore cannot sample a missing/unsatisfiable
/// evidence declaration.
pub(crate) const AGENTIC_PLAN_JSON_GRAMMAR: &str = r#"root ::= object
object ::= "{" ws (member (ws "," ws member)*)? ws "}"
member ::= string ws ":" ws value
array ::= "[" ws (value (ws "," ws value)*)? ws "]"
value ::= object | array | string | number | "true" | "false" | "null"
string ::= "\"" chars "\""
chars ::= ([^"\\\x00-\x1f] | "\\" (["\\/bfnrt] | "u" hex hex hex hex))*
number ::= "-"? ("0" | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
hex ::= [0-9a-fA-F]
ws ::= [ \t\n\r]*"#;

const PLAN_EVIDENCE_KINDS: [crate::agentic_types::EvidenceKind; 5] = [
    crate::agentic_types::EvidenceKind::FileArtifact,
    crate::agentic_types::EvidenceKind::CommandOutput,
    crate::agentic_types::EvidenceKind::BrowserObservation,
    crate::agentic_types::EvidenceKind::WebCitation,
    crate::agentic_types::EvidenceKind::InlineAnalysis,
];

/// G3/G4 local structured-output grammar. Every task alternative is generated
/// from the canonical evidence+output resolver, so the grammar has no empty
/// evidence array, no task-level soul field, and no union/output combination
/// that lacks a qualifying worker. `phase_population` selects the smaller
/// `{ "tasks": [...] }` envelope used by dynamic phase authoring.
pub(crate) fn agentic_plan_grammar(phase_population: bool) -> String {
    agentic_plan_grammar_variant(phase_population, false)
}

pub(crate) fn agentic_plan_revision_grammar() -> String {
    agentic_plan_grammar_variant(false, true)
}

fn agentic_plan_grammar_variant(phase_population: bool, complete_envelope: bool) -> String {
    let mut alternatives = Vec::new();
    let mut task_rules = Vec::new();
    let mut evidence_rules = Vec::new();

    for output_kind in ["the_cave", "source_root_write", "none"] {
        for mask in 1_u8..(1_u8 << PLAN_EVIDENCE_KINDS.len()) {
            let kinds: Vec<crate::agentic_types::EvidenceKind> = PLAN_EVIDENCE_KINDS
                .iter()
                .enumerate()
                .filter_map(|(index, kind)| (mask & (1 << index) != 0).then_some(*kind))
                .collect();
            let Some(soul) =
                crate::soul_capability_matrix::soul_for_task_requirements(&kinds, output_kind)
            else {
                continue;
            };
            let rule_suffix = format!("{}-{mask:02x}", output_kind.replace('_', "-"));
            let task_rule = format!("task-{rule_suffix}");
            let evidence_rule = format!("evidence-{rule_suffix}");
            alternatives.push(task_rule.clone());
            task_rules.push(format!(
                "{task_rule} ::= \"{{\" ws \"\\\"id\\\"\" ws \":\" ws string ws \",\" ws \"\\\"description\\\"\" ws \":\" ws string ws \",\" ws \"\\\"title\\\"\" ws \":\" ws string ws \",\" ws \"\\\"completionCriteria\\\"\" ws \":\" ws string ws \",\" ws \"\\\"inputs\\\"\" ws \":\" ws inputs-{} ws \",\" ws \"\\\"output\\\"\" ws \":\" ws output-{} ws \",\" ws \"\\\"evidenceRequirements\\\"\" ws \":\" ws {evidence_rule} ws \"}}\"",
                soul.to_ascii_lowercase(),
                output_kind.replace('_', "-"),
            ));
            let entries = kinds
                .iter()
                .map(|kind| format!("evidence-{}", kind.as_str().replace('_', "-")))
                .collect::<Vec<_>>()
                .join(" ws \",\" ws ");
            evidence_rules.push(format!("{evidence_rule} ::= \"[\" ws {entries} ws \"]\""));
        }
    }

    let root = if phase_population {
        "root ::= task-envelope\ntask-envelope ::= \"{\" ws \"\\\"tasks\\\"\" ws \":\" ws task-array ws \"}\""
    } else if complete_envelope {
        "root ::= complete-plan-envelope\ncomplete-plan-envelope ::= \"{\" ws \"\\\"userRequest\\\"\" ws \":\" ws string ws \",\" ws \"\\\"intentSummary\\\"\" ws \":\" ws string ws \",\" ws \"\\\"parentCompletionCriteria\\\"\" ws \":\" ws string ws \",\" ws \"\\\"phases\\\"\" ws \":\" ws phase-array ws \",\" ws \"\\\"expectedDeliverables\\\"\" ws \":\" ws deliverable-array ws \",\" ws \"\\\"userFacingStartSummary\\\"\" ws \":\" ws string ws \"}\"\nphase-array ::= \"[\" ws (phase (ws \",\" ws phase)*)? ws \"]\"\nphase ::= \"{\" ws \"\\\"id\\\"\" ws \":\" ws string ws \",\" ws \"\\\"description\\\"\" ws \":\" ws string ws \",\" ws \"\\\"dependsOn\\\"\" ws \":\" ws string-array ws \",\" ws \"\\\"completionCriteria\\\"\" ws \":\" ws string ws \",\" ws \"\\\"tasks\\\"\" ws \":\" ws task-array ws \"}\""
    } else {
        "root ::= plan-envelope\nplan-envelope ::= \"{\" ws \"\\\"phases\\\"\" ws \":\" ws phase-array ws \"}\"\nphase-array ::= \"[\" ws (phase (ws \",\" ws phase)*)? ws \"]\"\nphase ::= \"{\" ws \"\\\"id\\\"\" ws \":\" ws string ws \",\" ws \"\\\"description\\\"\" ws \":\" ws string ws \",\" ws \"\\\"dependsOn\\\"\" ws \":\" ws string-array ws \",\" ws \"\\\"tasks\\\"\" ws \":\" ws task-array ws \"}\""
    };

    let soul_input_rules = crate::soul_capability_matrix::SOUL_CAPABILITY_MATRIX
        .iter()
        .filter(|soul| soul.id != "REVIEWER")
        .map(|soul| {
            let choices = soul
                .allowed_input_kinds
                .iter()
                .map(|kind| format!("input-{}", kind.replace('_', "-")))
                .collect::<Vec<_>>()
                .join(" | ");
            format!(
                "inputs-{} ::= \"[\" ws (({}) (ws \",\" ws ({}))*)? ws \"]\"",
                soul.id.to_ascii_lowercase(),
                choices,
                choices,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        r#"{root}
task-array ::= "[" ws (task (ws "," ws task)*)? ws "]"
task ::= {task_alternatives}
{task_rules}
{evidence_rules}
{soul_input_rules}
input-file-read ::= "{{" ws "\"kind\"" ws ":" ws "\"file_read\"" ws "," ws "\"path\"" ws ":" ws string ws "}}"
input-codebase-search ::= "{{" ws "\"kind\"" ws ":" ws "\"codebase_search\"" ws "," ws "\"query\"" ws ":" ws string ws "}}"
input-web-search ::= "{{" ws "\"kind\"" ws ":" ws "\"web_search\"" ws "," ws "\"query\"" ws ":" ws string ws "}}"
input-dependency ::= "{{" ws "\"kind\"" ws ":" ws "\"dependency\"" ws "," ws "\"fromPhase\"" ws ":" ws string ws "," ws "\"deliverable\"" ws ":" ws string ws "}}"
input-external-read ::= "{{" ws "\"kind\"" ws ":" ws "\"external_read\"" ws "," ws "\"path\"" ws ":" ws string ws "," ws "\"grantRequired\"" ws ":" ws "true" ws "}}"
output-the-cave ::= "{{" ws "\"kind\"" ws ":" ws "\"the_cave\"" ws "," ws "\"path\"" ws ":" ws string ws "," ws "\"deliverables\"" ws ":" ws string-array ws "}}"
output-source-root-write ::= "{{" ws "\"kind\"" ws ":" ws "\"source_root_write\"" ws "," ws "\"path\"" ws ":" ws string ws "}}"
output-none ::= "{{" ws "\"kind\"" ws ":" ws "\"none\"" ws "," ws "\"reason\"" ws ":" ws string ws "}}"
string-array ::= "[" ws string (ws "," ws string)* ws "]"
deliverable-array ::= "[" ws (deliverable (ws "," ws deliverable)*)? ws "]"
deliverable ::= "{{" ws "\"id\"" ws ":" ws string ws "," ws "\"kind\"" ws ":" ws string ws "," ws "\"path\"" ws ":" ws string ws "}}"
evidence-file-artifact ::= evidence-prefix "\"file_artifact\"" evidence-suffix
evidence-command-output ::= evidence-prefix "\"command_output\"" evidence-suffix
evidence-browser-observation ::= evidence-prefix "\"browser_observation\"" evidence-suffix
evidence-web-citation ::= evidence-prefix "\"web_citation\"" evidence-suffix
evidence-inline-analysis ::= evidence-prefix "\"inline_analysis\"" evidence-suffix
evidence-prefix ::= "{{" ws "\"id\"" ws ":" ws string ws "," ws "\"kind\"" ws ":" ws
evidence-suffix ::= ws "," ws "\"checks\"" ws ":" ws string ws "}}"
string ::= "\"" chars "\""
chars ::= ([^"\\\x00-\x1f] | "\\" (["\\/bfnrt] | "u" hex hex hex hex))*
hex ::= [0-9a-fA-F]
ws ::= [ \t\n\r]*"#,
        task_alternatives = alternatives.join(" | "),
        task_rules = task_rules.join("\n"),
        evidence_rules = evidence_rules.join("\n"),
    )
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgenticPlanRequest {
    pub user_request: String,
    #[serde(default)]
    pub display_user_request: Option<String>,
    #[serde(default)]
    pub host_message_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Repair lineage: the failed planning-review task this request repairs.
    #[serde(default)]
    pub repaired_from_task_id: Option<String>,
}

/// Intake-only request: the plan text was already produced by the normal
/// streamed turn and extracted from the plan delimiters on the frontend.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgenticPlanIntakeRequest {
    /// Raw text from between `%%PLAN_START%%` and `%%PLAN_END%%`.
    pub raw_response: String,
    pub user_request: String,
    #[serde(default)]
    pub host_message_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRequestChangesInput {
    pub revision_id: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRequestChangesResult {
    pub replaced: bool,
    pub revision: crate::task_board_store::WorkflowRevisionRecord,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgenticPlanOutcomeKind {
    Created,
    ReviewRequired,
    NeedsPlanningReview,
    Blocked,
    ParseFailed,
    InferenceFailed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgenticPlanResponse {
    pub outcome: AgenticPlanOutcomeKind,
    pub task_count: usize,
    pub phase_count: usize,
    /// Human-readable failure reason. Never contains raw task ids.
    pub reason: Option<String>,
    pub validation_codes: Vec<String>,
    pub repair_attempted: bool,
    pub repair_count: u32,
    pub repair_succeeded: bool,
    pub original_plan_checksum: Option<String>,
    pub repaired_plan_checksum: Option<String>,
    /// The `needs_planning_review` parent task id created/updated for a
    /// `ParseFailed` outcome, so callers can identify it by id rather than
    /// matching on description text.
    pub parent_task_id: Option<String>,
    pub workflow_id: Option<String>,
    pub revision_id: Option<String>,
}

impl AgenticPlanResponse {
    fn failure(outcome: AgenticPlanOutcomeKind, reason: String) -> Self {
        Self {
            outcome,
            task_count: 0,
            phase_count: 0,
            reason: Some(reason),
            validation_codes: Vec::new(),
            repair_attempted: false,
            repair_count: 0,
            repair_succeeded: false,
            original_plan_checksum: None,
            repaired_plan_checksum: None,
            parent_task_id: None,
            workflow_id: None,
            revision_id: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Planning prompt assembly
// ---------------------------------------------------------------------------

/// The Agentic Planning Skill is always read from disk at inference time —
/// never hardcoded here (Electron parity; the learning loop owns the file).
/// Resolved through the skills scanner so a promoted/edited copy in the user
/// dir always wins over a stale generated one.
pub(crate) fn read_planning_skill(paths: &CodeDwellerPaths) -> String {
    crate::skills::read_inner(paths, "agentic-planning-skill")
        .map(|skill| skill.content)
        .unwrap_or_default()
}

fn json_only_directive() -> String {
    [
        "AGENTIC PLANNING RESPONSE CONTRACT:",
        "Return exactly one JSON object and nothing else.",
        "The JSON object must have a top-level \"phases\" array.",
        "Do not use markdown fences. Do not explain. Do not call tools. Do not describe what you would do.",
        "Never include a \"soul\" or worker field on any task — a plan that assigns a worker is invalid. The backend derives each task's worker from its declared evidence kinds and output kind; the WORKER CAPABILITIES digest included below tells you what the workforce can serve.",
        "Every task must declare an \"evidenceRequirements\" array, and every entry must declare a \"kind\" from: file_artifact, command_output, browser_observation, web_citation, inline_analysis. Declare only kind combinations a single worker can serve per the capability digest; if a task would need kinds no single worker serves, split it into dependent tasks.",
        "Every task must author fields in this order: description (full executable meaning), title (specific concise card title, at most 72 characters), then completionCriteria. Never use Task, Implement Task, or New Task as a title.",
        "Do not create worker tasks whose only purpose is final completeness judgment, final verification, or deciding readiness for user review; CAVEMAN performs that review.",
        "Every task must declare its inputs as an \"inputs\" array (not \"sourceInputs\"). Each entry must have a \"kind\" field from: file_read, codebase_search, web_search, dependency, external_read.",
        "Complete input examples: { \"kind\": \"file_read\", \"path\": \"package.json\" }; { \"kind\": \"codebase_search\", \"query\": \"auth OR login OR token\" }; { \"kind\": \"web_search\", \"query\": \"current release notes\" }; { \"kind\": \"dependency\", \"fromPhase\": \"phase_1\", \"deliverable\": \"findings.md\" }; { \"kind\": \"external_read\", \"path\": \"E:\\\\outside-root\\\\context.txt\", \"grantRequired\": true }.",
        "Do not use { \"kind\": \"codebase_search\", \"keyword\": \"auth\" }; codebase_search requires query.",
        "Every task must declare its output as an \"output\" object with a \"kind\" field from: the_cave, source_root_write, none. Use \"the_cave\" for artifact/findings output. Do not use \"outputRoot\".",
        "Complete output examples: { \"kind\": \"the_cave\", \"path\": \"task-folder\", \"deliverables\": [\"artifact.md\"] }; { \"kind\": \"source_root_write\", \"path\": \"src/main.rs\" }; { \"kind\": \"none\", \"reason\": \"coordination only\" }.",
    ]
    .join("\n")
}

pub(crate) fn build_planner_messages(
    paths: &CodeDwellerPaths,
    user_request: &str,
    mode: Option<&str>,
) -> CommandResult<Vec<Value>> {
    let system = if mode == Some("code") {
        boot::code_dweller_prompt_for_paths(paths)?
    } else {
        boot::agentic_caveman_prompt_for_paths(paths)?
    };
    let skill = read_planning_skill(paths);
    // G1: the model assigning work knows what the workforce can actually do —
    // same matrix that scopes runtime grants.
    let digest = crate::soul_capability_matrix::worker_capability_digest();
    let user = [
        user_request.trim(),
        skill.trim(),
        digest.as_str(),
        &json_only_directive(),
    ]
    .iter()
    .filter(|part| !part.is_empty())
    .cloned()
    .collect::<Vec<_>>()
    .join("\n\n");
    Ok(vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": user }),
    ])
}

// ---------------------------------------------------------------------------
// JSON extraction — first balanced object containing `key` in noisy output.
// Port of Electron's string-aware balanced-brace scan.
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

// ---------------------------------------------------------------------------
// Normalization — accept the Electron-skill plan shape and produce a value the
// strict `PlanEnvelope` serde types deserialize.
// ---------------------------------------------------------------------------

fn criteria_to_object(value: Value) -> Value {
    match value {
        Value::String(summary) => json!({ "summary": summary }),
        Value::Object(map) => Value::Object(map),
        // The lightweight promotion skeleton emits criteria as a string array
        // (`["verifiable artifact or state"]`); the first entry becomes the
        // summary and the remainder are preserved as mustHave items.
        Value::Array(entries) => {
            let mut strings = entries.into_iter().filter_map(|entry| match entry {
                Value::String(text) if !text.trim().is_empty() => Some(text),
                _ => None,
            });
            let summary = strings.next().unwrap_or_default();
            let must_have: Vec<Value> = strings.map(Value::String).collect();
            json!({ "summary": summary, "mustHave": must_have })
        }
        _ => json!({ "summary": "" }),
    }
}

fn depends_on_to_array(value: Value) -> Value {
    match value {
        Value::Array(entries) => Value::Array(entries),
        Value::String(s) if s.trim().is_empty() => Value::Array(Vec::new()),
        Value::String(s) => Value::Array(vec![Value::String(s)]),
        Value::Null => Value::Array(Vec::new()),
        other => other,
    }
}

fn synthesize_task_identity(
    task: &mut serde_json::Map<String, Value>,
    phase_id: &str,
    index: usize,
) {
    if task
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
    {
        return;
    }
    task.insert(
        "id".to_string(),
        Value::String(format!("{phase_id}_task_{}", index + 1)),
    );
}

fn is_blank_placeholder(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(entries) => entries.iter().all(is_blank_placeholder),
        Value::Object(object) => object.values().all(is_blank_placeholder),
        _ => false,
    }
}

fn scrub_optional_array_entries(object: &mut Map<String, Value>, key: &str) {
    if let Some(Value::Array(entries)) = object.get_mut(key) {
        entries.retain(|entry| !is_blank_placeholder(entry));
    }
}

fn planner_finish_reason_is_truncated(finish_reason: Option<&str>) -> bool {
    finish_reason
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|reason| matches!(reason.as_str(), "length" | "max_tokens"))
}

/// Fill the strict `id`/`description` phase fields from the lightweight
/// promotion skeleton's `phase` number and `label` when they are absent. A
/// phase that already names `id`/`description` is left untouched.
fn synthesize_phase_identity(phase: &mut Map<String, Value>, index: usize) {
    let has_id = phase
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    if !has_id {
        let id = match phase.get("phase") {
            Some(Value::Number(number)) => format!("phase_{number}"),
            Some(Value::String(text)) if !text.trim().is_empty() => {
                format!("phase_{}", text.trim())
            }
            _ => format!("phase_{}", index + 1),
        };
        phase.insert("id".to_string(), Value::String(id));
    }
    let has_description = phase
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    if !has_description {
        if let Some(Value::String(label)) = phase.get("label").cloned() {
            if !label.trim().is_empty() {
                phase.insert("description".to_string(), Value::String(label));
            }
        }
    }
}

fn normalize_task(task: &mut Map<String, Value>) {
    scrub_optional_array_entries(task, "expectedDeliverables");
    scrub_optional_array_entries(task, "deliverables");
    scrub_optional_array_entries(task, "sourceInputs");
    scrub_optional_array_entries(task, "source_inputs");
    scrub_optional_array_entries(task, "dependencyInputs");
    scrub_optional_array_entries(task, "dependency_inputs");

    if let Some(criteria) = task.remove("completionCriteria") {
        task.insert(
            "completionCriteria".to_string(),
            criteria_to_object(criteria),
        );
    }

    // --- WS1: back-compat translation of old authored field names → canonical ---
    // If no canonical `inputs` present, translate old `sourceInputs` and
    // `dependencyInputs` into the canonical `inputs[]` shape.
    let has_inputs = task
        .get("inputs")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !has_inputs {
        let mut combined: Vec<Value> = Vec::new();
        // Old sourceInputs: [{kind:"path",named:X}, {kind:"search",scope:X}]
        let old_sources = task
            .remove("sourceInputs")
            .or_else(|| task.remove("source_inputs"));
        if let Some(Value::Array(sources)) = old_sources {
            for s in sources {
                let translated = match s.get("kind").and_then(Value::as_str) {
                    Some("path") => s
                        .get("named")
                        .and_then(Value::as_str)
                        .map(|p| json!({ "kind": "file_read", "path": p })),
                    Some("search") => s
                        .get("scope")
                        .and_then(Value::as_str)
                        .map(|q| json!({ "kind": "codebase_search", "query": q })),
                    _ => None,
                };
                if let Some(v) = translated {
                    combined.push(v);
                }
            }
        }
        // Old dependencyInputs: [{fromPhase:X, deliverable:Y}]
        let old_deps = task
            .remove("dependencyInputs")
            .or_else(|| task.remove("dependency_inputs"));
        if let Some(Value::Array(deps)) = old_deps {
            for d in deps {
                if let (Some(fp), Some(del)) = (
                    d.get("fromPhase").and_then(Value::as_str),
                    d.get("deliverable").and_then(Value::as_str),
                ) {
                    combined
                        .push(json!({ "kind": "dependency", "fromPhase": fp, "deliverable": del }));
                }
            }
        }
        if !combined.is_empty() {
            task.insert("inputs".to_string(), Value::Array(combined));
        }
    } else {
        // Inputs present in canonical form — discard stale legacy keys.
        task.remove("sourceInputs");
        task.remove("source_inputs");
        task.remove("dependencyInputs");
        task.remove("dependency_inputs");
    }

    // Translate old outputRoot → canonical output (if new output absent).
    let has_output = task.contains_key("output");
    if !has_output {
        let old_root = task
            .remove("outputRoot")
            .or_else(|| task.remove("output_root"));
        if let Some(root) = old_root {
            let named = root
                .get("named")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !named.is_empty() {
                task.insert(
                    "output".to_string(),
                    json!({ "kind": "the_cave", "path": named }),
                );
            }
        }
    } else {
        task.remove("outputRoot");
        task.remove("output_root");
    }

    // Electron skill emits `deliverables: ["name"]`; the envelope wants
    // `expectedDeliverables: [{ id, kind }]`. Only fill it when the planner did
    // not already provide expectedDeliverables.
    let has_expected = task
        .get("expectedDeliverables")
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty());
    if !has_expected {
        if let Some(Value::Array(names)) = task.remove("deliverables") {
            let expected: Vec<Value> = names
                .into_iter()
                .filter_map(|name| match name {
                    Value::String(id) if !id.trim().is_empty() => {
                        Some(json!({ "id": id.trim(), "kind": "inline_summary" }))
                    }
                    _ => None,
                })
                .collect();
            if !expected.is_empty() {
                task.insert("expectedDeliverables".to_string(), Value::Array(expected));
            }
        }
    } else {
        task.remove("deliverables");
    }
}

/// Normalize a raw plan object (Electron-skill shape tolerated) into a
/// `PlanEnvelope`-deserializable value, then deserialize it.
pub(crate) fn normalize_plan_value(
    mut plan: Value,
    user_request: &str,
) -> CommandResult<PlanEnvelope> {
    let object = plan
        .as_object_mut()
        .ok_or_else(|| CommandError::TaskBoardFailed("plan is not a JSON object".to_string()))?;
    if !object
        .get("userRequest")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
    {
        object.insert(
            "userRequest".to_string(),
            Value::String(user_request.to_string()),
        );
    }
    // The lightweight promotion skeleton names the plan with a top-level
    // `goal`; carry it into `intentSummary` when the planner did not supply one.
    if !object
        .get("intentSummary")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
    {
        if let Some(Value::String(goal)) = object.remove("goal") {
            if !goal.trim().is_empty() {
                object.insert("intentSummary".to_string(), Value::String(goal));
            }
        }
    }
    if let Some(parent_criteria) = object.remove("parentCompletionCriteria") {
        object.insert(
            "parentCompletionCriteria".to_string(),
            criteria_to_object(parent_criteria),
        );
    }
    scrub_optional_array_entries(object, "expectedDeliverables");
    scrub_optional_array_entries(object, "phases");
    if let Some(Value::Array(phases)) = object.get_mut("phases").map(Value::take) {
        let normalized: Vec<Value> = phases
            .into_iter()
            .filter(|phase| !is_blank_placeholder(phase))
            .enumerate()
            .map(|(index, mut phase)| {
                if let Some(phase_object) = phase.as_object_mut() {
                    scrub_optional_array_entries(phase_object, "tasks");
                    // The promotion skeleton identifies phases by a numeric
                    // `phase` + human `label` rather than the envelope's
                    // `id`/`description`. Synthesize the strict fields when the
                    // strict ones are absent so the lighter shape deserializes.
                    synthesize_phase_identity(phase_object, index);
                    if let Some(depends_on) = phase_object.remove("dependsOn") {
                        phase_object
                            .insert("dependsOn".to_string(), depends_on_to_array(depends_on));
                    }
                    if let Some(criteria) = phase_object.remove("completionCriteria") {
                        phase_object.insert(
                            "completionCriteria".to_string(),
                            criteria_to_object(criteria),
                        );
                    }
                    if let Some(Value::Array(tasks)) =
                        phase_object.get_mut("tasks").map(Value::take)
                    {
                        let phase_id = phase_object
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("phase")
                            .to_string();
                        let tasks: Vec<Value> = tasks
                            .into_iter()
                            .filter(|task| !is_blank_placeholder(task))
                            .enumerate()
                            .map(|(task_index, mut task)| {
                                if let Some(task_object) = task.as_object_mut() {
                                    synthesize_task_identity(task_object, &phase_id, task_index);
                                    normalize_task(task_object);
                                }
                                task
                            })
                            .collect();
                        phase_object.insert("tasks".to_string(), Value::Array(tasks));
                    }
                }
                phase
            })
            .collect();
        object.insert("phases".to_string(), Value::Array(normalized));
    }
    serde_json::from_value::<PlanEnvelope>(plan)
        .map_err(|error| CommandError::TaskBoardFailed(format!("plan deserialize failed: {error}")))
}

/// Normalize a `{ "tasks": [...] }` object (Electron-skill task shape
/// tolerated) into typed `TaskPlan`s. Used by dynamic phase population.
pub(crate) fn normalize_phase_tasks(
    tasks_object: Value,
) -> CommandResult<Vec<crate::agentic_plan::TaskPlan>> {
    let tasks = tasks_object
        .get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| {
            CommandError::TaskBoardFailed("\"tasks\" was present but is not an array".to_string())
        })?;
    let normalized: Vec<Value> = tasks
        .into_iter()
        .enumerate()
        .map(|(index, mut task)| {
            if let Some(task_object) = task.as_object_mut() {
                synthesize_task_identity(task_object, "phase", index);
                normalize_task(task_object);
            }
            task
        })
        .collect();
    serde_json::from_value::<Vec<crate::agentic_plan::TaskPlan>>(Value::Array(normalized)).map_err(
        |error| CommandError::TaskBoardFailed(format!("phase tasks deserialize failed: {error}")),
    )
}

// ---------------------------------------------------------------------------
// Plan repair loop (Electron `materializePlanWithRepair` parity)
// ---------------------------------------------------------------------------

pub(crate) const MAX_PLAN_REPAIR_ATTEMPTS: u32 = 3;

/// The targeted repair prompt: original plan JSON + numbered localized errors
/// (each with its fix), repair-only-the-failing-parts instruction, and a
/// JSON-only return contract.
pub(crate) fn build_repair_prompt(
    original_plan_json: &str,
    errors: &[crate::agentic_plan::ValidationError],
) -> String {
    let error_lines = errors
        .iter()
        .enumerate()
        .map(|(index, error)| {
            format!(
                "[{}] {}",
                index + 1,
                crate::agentic_plan::validation_error_message(error)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    [
        "Your execution plan has the following validation errors. Repair them and return the corrected plan.",
        "Do not change phases or tasks that are not involved in these errors.",
        "",
        "Original plan JSON:",
        original_plan_json,
        "",
        "Errors:",
        &error_lines,
        "",
        "Return only the corrected JSON. No explanation needed.",
    ]
    .join("\n")
}

/// Repair messages: original authoring soul prompt + one user turn (repair
/// prompt + planning skill + JSON contract). Deliberately NO session history —
/// the repair is a fresh, isolated transaction.
pub(crate) fn build_repair_messages(
    paths: &CodeDwellerPaths,
    original_plan_json: &str,
    errors: &[crate::agentic_plan::ValidationError],
    mode: Option<&str>,
) -> CommandResult<Vec<Value>> {
    let system = if mode == Some("code") {
        boot::code_dweller_prompt_for_paths(paths)?
    } else {
        boot::agentic_caveman_prompt_for_paths(paths)?
    };
    let skill = read_planning_skill(paths);
    let user = [
        build_repair_prompt(original_plan_json, errors),
        skill.trim().to_string(),
        json_only_directive(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    Ok(vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": user }),
    ])
}

#[derive(Debug)]
pub(crate) struct RepairOutcome {
    /// The valid envelope when `valid`, otherwise the original envelope (so the
    /// intake path can route it to needs-planning-review).
    pub envelope: PlanEnvelope,
    pub valid: bool,
    pub repair_attempted: bool,
    pub repair_count: u32,
    pub repair_succeeded: bool,
    pub final_errors: Vec<crate::agentic_plan::ValidationError>,
}

/// Validate, and on failure run up to `MAX_PLAN_REPAIR_ATTEMPTS` targeted
/// repair inferences using the same primary soul that authored the malformed
/// plan. `repair_infer` receives fully built repair messages (system + single
/// user turn) and returns the raw model output — injected so the loop is
/// unit-testable without a live model.
pub(crate) async fn repair_plan_loop<F, Fut>(
    paths: &CodeDwellerPaths,
    original: PlanEnvelope,
    original_plan_json: String,
    user_request: &str,
    mode: Option<&str>,
    mut repair_infer: F,
) -> RepairOutcome
where
    F: FnMut(Vec<Value>) -> Fut,
    Fut: std::future::Future<Output = CommandResult<String>>,
{
    let validation = crate::task_board::validate_and_preflight_with_paths(paths, &original);
    if validation.is_valid() {
        return RepairOutcome {
            envelope: original,
            valid: true,
            repair_attempted: false,
            repair_count: 0,
            repair_succeeded: false,
            final_errors: Vec::new(),
        };
    }

    let mut last_errors = validation.errors;
    let mut repair_count = 0u32;

    while repair_count < MAX_PLAN_REPAIR_ATTEMPTS {
        repair_count += 1;
        // The repair prompt always carries the ORIGINAL authored plan plus the
        // CURRENT error set (Electron parity).
        let messages = match build_repair_messages(paths, &original_plan_json, &last_errors, mode) {
            Ok(messages) => messages,
            Err(_) => continue,
        };
        let raw = match repair_infer(messages).await {
            Ok(raw) => raw,
            Err(_) => continue,
        };
        let Some(plan_value) = extract_json_object_with_key(&raw, "phases") else {
            continue;
        };
        let candidate = match normalize_plan_value(plan_value, user_request) {
            Ok(candidate) => candidate,
            Err(_) => continue,
        };
        let revalidation = crate::task_board::validate_and_preflight_with_paths(paths, &candidate);
        if revalidation.is_valid() {
            return RepairOutcome {
                envelope: candidate,
                valid: true,
                repair_attempted: true,
                repair_count,
                repair_succeeded: true,
                final_errors: Vec::new(),
            };
        }
        last_errors = revalidation.errors;
    }

    RepairOutcome {
        envelope: original,
        valid: false,
        repair_attempted: true,
        repair_count,
        repair_succeeded: false,
        final_errors: last_errors,
    }
}

// ---------------------------------------------------------------------------
// The planner transaction
// ---------------------------------------------------------------------------

fn surface_parse_failure(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    user_request: &str,
    reason: &str,
    raw: &str,
    request_id: Option<&str>,
) -> AgenticPlanResponse {
    // Honest run status: a planner turn that produced no executable plan is a
    // failed run, not a completed one. Supersede the inference layer's generic
    // "completed" with an authoritative failure for this request.
    if let Some(request_id) = request_id {
        crate::inference::emit_runtime_status_raw(
            app,
            paths,
            request_id,
            "failed",
            Some("plan_parse_error"),
        );
    }
    let parent = create_planning_parse_failure_parent(
        app,
        paths,
        user_request,
        reason,
        Some(build_planning_repair_context(user_request, raw, reason)),
    );
    let _ = emit_task_event(
        app,
        paths,
        ExecutionEventType::PlanParseError,
        json!({ "reason": reason }),
    );
    let _ = emit_task_event(
        app,
        paths,
        ExecutionEventType::PlanSurface,
        json!({
            "kind": "plan_parse_error",
            "message": format!("I wasn't able to structure that into a plan: {reason}"),
            "rawResponseLength": raw.len(),
        }),
    );
    let mut response =
        AgenticPlanResponse::failure(AgenticPlanOutcomeKind::ParseFailed, reason.to_string());
    match &parent {
        Ok(parent_id) => {
            // The review card tells the user to inspect the failure details;
            // record the failed planner output as an observation on the review
            // parent so the Observations panel actually has them.
            let _ = crate::task_board::append_observation(
                paths,
                parent_id,
                &json!({
                    "kind": "plan_parse_error",
                    "reason": reason,
                    "userRequest": user_request,
                    "rawPlannerResponse": raw,
                    "recordedAt": chrono::Utc::now().to_rfc3339(),
                }),
            );
            response.parent_task_id = Some(parent_id.clone());
        }
        Err(_) => {
            response.reason = Some(format!(
                "{reason} (planning review item could not be written)"
            ));
        }
    }
    response
}

const DEPENDENCY_FILE_READ_CORRECTION: &str = r#"The plan used dependency for repository files/manifests.

Use file_read for repository files/manifests:
{ "kind": "file_read", "path": "package.json" }

Use dependency only for prior task deliverables:
{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }"#;

const CODEBASE_SEARCH_QUERY_CORRECTION: &str = r#"Your plan used codebase_search with keyword, but the schema requires query.

Use:
{ "kind": "codebase_search", "query": "auth OR login OR token" }

Do not use:
{ "kind": "codebase_search", "keyword": "auth" }

Return a corrected full plan between %%PLAN_START%% and %%PLAN_END%%."#;

fn build_planning_repair_context(
    user_request: &str,
    raw_response: &str,
    parse_error: &str,
) -> PlanningRepairContext {
    let dependency_manifest_shape = raw_response.contains("\"kind\"")
        && raw_response.contains("\"dependency\"")
        && raw_response.contains("\"manifests\"");
    let codebase_keyword_shape = raw_response.contains("\"kind\"")
        && raw_response.contains("\"codebase_search\"")
        && raw_response.contains("\"keyword\"")
        && !raw_response.contains("\"query\"");
    PlanningRepairContext {
        original_user_request: user_request.to_string(),
        raw_response: raw_response.to_string(),
        parse_error: parse_error.to_string(),
        failed_field_path: (dependency_manifest_shape || codebase_keyword_shape)
            .then(|| "phases[].tasks[].inputs[]".to_string()),
        actionable_schema_correction: if dependency_manifest_shape {
            DEPENDENCY_FILE_READ_CORRECTION.to_string()
        } else if codebase_keyword_shape {
            CODEBASE_SEARCH_QUERY_CORRECTION.to_string()
        } else {
            "Repair the plan JSON so it matches the planner schema, then resubmit it through normal plan intake.".to_string()
        },
    }
}

#[tauri::command]
pub async fn agentic_plan_request(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference_state: State<'_, inference::InferenceState>,
    autonomous_state: State<'_, AutonomousState>,
    subscription_state: State<'_, SubscriptionState>,
    board_state: State<'_, TaskBoardState>,
    executor_state: State<'_, TaskExecutorState>,
    request: AgenticPlanRequest,
) -> CommandResult<AgenticPlanResponse> {
    let user_request = request.user_request.trim().to_string();
    if user_request.is_empty() {
        return Ok(AgenticPlanResponse::failure(
            AgenticPlanOutcomeKind::ParseFailed,
            "empty planning request".to_string(),
        ));
    }
    let display_user_request = request
        .display_user_request
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(user_request.as_str())
        .to_string();
    let scoped_paths = match request.session_id.as_deref() {
        Some(session_id) => match crate::sessions::session_project_root(paths.inner(), session_id)? {
            Some(project_root) => paths.for_working_root(project_root),
            None => paths.inner().clone(),
        },
        None => paths.inner().clone(),
    };

    // 1. Planning inference — tools off, output captured transactionally,
    // never streamed to chat as assistant prose.
    let messages = build_planner_messages(&scoped_paths, &user_request, request.mode.as_deref())?;
    let browser_state = app.try_state::<BrowserControllerState>();
    let request_id = format!("agentic-plan-{}", Uuid::new_v4());
    let tool_config = InferenceToolConfig {
        enabled: false,
        model_tool_transport_policy: None,
        metadata: None,
        allowed_tools: Vec::new(),
    };
    // Planning is CAVEMAN's function (plans are stamped
    // completionCriteriaSource: "CAVEMAN") — it rides the CAVEMAN route, not
    // the sub-agent route (spec F2; commit 427cb4c had flagged it sub-agent).
    let params = GenerateParams {
        max_tokens: Some(PLANNER_MAX_TOKENS),
        temperature: Some(0.2),
        grammar: Some(agentic_plan_grammar(false)),
        ..GenerateParams::default()
    };
    let outcome = inference::generate_internal(
        &app,
        &scoped_paths,
        &sidecar,
        &inference_state,
        &autonomous_state,
        &subscription_state,
        browser_state.as_ref().map(|state| state.inner()),
        Some(board_state.inner()),
        tool_config,
        messages,
        params,
        request_id.clone(),
    )
    .await;

    let raw = match outcome {
        Ok(result) if planner_finish_reason_is_truncated(result.done.finish_reason.as_deref()) => {
            return Ok(AgenticPlanResponse::failure(
                AgenticPlanOutcomeKind::ParseFailed,
                "the planning inference was truncated before it completed".to_string(),
            ));
        }
        Ok(result) => result.generated_content,
        Err(error) => {
            return Ok(AgenticPlanResponse::failure(
                AgenticPlanOutcomeKind::InferenceFailed,
                format!(
                    "the planning inference failed ({})",
                    command_error_text(&error)
                ),
            ));
        }
    };

    // 2-6. Extract → normalize → repair → validated intake → ignition.
    let response = process_planner_output(
        &app,
        &scoped_paths,
        &raw,
        &display_user_request,
        request.host_message_id.as_deref(),
        request.mode.as_deref(),
        {
            let autonomous = autonomous_state.snapshot();
            (autonomous.enabled || autonomous.fafo) && !autonomous.paused
        },
        Some(&request_id),
        request.repaired_from_task_id.as_deref(),
    )
    .await?;
    // Keep the unused binding lint honest: executor_state participates through
    // wake_from_app's app-state lookup; reference it so the dependency is explicit.
    let _ = executor_state;
    Ok(response)
}

/// Plan-intake-only entry point: the plan JSON was already generated by the
/// normal streamed chat turn (the promote-on-signal path) and extracted from the
/// `%%PLAN_START%% … %%PLAN_END%%` delimiters on the frontend. This runs the
/// same steps 2-6 as `agentic_plan_request` on the provided raw text WITHOUT a
/// fresh planning inference. Repair (which may call the model) is unchanged.
#[tauri::command]
pub async fn agentic_plan_intake(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    autonomous_state: State<'_, AutonomousState>,
    executor_state: State<'_, TaskExecutorState>,
    request: AgenticPlanIntakeRequest,
) -> CommandResult<AgenticPlanResponse> {
    let user_request = request.user_request.trim().to_string();
    if user_request.is_empty() {
        return Ok(AgenticPlanResponse::failure(
            AgenticPlanOutcomeKind::ParseFailed,
            "empty planning request".to_string(),
        ));
    }
    let scoped_paths = match request.session_id.as_deref() {
        Some(session_id) => match crate::sessions::session_project_root(paths.inner(), session_id)? {
            Some(project_root) => paths.for_working_root(project_root),
            None => paths.inner().clone(),
        },
        None => paths.inner().clone(),
    };
    let response = process_planner_output(
        &app,
        &scoped_paths,
        &request.raw_response,
        &user_request,
        request.host_message_id.as_deref(),
        request.mode.as_deref(),
        {
            let autonomous = autonomous_state.snapshot();
            (autonomous.enabled || autonomous.fafo) && !autonomous.paused
        },
        None,
        None,
    )
    .await?;
    let _ = executor_state;
    Ok(response)
}

/// CAVEMAN plan revision is deliberately two-pass: unconstrained reasoning,
/// then a tools-off promotion pass. Local routes receive the complete-plan
/// GBNF; frontier routes receive the same strict JSON contract while the
/// transport correctly omits llama.cpp grammar fields.
#[tauri::command]
pub async fn plan_review_request_changes(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: PlanRequestChangesInput,
) -> CommandResult<PlanRequestChangesResult> {
    let (draft, context) = crate::plan_review::request_changes_context(
        paths.inner(),
        &request.revision_id,
        &request.note,
    )?;
    let scoped_paths = crate::plan_review::revision_scoped_paths(paths.inner(), &draft)?;
    let context_json = serde_json::to_string_pretty(&context)
        .map_err(|error| CommandError::TaskBoardFailed(format!("serialize plan revision context: {error}")))?;
    let system = boot::agentic_caveman_prompt_for_paths(&scoped_paths)?;
    let reasoning = crate::agentic_runtime::run_auxiliary_inference(
        &app,
        vec![
            json!({ "role": "system", "content": system }),
            json!({
                "role": "user",
                "content": format!(
                    "Reason privately about a complete replacement plan for this authoritative revision context. Do not call tools and do not emit the final JSON yet.\n\n{context_json}"
                )
            }),
        ],
        PLANNER_MAX_TOKENS,
        0.2,
        "plan-revision-reasoning",
        None,
    )
    .await?;
    let promotion = crate::agentic_runtime::run_auxiliary_inference(
        &app,
        vec![
            json!({
                "role": "system",
                "content": format!(
                    "{}\n\nReturn exactly one complete PlanEnvelope JSON object. No markdown, prose, or tools. Keep stable phase/task node ids where their meaning survives; dependsOn is always an array. Every task is ordered id, description, title, completionCriteria, inputs, output, evidenceRequirements.",
                    boot::agentic_caveman_prompt_for_paths(&scoped_paths)?
                )
            }),
            json!({
                "role": "user",
                "content": format!(
                    "Authoritative revision context:\n{context_json}\n\nPrivate reasoning result:\n{reasoning}\n\nPromote one complete replacement plan now."
                )
            }),
        ],
        PLANNER_MAX_TOKENS,
        0.1,
        "plan-revision-promotion",
        Some(agentic_plan_revision_grammar()),
    )
    .await?;
    let Some(value) = extract_json_object_with_key(&promotion, "phases") else {
        return Ok(PlanRequestChangesResult {
            replaced: false,
            revision: draft,
            reason: Some("CAVEMAN revision did not contain a complete plan object".to_string()),
        });
    };
    let candidate = match normalize_plan_value(value, &context.original_user_request) {
        Ok(candidate) => candidate,
        Err(error) => {
            return Ok(PlanRequestChangesResult {
                replaced: false,
                revision: draft,
                reason: Some(command_error_text(&error)),
            });
        }
    };
    let original_json = serde_json::to_string_pretty(&candidate).unwrap_or_default();
    let app_for_repair = app.clone();
    let repair = repair_plan_loop(
        &scoped_paths,
        candidate,
        original_json,
        &context.original_user_request,
        None,
        move |messages| {
            let app = app_for_repair.clone();
            async move {
                crate::agentic_runtime::run_auxiliary_inference(
                    &app,
                    messages,
                    PLANNER_MAX_TOKENS,
                    0.1,
                    "plan-revision-repair",
                    Some(agentic_plan_revision_grammar()),
                )
                .await
            }
        },
    )
    .await;
    let validation = crate::task_board::validate_and_preflight_with_paths(
        &scoped_paths,
        &repair.envelope,
    );
    if !repair.valid || !validation.valid {
        return Ok(PlanRequestChangesResult {
            replaced: false,
            revision: draft,
            reason: Some(crate::agentic_plan::validation_summary(&validation.errors)),
        });
    }
    let revision = crate::plan_review::replace_with_caveman_candidate(
        &scoped_paths,
        &draft,
        &repair.envelope,
        &validation,
    )?;
    Ok(PlanRequestChangesResult {
        replaced: true,
        revision,
        reason: None,
    })
}

/// Steps 2-6 shared by the (legacy) inference-driven planner and the
/// promote-on-signal intake path: extract the `phases` object from noisy text,
/// normalize the lightweight skeleton into a `PlanEnvelope`, run the repair
/// loop, hand the result to validated intake, and ignite the executor.
async fn process_planner_output(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    raw: &str,
    user_request: &str,
    host_message_id: Option<&str>,
    mode: Option<&str>,
    auto_accept: bool,
    request_id: Option<&str>,
    repaired_from_task_id: Option<&str>,
) -> CommandResult<AgenticPlanResponse> {
    // 2-3. Extract + normalize.
    let Some(plan_value) = extract_json_object_with_key(raw, "phases") else {
        return Ok(surface_parse_failure(
            app,
            paths,
            user_request,
            "no { \"phases\": [...] } structure was found in the planner response",
            raw,
            request_id,
        ));
    };
    let envelope = match normalize_plan_value(plan_value, user_request) {
        Ok(envelope) => envelope,
        Err(error) => {
            return Ok(surface_parse_failure(
                app,
                paths,
                user_request,
                &command_error_text(&error),
                raw,
                request_id,
            ));
        }
    };
    if envelope.phases.is_empty() {
        return Ok(surface_parse_failure(
            app,
            paths,
            user_request,
            "the plan has an empty phases array",
            raw,
            request_id,
        ));
    }

    // 3b. Validate (including G3 soul derivation), repairing through CAVEMAN
    // up to MAX_PLAN_REPAIR_ATTEMPTS times before giving up. Repairs run
    // isolated (no session history, tools off, planner-deterministic settings).
    let original_plan_json = serde_json::to_string_pretty(&envelope).unwrap_or_default();
    let original_plan_checksum = crate::task_board::plan_checksum(&envelope);
    let app_for_repair = app.clone();
    let repair = repair_plan_loop(
        paths,
        envelope,
        original_plan_json,
        user_request,
        mode,
        move |messages| {
            let app = app_for_repair.clone();
            async move {
                crate::agentic_runtime::run_auxiliary_inference(
                    &app,
                    messages,
                    PLANNER_MAX_TOKENS,
                    0.2,
                    "plan-repair",
                    Some(agentic_plan_grammar(false)),
                )
                .await
            }
        },
    )
    .await;
    let envelope = repair.envelope;
    let repaired_plan_checksum = if repair.repair_succeeded {
        Some(crate::task_board::plan_checksum(&envelope))
    } else {
        None
    };
    if !repair.valid {
        // Surface the exhausted repair with full metadata. Intake (below) will
        // route the still-invalid plan to a non-executable needs-review parent.
        let validation_codes: Vec<String> = repair
            .final_errors
            .iter()
            .map(|error| error.code().to_string())
            .collect();
        let _ = emit_task_event(
            app,
            paths,
            ExecutionEventType::PlanSurface,
            json!({
                "kind": "validation_error",
                "message": format!(
                    "I couldn't turn that into a runnable plan: {}",
                    crate::agentic_plan::validation_summary(&repair.final_errors)
                ),
                "repairAttempted": repair.repair_attempted,
                "repairCount": repair.repair_count,
                "repairSucceeded": repair.repair_succeeded,
                "validationCodes": validation_codes,
                "originalPlanChecksum": original_plan_checksum,
            }),
        );
    }

    let authoritative_validation =
        crate::task_board::validate_and_preflight_with_paths(paths, &envelope);
    if repair.valid && authoritative_validation.valid && !auto_accept {
        let revision = crate::plan_review::create_manual_review(
            paths,
            &envelope,
            &authoritative_validation,
        )?;
        let task_count = envelope.phases.iter().map(|phase| phase.tasks.len()).sum();
        let _ = emit_task_event(
            app,
            paths,
            ExecutionEventType::PlanSurface,
            json!({
                "kind": "plan_review_draft",
                "workflowId": revision.workflow_id,
                "revisionId": revision.revision_id,
                "phaseCount": envelope.phases.len(),
                "taskCount": task_count,
            }),
        );
        return Ok(AgenticPlanResponse {
            outcome: AgenticPlanOutcomeKind::ReviewRequired,
            task_count,
            phase_count: envelope.phases.len(),
            reason: Some("Plan is ready for review before execution.".to_string()),
            validation_codes: Vec::new(),
            repair_attempted: repair.repair_attempted,
            repair_count: repair.repair_count,
            repair_succeeded: repair.repair_succeeded,
            original_plan_checksum: Some(original_plan_checksum),
            repaired_plan_checksum,
            parent_task_id: None,
            workflow_id: Some(revision.workflow_id),
            revision_id: Some(revision.revision_id),
        });
    }

    let auto_accept_candidate = if repair.valid && authoritative_validation.valid {
        Some(crate::plan_review::create_auto_accept_candidate(
            paths,
            &envelope,
            &authoritative_validation,
        )?)
    } else {
        None
    };

    // 4. Validated intake (existing path — emits IntakeStarted/Completed/
    // Failed and planSurface validation_error itself).
    let intake = intake_agentic_plan(app, paths, &envelope)?;
    let response = match &intake {
        IntakeOutcome::Created {
            parent_task_id,
            phase_ids,
            subtask_ids,
        } => {
            let accepted_revision = auto_accept_candidate
                .as_ref()
                .map(|candidate| {
                    crate::plan_review::accept_stored_revision(
                        paths,
                        &candidate.revision_id,
                        parent_task_id,
                    )
                })
                .transpose()?;
            // 5. Correlate chat bubble → task records for tool timelines.
            if let Some(host) = host_message_id {
                let mut all_ids = subtask_ids.clone();
                all_ids.push(parent_task_id.clone());
                let _ = stamp_host_message_id(paths, &all_ids, host);
            }
            // 5b. Repair lineage: make "Repair" auditable — the new parent
            // records which failed review card it replaced.
            if let Some(repaired_from) = repaired_from_task_id {
                let _ = crate::task_board::stamp_repair_lineage(
                    paths,
                    &[parent_task_id.clone()],
                    repaired_from,
                );
            }
            let _ = emit_task_event(
                app,
                paths,
                ExecutionEventType::PlanMaterialized,
                json!({
                    "parentTaskId": parent_task_id,
                    "phaseCount": phase_ids.len(),
                    "taskCount": subtask_ids.len(),
                }),
            );
            // 6. Ignition — the executor pump spawns eligible first-phase work.
            wake_from_app(app, QueueWakeTrigger::TaskQueued, "agentic plan intake");
            AgenticPlanResponse {
                outcome: AgenticPlanOutcomeKind::Created,
                task_count: subtask_ids.len(),
                phase_count: phase_ids.len(),
                reason: None,
                validation_codes: Vec::new(),
                repair_attempted: repair.repair_attempted,
                repair_count: repair.repair_count,
                repair_succeeded: repair.repair_succeeded,
                original_plan_checksum: Some(original_plan_checksum.clone()),
                repaired_plan_checksum: repaired_plan_checksum.clone(),
                parent_task_id: None,
                workflow_id: accepted_revision
                    .as_ref()
                    .map(|revision| revision.workflow_id.clone()),
                revision_id: accepted_revision
                    .as_ref()
                    .map(|revision| revision.revision_id.clone()),
            }
        }
        IntakeOutcome::NeedsPlanningReview {
            parent_task_id,
            validation_codes,
        } => AgenticPlanResponse {
            outcome: AgenticPlanOutcomeKind::NeedsPlanningReview,
            task_count: 0,
            phase_count: 0,
            reason: Some(format!(
                "plan validation failed after {} repair attempt{} ({})",
                repair.repair_count,
                if repair.repair_count == 1 { "" } else { "s" },
                validation_codes.join(", ")
            )),
            validation_codes: validation_codes.clone(),
            repair_attempted: repair.repair_attempted,
            repair_count: repair.repair_count,
            repair_succeeded: repair.repair_succeeded,
            original_plan_checksum: Some(original_plan_checksum.clone()),
            repaired_plan_checksum: repaired_plan_checksum.clone(),
            parent_task_id: Some(parent_task_id.clone()),
            workflow_id: None,
            revision_id: None,
        },
        IntakeOutcome::Blocked { code, reason } => AgenticPlanResponse {
            outcome: AgenticPlanOutcomeKind::Blocked,
            task_count: 0,
            phase_count: 0,
            reason: Some(format!("{code}: {reason}")),
            validation_codes: vec![code.clone()],
            repair_attempted: repair.repair_attempted,
            repair_count: repair.repair_count,
            repair_succeeded: repair.repair_succeeded,
            original_plan_checksum: Some(original_plan_checksum.clone()),
            repaired_plan_checksum: repaired_plan_checksum.clone(),
            parent_task_id: None,
            workflow_id: None,
            revision_id: None,
        },
    };
    Ok(response)
}

fn command_error_text(error: &CommandError) -> String {
    serde_json::to_value(error)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{error:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_plan::{PhasePlan, TaskPlan, ValidationError};
    use crate::agentic_types::CompletionCriteria;
    use std::{
        path::PathBuf,
        sync::{
            atomic::{AtomicU32, Ordering},
            Arc, Mutex,
        },
    };

    fn temp_paths() -> (PathBuf, CodeDwellerPaths) {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "cd-agentic-planner-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let base = std::env::temp_dir().join(unique);
        let paths =
            CodeDwellerPaths::from_roots(base.join("data"), "test".to_string(), base.join("src"));
        std::fs::create_dir_all(&paths.skills).unwrap();
        std::fs::create_dir_all(&paths.source_root).unwrap();
        std::fs::create_dir_all(&paths.the_cave).unwrap();
        std::fs::write(
            paths.skills.join("agentic-planning-skill.md"),
            "Plan in JSON.",
        )
        .unwrap();
        (base, paths)
    }

    #[test]
    fn planner_messages_use_code_dweller_soul_for_code_mode() {
        let (base, paths) = temp_paths();

        let messages = build_planner_messages(&paths, "Refactor the parser", Some("code")).unwrap();

        assert!(messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("# Session Context — Code Dweller Mode"));
        let _ = std::fs::remove_dir_all(base);
    }

    fn criteria(summary: &str) -> CompletionCriteria {
        CompletionCriteria {
            summary: summary.to_string(),
            ..Default::default()
        }
    }

    fn plan_task(description: &str, criteria_summary: &str) -> TaskPlan {
        TaskPlan {
            id: format!("task_{}", uuid::Uuid::new_v4().simple()),
            description: description.to_string(),
            completion_criteria: criteria(criteria_summary),
            evidence_requirements: vec![crate::agentic_plan::EvidenceRequirement {
                id: "proof".to_string(),
                checks: Some("proof present".to_string()),
                kind: Some("inline_analysis".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn envelope_with(phases: Vec<PhasePlan>) -> PlanEnvelope {
        PlanEnvelope {
            user_request: "Build a report".to_string(),
            phases,
            ..Default::default()
        }
    }

    fn phase(id: &str, depends_on: Option<&str>, tasks: Vec<TaskPlan>) -> PhasePlan {
        PhasePlan {
            id: id.to_string(),
            description: format!("phase {id}"),
            depends_on: depends_on.into_iter().map(str::to_string).collect(),
            tasks,
            ..Default::default()
        }
    }

    #[test]
    fn extracts_plan_json_from_noisy_output() {
        let raw = "Sure, here's the plan:\n```json\n{ \"phases\": [ { \"id\": \"phase_build\", \"tasks\": [] } ] }\n```\nDone.";
        let value = extract_json_object_with_key(raw, "phases").expect("plan json");
        assert!(value.get("phases").is_some());
    }

    #[test]
    fn extraction_skips_non_plan_objects() {
        let raw = "{ \"note\": \"not a plan\" } and then { \"phases\": [] }";
        let value = extract_json_object_with_key(raw, "phases").expect("plan json");
        assert_eq!(value, serde_json::json!({ "phases": [] }));
    }

    #[test]
    fn extraction_handles_braces_inside_strings() {
        let raw = "{ \"phases\": [ { \"id\": \"p1\", \"description\": \"uses { weird } braces\", \"tasks\": [] } ] }";
        let value = extract_json_object_with_key(raw, "phases").expect("plan json");
        assert_eq!(value["phases"][0]["id"], "p1");
    }

    #[test]
    fn extraction_returns_none_without_plan() {
        assert!(extract_json_object_with_key("no json here", "phases").is_none());
        assert!(extract_json_object_with_key("{ \"tasks\": [] }", "phases").is_none());
    }

    #[test]
    fn extraction_rejects_malformed_plan_json_when_plan_attempted() {
        assert!(extract_json_object_with_key("{ \"phases\": [ }", "phases").is_none());
    }

    #[test]
    fn normalizes_electron_skill_shape_into_envelope() {
        let plan = serde_json::json!({
            "phases": [
                {
                    "id": "phase_build",
                    "description": "Build it",
                    "dependsOn": null,
                    "tasks": [
                        {
                            "description": "Build the report",
                            "soul": "CODING",
                            "completionCriteria": "Report exists and renders",
                            "deliverables": ["report_html"]
                        }
                    ]
                },
                {
                    "id": "phase_write",
                    "description": "Write summary",
                    "dependsOn": ["phase_build"],
                    "tasks": []
                }
            ]
        });
        let envelope = normalize_plan_value(plan, "build a report").expect("envelope");
        assert_eq!(envelope.user_request, "build a report");
        assert_eq!(envelope.phases.len(), 2);
        // A legacy-shaped declared soul still PARSES (normalization never
        // mutates a model declaration) — validation then rejects it with
        // DECLARED_SOUL, quoting exactly this value.
        assert_eq!(
            envelope.phases[0].tasks[0].declared_soul.as_deref(),
            Some("CODING")
        );
        assert_eq!(
            envelope.phases[0].tasks[0].completion_criteria.summary,
            "Report exists and renders"
        );
        assert_eq!(
            envelope.phases[0].tasks[0].expected_deliverables[0].id,
            "report_html"
        );
        assert_eq!(
            envelope.phases[1].depends_on,
            vec!["phase_build".to_string()]
        );
    }

    #[test]
    fn normalizes_promotion_skeleton_shape() {
        // The lightweight promotion attachment uses `goal` + `phase`/`label`
        // and array `completionCriteria` rather than the strict envelope fields.
        let plan = serde_json::json!({
            "goal": "ship the thing",
            "phases": [
                {
                    "phase": 1,
                    "label": "Build it",
                    "tasks": [
                        {
                            "id": "t1",
                            "description": "Build the report",
                            "completionCriteria": ["Report exists", "Renders cleanly"],
                            "dependsOn": []
                        }
                    ]
                }
            ]
        });
        let envelope = normalize_plan_value(plan, "build the report").expect("envelope");
        assert_eq!(envelope.intent_summary, "ship the thing");
        assert_eq!(envelope.phases[0].id, "phase_1");
        assert_eq!(envelope.phases[0].description, "Build it");
        let criteria = &envelope.phases[0].tasks[0].completion_criteria;
        assert_eq!(criteria.summary, "Report exists");
        assert_eq!(criteria.must_have, vec!["Renders cleanly".to_string()]);
    }

    #[test]
    fn normalization_preserves_malformed_canonical_inputs_as_parse_failures() {
        let plan = serde_json::json!({
            "goal": "audit the repository",
            "phases": [
                {
                    "phase": 1,
                    "label": "Scope and evidence collection",
                    "tasks": [
                        {
                            "id": "t1",
                            "description": "Read manifests",
                            "completionCriteria": "Manifest files inspected",
                            "inputs": [
                                { "kind": "file_read", "path": "package.json" },
                                null,
                                {},
                                { "kind": "" },
                                { "kind": "kind" },
                                { "kind": "file_read", "path": "bun.lock" }
                            ],
                            "output": { "kind": "the_cave", "path": "scope.md" }
                        }
                    ]
                }
            ]
        });

        let error = normalize_plan_value(plan, "audit repo")
            .expect_err("malformed canonical inputs must be surfaced for repair");
        let text = command_error_text(&error);
        assert!(
            text.contains("invalid type") || text.contains("unknown variant"),
            "{text}"
        );
    }

    #[test]
    fn g3_normalization_never_scrubs_model_declared_evidence_entries() {
        let plan = serde_json::json!({
            "phases": [{
                "id": "phase_1",
                "description": "Inspect",
                "dependsOn": null,
                "tasks": [{
                    "description": "Inspect the implementation",
                    "completionCriteria": "Inspection is recorded",
                    "inputs": [{ "kind": "file_read", "path": "src-tauri/src/lib.rs" }],
                    "output": { "kind": "none", "reason": "inline result" },
                    "evidenceRequirements": [
                        { "id": "inspection", "kind": "inline_analysis", "checks": "inspection recorded" },
                        null
                    ]
                }]
            }]
        });

        let error = normalize_plan_value(plan, "inspect")
            .expect_err("an authored evidence entry must never be silently removed");
        assert!(command_error_text(&error).contains("invalid type: null"));
    }

    #[test]
    fn planner_length_finish_reason_is_truncation_failure() {
        assert!(planner_finish_reason_is_truncated(Some("length")));
        assert!(planner_finish_reason_is_truncated(Some("MAX_TOKENS")));
        assert!(!planner_finish_reason_is_truncated(Some("stop")));
        assert!(!planner_finish_reason_is_truncated(None));
    }

    #[test]
    fn normalization_keeps_real_unknown_input_kind_as_parse_failure() {
        let plan = serde_json::json!({
            "phases": [{
                "id": "phase_1",
                "tasks": [{
                    "description": "Search repo",
                    "completionCriteria": "Search is done",
                    "inputs": [{ "kind": "repo_search", "query": "auth" }]
                }]
            }]
        });

        let error = normalize_plan_value(plan, "audit repo")
            .expect_err("real unknown input kinds should remain parse failures");
        let text = command_error_text(&error);
        assert!(text.contains("unknown variant `repo_search`"), "{text}");
    }

    #[test]
    fn normalization_preserves_structured_criteria_objects() {
        let plan = serde_json::json!({
            "phases": [
                {
                    "id": "phase_build",
                    "tasks": [
                        {
                            "description": "Build",
                            "completionCriteria": { "summary": "done", "mustHave": ["artifact"] }
                        }
                    ]
                }
            ]
        });
        let envelope = normalize_plan_value(plan, "req").expect("envelope");
        let criteria = &envelope.phases[0].tasks[0].completion_criteria;
        assert_eq!(criteria.summary, "done");
        assert_eq!(criteria.must_have, vec!["artifact".to_string()]);
    }

    #[test]
    fn json_directive_forbids_tools_and_task_souls() {
        let directive = json_only_directive();
        assert!(directive.contains("Do not call tools"));
        // G3: the planner is never asked for a task soul — the directive
        // forbids the field and demands evidence-kind declarations instead.
        assert!(directive.contains("Never include a \"soul\""));
        assert!(directive.contains("evidenceRequirements"));
        assert!(directive.contains(
            "file_artifact, command_output, browser_observation, web_citation, inline_analysis"
        ));
        assert!(!directive.contains("Every task must use a worker soul"));
    }

    #[test]
    fn g3_local_plan_grammar_only_emits_matrix_satisfiable_tasks() {
        let grammar = agentic_plan_grammar(false);
        assert!(grammar.starts_with("root ::= plan-envelope"));
        assert!(grammar.contains("evidenceRequirements"));
        assert!(!grammar.contains("\\\"soul\\\""));

        for output_kind in ["the_cave", "source_root_write", "none"] {
            for mask in 1_u8..(1_u8 << PLAN_EVIDENCE_KINDS.len()) {
                let kinds: Vec<crate::agentic_types::EvidenceKind> = PLAN_EVIDENCE_KINDS
                    .iter()
                    .enumerate()
                    .filter_map(|(index, kind)| (mask & (1 << index) != 0).then_some(*kind))
                    .collect();
                let rule = format!("task-{}-{mask:02x} ::=", output_kind.replace('_', "-"));
                assert_eq!(
                    grammar.contains(&rule),
                    crate::soul_capability_matrix::soul_for_task_requirements(&kinds, output_kind,)
                        .is_some(),
                    "grammar/resolver drift for {output_kind} mask {mask:02x}"
                );
            }
        }

        // Canonical unsatisfiable unions are absent, while browser-only/none
        // remains sampleable. Mask bits: file=01, command=02, browser=04.
        assert!(!grammar.contains("task-none-06 ::="));
        assert!(!grammar.contains("task-the-cave-05 ::="));
        assert!(grammar.contains("task-none-04 ::="));
    }

    #[test]
    fn g3_phase_population_grammar_uses_the_same_task_productions() {
        let grammar = agentic_plan_grammar(true);
        assert!(grammar.starts_with("root ::= task-envelope"));
        assert!(grammar.contains("task-none-04 ::="));
        assert!(!grammar.contains("task-none-06 ::="));
        assert!(!grammar.contains("\\\"soul\\\""));
    }

    #[test]
    fn dependency_manifests_parse_failure_gets_actionable_repair_context() {
        let raw = r#"{ "phases": [{ "tasks": [{ "inputs": [{ "kind": "dependency", "manifests": ["package.json"] }] }] }] }"#;
        let context =
            build_planning_repair_context("Fix live regression", raw, "missing field `fromPhase`");

        assert_eq!(context.original_user_request, "Fix live regression");
        assert_eq!(context.raw_response, raw);
        assert!(context.parse_error.contains("fromPhase"));
        assert_eq!(
            context.failed_field_path.as_deref(),
            Some("phases[].tasks[].inputs[]")
        );
        assert!(context
            .actionable_schema_correction
            .contains("Use file_read for repository files/manifests"));
        assert!(context.actionable_schema_correction.contains(
            r#"{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }"#
        ));
        assert!(!context
            .actionable_schema_correction
            .contains("\"manifests\""));
    }

    #[test]
    fn codebase_search_keyword_plan_is_rejected_with_query_repair_context() {
        let plan = serde_json::json!({
            "phases": [{
                "id": "phase_1",
                "tasks": [{
                    "description": "Search auth code",
                    "completionCriteria": "Findings are written",
                    "inputs": [{ "kind": "codebase_search", "keyword": "auth" }],
                    "output": { "kind": "the_cave", "path": "findings.md" }
                }]
            }]
        });

        let error = normalize_plan_value(plan, "audit auth")
            .expect_err("keyword must not be normalized to query");
        let error_text = command_error_text(&error);
        assert!(error_text.contains("query"), "{error_text}");

        let raw = r#"{ "phases": [{ "tasks": [{ "inputs": [{ "kind": "codebase_search", "keyword": "auth" }] }] }] }"#;
        let context = build_planning_repair_context("audit auth", raw, &error_text);
        assert_eq!(
            context.failed_field_path.as_deref(),
            Some("phases[].tasks[].inputs[]")
        );
        assert!(context
            .actionable_schema_correction
            .contains(r#"{ "kind": "codebase_search", "query": "auth OR login OR token" }"#));
        assert!(context
            .actionable_schema_correction
            .contains(r#"{ "kind": "codebase_search", "keyword": "auth" }"#));
    }

    #[test]
    fn repair_prompt_contains_original_plan_and_localized_errors() {
        let original = r#"{ "phases": [] }"#;
        let errors = vec![
            ValidationError::DanglingDependency {
                phase_id: "phase_write".to_string(),
                depends_on: "phase_missing".to_string(),
            },
            ValidationError::MissingCompletionCriteria {
                phase_id: "phase_build".to_string(),
                task_description: "Build it".to_string(),
            },
            ValidationError::DeclaredSoul {
                phase_id: "phase_review".to_string(),
                task_description: "Review it".to_string(),
                soul: "CAVEMAN".to_string(),
            },
        ];

        let prompt = build_repair_prompt(original, &errors);

        assert!(prompt.contains("Original plan JSON:"));
        assert!(prompt.contains(original));
        assert!(prompt.contains("phase_write has dependsOn \"phase_missing\""));
        assert!(prompt.contains("has no completionCriteria"));
        assert!(prompt.contains("declares soul \"CAVEMAN\""));
        assert!(prompt.contains("Return only the corrected JSON"));
    }

    #[tokio::test]
    async fn repair_plan_loop_uses_successful_repair() {
        let (base, paths) = temp_paths();
        let original = envelope_with(vec![phase(
            "phase_build",
            None,
            vec![plan_task("Build it", "")],
        )]);
        let original_json = serde_json::to_string_pretty(&original).unwrap();
        // The repaired plan must satisfy parser validation AND preflight
        // (including G3 soul derivation), so the task declares an evidence
        // kind, a valid input, and NO soul.
        let repaired = serde_json::json!({
            "phases": [{
                "id": "phase_build",
                "description": "phase phase_build",
                "tasks": [{
                    "description": "Build it",
                    "completionCriteria": "Report exists and renders",
                    "inputs": [{ "kind": "codebase_search", "query": "report" }],
                    "evidenceRequirements": [
                        { "id": "report", "kind": "inline_analysis", "checks": "report reviewed" }
                    ]
                }]
            }]
        })
        .to_string();
        let seen_messages = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&seen_messages);

        let outcome = repair_plan_loop(
            &paths,
            original,
            original_json,
            "Build a report",
            None,
            move |messages| {
                let repaired = repaired.clone();
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(
                        messages[1]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    );
                    Ok(repaired)
                }
            },
        )
        .await;

        assert!(outcome.valid);
        assert!(outcome.repair_attempted);
        assert_eq!(outcome.repair_count, 1);
        assert!(outcome.repair_succeeded);
        assert_eq!(
            outcome.envelope.phases[0].tasks[0]
                .completion_criteria
                .summary,
            "Report exists and renders"
        );
        assert!(seen_messages.lock().unwrap()[0].contains("has no completionCriteria"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn repair_plan_loop_repairs_missing_filesystem_input() {
        let (base, paths) = temp_paths();
        let missing = paths
            .source_root
            .join("src/components/paintings/paintingModel.ts");
        let missing_text = missing.to_string_lossy().to_string();
        let mut task = plan_task("Inspect the painting model", "Findings are reported");
        task.inputs = vec![crate::agentic_plan::InputSpec::FileRead {
            path: missing_text.clone(),
        }];
        let original = envelope_with(vec![phase("phase_inspect", None, vec![task])]);
        let original_json = serde_json::to_string_pretty(&original).unwrap();
        let repaired = serde_json::json!({
            "phases": [{
                "id": "phase_inspect",
                "description": "Inspect the painting model",
                "tasks": [{
                    "description": "Inspect the painting model",
                    "completionCriteria": "Findings are reported",
                    "inputs": [{ "kind": "codebase_search", "query": "painting model" }],
                    "evidenceRequirements": [
                        { "id": "proof", "kind": "inline_analysis", "checks": "findings reported" }
                    ]
                }]
            }]
        })
        .to_string();
        let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&prompts);

        let outcome = repair_plan_loop(
            &paths,
            original,
            original_json,
            "Inspect the painting model",
            None,
            move |messages| {
                let repaired = repaired.clone();
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(
                        messages[1]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    );
                    Ok(repaired)
                }
            },
        )
        .await;

        assert!(outcome.valid, "{:#?}", outcome.final_errors);
        assert!(outcome.repair_attempted);
        assert_eq!(outcome.repair_count, 1);
        assert!(outcome.repair_succeeded);
        let prompt = &prompts.lock().unwrap()[0];
        assert!(prompt.contains("source input does not exist"));
        assert!(prompt.contains(&missing_text));
        assert!(matches!(
            outcome.envelope.phases[0].tasks[0].inputs[0],
            crate::agentic_plan::InputSpec::CodebaseSearch { .. }
        ));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn repair_plan_loop_uses_original_code_mode_soul() {
        let (base, paths) = temp_paths();
        let original = envelope_with(vec![phase(
            "phase_build",
            None,
            vec![plan_task("Build it", "")],
        )]);
        let original_json = serde_json::to_string_pretty(&original).unwrap();
        // Repaired plan must pass parser validation AND preflight (G3 included).
        let repaired = serde_json::json!({
            "phases": [{
                "id": "phase_build",
                "description": "phase phase_build",
                "tasks": [{
                    "description": "Build it",
                    "completionCriteria": "Report exists and renders",
                    "inputs": [{ "kind": "codebase_search", "query": "report" }],
                    "evidenceRequirements": [
                        { "id": "report", "kind": "inline_analysis", "checks": "report reviewed" }
                    ]
                }]
            }]
        })
        .to_string();
        let seen_system = Arc::new(Mutex::new(String::new()));
        let seen = Arc::clone(&seen_system);

        let outcome = repair_plan_loop(
            &paths,
            original,
            original_json,
            "Build a report",
            Some("code"),
            move |messages| {
                let repaired = repaired.clone();
                let seen = Arc::clone(&seen);
                async move {
                    *seen.lock().unwrap() = messages[0]["content"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    Ok(repaired)
                }
            },
        )
        .await;

        assert!(outcome.valid);
        assert!(seen_system
            .lock()
            .unwrap()
            .contains("# Session Context — Code Dweller Mode"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn repair_plan_loop_exhausts_three_invalid_repairs() {
        let (base, paths) = temp_paths();
        let original = envelope_with(vec![
            phase("phase_build", None, vec![plan_task("Build it", "done")]),
            phase(
                "phase_write",
                Some("phase_missing"),
                vec![plan_task("Write it", "done")],
            ),
        ]);
        let original_json = serde_json::to_string_pretty(&original).unwrap();
        let attempts = Arc::new(Mutex::new(0u32));
        let attempts_seen = Arc::clone(&attempts);
        let invalid_repair = serde_json::json!({
            "phases": [{
                "id": "phase_write",
                "dependsOn": "phase_missing",
                "tasks": [{
                    "description": "Write it",
                    "completionCriteria": "done",
                    "evidenceRequirements": [
                        { "id": "proof", "kind": "inline_analysis", "checks": "proof present" }
                    ]
                }]
            }]
        })
        .to_string();

        let outcome = repair_plan_loop(
            &paths,
            original,
            original_json,
            "Build a report",
            None,
            move |_messages| {
                let invalid_repair = invalid_repair.clone();
                let attempts = Arc::clone(&attempts_seen);
                async move {
                    *attempts.lock().unwrap() += 1;
                    Ok(invalid_repair)
                }
            },
        )
        .await;

        assert!(!outcome.valid);
        assert!(outcome.repair_attempted);
        assert_eq!(outcome.repair_count, MAX_PLAN_REPAIR_ATTEMPTS);
        assert_eq!(*attempts.lock().unwrap(), MAX_PLAN_REPAIR_ATTEMPTS);
        assert!(outcome
            .final_errors
            .iter()
            .any(|error| error.code() == "DANGLING_DEPENDENCY"));
        let _ = std::fs::remove_dir_all(base);
    }

    // -----------------------------------------------------------------------
    // WS1: normalize_task back-compat translation tests
    // -----------------------------------------------------------------------

    #[test]
    fn normalize_task_translates_old_source_inputs_to_inputs() {
        let plan = serde_json::json!({
            "phases": [{
                "id": "phase_1",
                "tasks": [{
                    "description": "Old format task",
                    "completionCriteria": "done",
                    "sourceInputs": [
                        { "kind": "path", "named": "src/lib.rs" },
                        { "kind": "search", "scope": "fn main" }
                    ],
                    "outputRoot": { "named": "/some/output/path" }
                }]
            }]
        });
        let envelope = normalize_plan_value(plan, "test").expect("envelope");
        let task = &envelope.phases[0].tasks[0];
        assert_eq!(
            task.inputs.len(),
            2,
            "sourceInputs should be translated into inputs[]"
        );
        assert!(
            matches!(&task.inputs[0], crate::agentic_plan::InputSpec::FileRead { path } if path == "src/lib.rs")
        );
        assert!(
            matches!(&task.inputs[1], crate::agentic_plan::InputSpec::CodebaseSearch { query, .. } if query == "fn main")
        );
        let out = task.output.as_ref().expect("output");
        assert!(matches!(out.kind, crate::agentic_plan::OutputKind::TheCave));
        assert_eq!(out.path.as_deref(), Some("/some/output/path"));
    }

    #[test]
    fn normalize_task_translates_old_dependency_inputs_to_inputs() {
        let plan = serde_json::json!({
            "phases": [{
                "id": "phase_1",
                "tasks": [{
                    "description": "Old dep format",
                    "completionCriteria": "done",
                    "dependencyInputs": [
                        { "fromPhase": "phase_0", "deliverable": "findings.md" }
                    ]
                }]
            }]
        });
        let envelope = normalize_plan_value(plan, "test").expect("envelope");
        let task = &envelope.phases[0].tasks[0];
        assert_eq!(task.inputs.len(), 1);
        assert!(
            matches!(&task.inputs[0], crate::agentic_plan::InputSpec::Dependency { from_phase, deliverable }
            if from_phase == "phase_0" && deliverable == "findings.md")
        );
    }

    #[test]
    fn normalize_task_preserves_canonical_inputs_when_already_present() {
        // If `inputs` is already in canonical form, old field names are discarded.
        let plan = serde_json::json!({
            "phases": [{
                "id": "phase_1",
                "tasks": [{
                    "description": "Canonical task",
                    "completionCriteria": "done",
                    "inputs": [
                        { "kind": "file_read", "path": "src/main.rs" }
                    ],
                    "sourceInputs": [
                        { "kind": "path", "named": "src/old.rs" }
                    ],
                    "output": { "kind": "the_cave", "path": "research/x" }
                }]
            }]
        });
        let envelope = normalize_plan_value(plan, "test").expect("envelope");
        let task = &envelope.phases[0].tasks[0];
        // Only the canonical `inputs` entry should survive; `sourceInputs` discarded.
        assert_eq!(task.inputs.len(), 1);
        assert!(
            matches!(&task.inputs[0], crate::agentic_plan::InputSpec::FileRead { path } if path == "src/main.rs")
        );
    }

    #[test]
    fn json_only_directive_describes_canonical_schema() {
        let directive = json_only_directive();
        assert!(
            directive.contains("\"inputs\""),
            "directive must mention inputs"
        );
        assert!(
            directive.contains("\"output\""),
            "directive must mention output"
        );
        // The directive may mention outputRoot only to deprecate it.
        assert!(
            !directive.contains("outputRoot") || directive.to_lowercase().contains("do not use"),
            "directive must not instruct use of outputRoot"
        );
    }
}
