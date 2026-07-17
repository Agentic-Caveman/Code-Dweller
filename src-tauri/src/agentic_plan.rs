//! Agentic plan envelope parsing and semantic validation (Slice B).
//!
//! CAVEMAN produces a `PlanEnvelope` that names intent and relationships but
//! never supplies trusted resolved paths. After schema parsing succeeds, the
//! six semantic checks from `CodeDweller_PlanValidator_Spec.md` run on a
//! normalized working copy. Validation failures are structured `ValidationError`
//! values carrying a stable `code` — never freeform prose. On failure the
//! intake path creates a single non-executable `needs_planning_review` parent
//! (see `task_board::intake_validated_plan`); no repair prompt is fired and no
//! synthesized fallback work is created here.

use crate::agentic_types::CompletionCriteria;
use serde::{Deserialize, Serialize};
use serde::de::Error as DeError;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// PlanEnvelope wire types
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Canonical authored input/output types (WS1)
// ---------------------------------------------------------------------------

/// Closed set of authored input kinds. Each kind maps to a specific resolver
/// path and real tool — no freeform scope strings. Back-compat ingest of old
/// `SourceInputName` shapes happens in the normalization layer (agentic_planner.rs)
/// before these types are deserialized.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputSpec {
    FileRead {
        path: String,
    },
    CodebaseSearch {
        #[serde(default)]
        root: Option<String>,
        query: String,
    },
    WebSearch {
        query: String,
    },
    Dependency {
        #[serde(rename = "fromPhase")]
        from_phase: String,
        deliverable: String,
    },
    ExternalRead {
        path: String,
        #[serde(rename = "grantRequired", default)]
        grant_required: bool,
    },
}

/// Where a task's artifacts land. Authored by the planner; the backend derives
/// `ResolvedOutputRoot` from this — never the reverse.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    TheCave,
    SourceRootWrite,
    None,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputSpec {
    pub kind: OutputKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// PlanEnvelope wire types
// ---------------------------------------------------------------------------

/// The full plan CAVEMAN emits. Serde-compatible with the `PlanEnvelope` wire
/// shape in `AgenticFlow_Integrated_Spec_v2.md`.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlanEnvelope {
    #[serde(default)]
    pub user_request: String,
    #[serde(default)]
    pub intent_summary: String,
    #[serde(default)]
    pub parent_completion_criteria: CompletionCriteria,
    #[serde(default)]
    pub phases: Vec<PhasePlan>,
    #[serde(default)]
    pub expected_deliverables: Vec<DeliverableSpec>,
    #[serde(default)]
    pub user_facing_start_summary: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PhasePlan {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_dependencies")]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub completion_criteria: CompletionCriteria,
    #[serde(default)]
    pub tasks: Vec<TaskPlan>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskPlan {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub title: String,
    /// Captured ONLY to reject it (spec G3). Plan tasks never declare a
    /// worker: the soul is derived from the declared evidence kinds and the
    /// output kind against `SOUL_CAPABILITY_MATRIX`. A model-emitted `soul`
    /// is invalid structured output (`DECLARED_SOUL`), never a hint. The field
    /// round-trips on serialization so repair prompts echo exactly what the
    /// model wrote; the backend itself never authors it.
    #[serde(default, rename = "soul", skip_serializing_if = "Option::is_none")]
    pub declared_soul: Option<String>,
    #[serde(default)]
    pub completion_criteria: CompletionCriteria,
    /// Canonical authored inputs (WS1). Old `sourceInputs`/`dependencyInputs`
    /// are translated into this field by the normalization layer before deserialization.
    #[serde(default)]
    pub inputs: Vec<InputSpec>,
    /// Canonical authored output (WS1). Old `outputRoot` is translated into
    /// this field by the normalization layer before deserialization.
    #[serde(default)]
    pub output: Option<OutputSpec>,
    #[serde(default)]
    pub expected_deliverables: Vec<DeliverableSpec>,
    #[serde(default)]
    pub evidence_requirements: Vec<EvidenceRequirement>,
}

/// Compatibility normalization for plans authored before stable task node ids
/// were part of the wire contract. New review edits are validated as-authored;
/// only legacy planner intake calls this helper.
pub fn ensure_stable_task_ids(plan: &mut PlanEnvelope) {
    for phase in &mut plan.phases {
        let phase_id = phase.id.trim();
        for (position, task) in phase.tasks.iter_mut().enumerate() {
            if task.id.trim().is_empty() {
                task.id = format!("{phase_id}_task_{}", position + 1);
            }
        }
    }
}

/// Canonical dependency arrays with compatibility ingest for pre-DAG plans.
/// Serialization is always the canonical array shape.
fn deserialize_dependencies<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Null => Ok(Vec::new()),
        Value::String(value) => Ok((!value.trim().is_empty()).then_some(value).into_iter().collect()),
        Value::Array(values) => values
            .into_iter()
            .map(|value| match value {
                Value::String(value) => Ok(value),
                other => Err(D::Error::custom(format!(
                    "dependsOn entries must be strings, got {other}"
                ))),
            })
            .collect(),
        other => Err(D::Error::custom(format!(
            "dependsOn must be an array, string, or null, got {other}"
        ))),
    }
}

pub fn deterministic_task_title(description: &str) -> String {
    let compact = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let first_sentence = compact
        .split(['.', '!', '?'])
        .next()
        .unwrap_or(compact.as_str())
        .trim();
    let source = if first_sentence.is_empty() {
        compact.as_str()
    } else {
        first_sentence
    };
    let mut title = source.chars().take(72).collect::<String>();
    if source.chars().count() > 72 {
        if let Some(boundary) = title.rfind(' ') {
            title.truncate(boundary);
        }
    }
    let title = title.trim().to_string();
    if title.is_empty() {
        "Untitled task".to_string()
    } else {
        title
    }
}

pub fn task_title(plan: &TaskPlan) -> String {
    let title = plan.title.trim();
    if title.is_empty() {
        deterministic_task_title(&plan.description)
    } else {
        title.to_string()
    }
}

fn invalid_authored_title(title: &str) -> bool {
    let compact = title.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.chars().count() > 72
        || matches!(
            compact.to_ascii_lowercase().as_str(),
            "task" | "implement task" | "new task"
        )
}

/// A read-from location named by CAVEMAN. The system resolves it against disk
/// truth at intake (see `path_resolution`); the model never supplies a trusted
/// resolved path.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceInputName {
    Path { named: String },
    Search { scope: String },
}

/// A prior task's artifact this task depends on. A relationship at plan time;
/// resolved from accepted reality only after the producer completes.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyInputName {
    pub from_phase: String,
    pub deliverable: String,
}

/// What a task is expected to produce. `path` is absent for non-file
/// deliverables such as an `observed_schema`.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeliverableSpec {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A declared evidence requirement carried into intake as an `EvidenceCheck`.
/// Fields are lenient so a partially-specified requirement still parses.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceRequirement {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default, rename = "type")]
    pub requirement_type: Option<String>,
    #[serde(default)]
    pub checks: Option<String>,
    /// Evidence-kind tag (spec G3): file_artifact | command_output |
    /// browser_observation | web_citation | inline_analysis. Staffing and
    /// review scope derive from this tag; absent/unknown → unspecified.
    #[serde(default)]
    pub kind: Option<String>,
}

// ---------------------------------------------------------------------------
// Validation result types
// ---------------------------------------------------------------------------

/// A structured semantic-validation failure. The `code` tag is stable and is
/// what tests and the `planSurface` payload assert against — never the prose.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ValidationError {
    #[serde(rename_all = "camelCase")]
    DanglingDependency {
        phase_id: String,
        depends_on: String,
    },
    #[serde(rename_all = "camelCase")]
    SelfDependency { phase_id: String },
    #[serde(rename_all = "camelCase")]
    DuplicateDependency {
        phase_id: String,
        depends_on: String,
    },
    #[serde(rename_all = "camelCase")]
    InvalidPhaseOrder {
        phase_id: String,
        depends_on: String,
    },
    #[serde(rename_all = "camelCase")]
    InvalidPhaseIdentity { phase_id: String },
    #[serde(rename_all = "camelCase")]
    InvalidTaskIdentity {
        phase_id: String,
        task_id: String,
    },
    #[serde(rename_all = "camelCase")]
    DuplicateTaskId { task_id: String },
    #[serde(rename_all = "camelCase")]
    MissingCompletionCriteria {
        phase_id: String,
        task_description: String,
    },
    #[serde(rename_all = "camelCase")]
    InvalidTaskTitle {
        phase_id: String,
        task_description: String,
        title: String,
    },
    /// The model declared a task-level `soul`. Plan tasks never declare a
    /// worker (spec G3) — the soul is derived from evidence kinds + output
    /// kind. `soul` carries the value exactly as emitted, for the repair delta.
    #[serde(rename_all = "camelCase")]
    DeclaredSoul {
        phase_id: String,
        task_description: String,
        soul: String,
    },
    /// A task declared no usable evidence kinds: `evidenceRequirements` is
    /// absent/empty, or an entry lacks a valid `kind`. There is no fallback —
    /// this is invalid structured output. `invalid_kinds` holds any kind
    /// strings the model DID emit that are not in the closed enum, exactly as
    /// written (empty when the declaration was simply absent).
    #[serde(rename_all = "camelCase")]
    MissingEvidenceKinds {
        phase_id: String,
        task_description: String,
        invalid_kinds: Vec<String>,
    },
    /// No single worker soul serves the union of the task's declared evidence
    /// kinds and its output kind. The resolution is splitting the task — never
    /// a partially-capable soul, never a tool grant. `declared_kinds` quotes
    /// the kind strings exactly as the model emitted them; `output_kind` is
    /// present only when the model emitted an output.
    #[serde(rename_all = "camelCase")]
    UnsatisfiableEvidenceKinds {
        phase_id: String,
        task_description: String,
        declared_kinds: Vec<String>,
        output_kind: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    CircularDependency { cycle: Vec<String> },
    #[serde(rename_all = "camelCase")]
    DuplicatePhaseId { phase_id: String },
    #[serde(rename_all = "camelCase")]
    EmptyNonDependentPhase { phase_id: String },
    // --- WS3 plan-preflight codes (repairable R1) ---
    /// A task's authored input kind or output mode is not permitted for its
    /// assigned soul (checked against the WS2 soul capability matrix). `reason`
    /// carries the deterministic, soul-specific repair instruction.
    #[serde(rename_all = "camelCase")]
    CapabilityMismatch {
        phase_id: String,
        task_description: String,
        reason: String,
    },
    /// An executable task has no usable authored input and is not an explicit
    /// coordination-only task (`output.kind: "none"`).
    #[serde(rename_all = "camelCase")]
    EmptyInputs {
        phase_id: String,
        task_description: String,
    },
    /// A dependency input references a deliverable that no task in the named
    /// producing phase declares (or the phase cannot supply it). Authored-graph
    /// check only — runtime artifacts are not inspected here.
    #[serde(rename_all = "camelCase")]
    DanglingDeliverable {
        phase_id: String,
        task_description: String,
        from_phase: String,
        deliverable: String,
    },
    #[serde(rename_all = "camelCase")]
    IncompatibleDependencyContract {
        phase_id: String,
        task_description: String,
        from_phase: String,
    },
    // --- Filesystem preflight codes (repairable R1) ---
    #[serde(rename_all = "camelCase")]
    SourceInputMissing {
        phase_id: String,
        task_description: String,
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    SourceInputUnreadable {
        phase_id: String,
        task_description: String,
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    SourceOutsideApprovedRoot {
        phase_id: String,
        task_description: String,
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    OutputOutsideApprovedRoot {
        phase_id: String,
        task_description: String,
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    OutputFileCannotContainDeliverable {
        phase_id: String,
        task_description: String,
        path: String,
        deliverable: String,
    },
}

impl ValidationError {
    /// Stable error code string. Mirrors the serde tag; used for the
    /// `validationCodes[]` payload and test assertions.
    pub fn code(&self) -> &'static str {
        match self {
            ValidationError::DanglingDependency { .. } => "DANGLING_DEPENDENCY",
            ValidationError::SelfDependency { .. } => "SELF_DEPENDENCY",
            ValidationError::DuplicateDependency { .. } => "DUPLICATE_DEPENDENCY",
            ValidationError::InvalidPhaseOrder { .. } => "INVALID_PHASE_ORDER",
            ValidationError::InvalidPhaseIdentity { .. } => "INVALID_PHASE_IDENTITY",
            ValidationError::InvalidTaskIdentity { .. } => "INVALID_TASK_IDENTITY",
            ValidationError::DuplicateTaskId { .. } => "DUPLICATE_TASK_ID",
            ValidationError::MissingCompletionCriteria { .. } => "MISSING_COMPLETION_CRITERIA",
            ValidationError::InvalidTaskTitle { .. } => "INVALID_TASK_TITLE",
            ValidationError::DeclaredSoul { .. } => "DECLARED_SOUL",
            ValidationError::MissingEvidenceKinds { .. } => "MISSING_EVIDENCE_KINDS",
            ValidationError::UnsatisfiableEvidenceKinds { .. } => "UNSATISFIABLE_EVIDENCE_KINDS",
            ValidationError::CircularDependency { .. } => "CIRCULAR_DEPENDENCY",
            ValidationError::DuplicatePhaseId { .. } => "DUPLICATE_PHASE_ID",
            ValidationError::EmptyNonDependentPhase { .. } => "EMPTY_NON_DEPENDENT_PHASE",
            ValidationError::CapabilityMismatch { .. } => "CAPABILITY_MISMATCH",
            ValidationError::EmptyInputs { .. } => "EMPTY_INPUTS",
            ValidationError::DanglingDeliverable { .. } => "DANGLING_DELIVERABLE",
            ValidationError::IncompatibleDependencyContract { .. } => {
                "INCOMPATIBLE_DEPENDENCY_CONTRACT"
            }
            ValidationError::SourceInputMissing { .. } => "source_input_missing",
            ValidationError::SourceInputUnreadable { .. } => "source_input_unreadable",
            ValidationError::SourceOutsideApprovedRoot { .. } => "source_outside_approved_root",
            ValidationError::OutputOutsideApprovedRoot { .. } => "output_outside_approved_root",
            ValidationError::OutputFileCannotContainDeliverable { .. } => {
                "output_file_cannot_contain_deliverable"
            }
        }
    }
}

/// The closed evidence-kind enum, spelled once for repair messages.
const EVIDENCE_KIND_VALUES: &str =
    "file_artifact, command_output, browser_observation, web_citation, inline_analysis";

/// "a", "a and b", "a, b, and c" — the declared kinds exactly as emitted.
fn join_kind_list(kinds: &[String]) -> String {
    match kinds {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

/// Localized, human-readable explanation for one validation error, including
/// the fix the planner should apply. Port of Electron's
/// `validationErrorToMessage` — used in the repair prompt and the planSurface
/// failure payloads so failures are never bare codes.
pub(crate) fn validation_error_message(error: &ValidationError) -> String {
    match error {
        ValidationError::DanglingDependency { phase_id, depends_on } => format!(
            "{phase_id} has dependsOn \"{depends_on}\" but no phase with that id exists in the plan.\n    Fix: either add a phase with id \"{depends_on}\", or correct the dependsOn value to reference an existing phase id."
        ),
        ValidationError::SelfDependency { phase_id } => format!(
            "{phase_id} depends on itself.\n    Fix: remove {phase_id} from its dependsOn array."
        ),
        ValidationError::DuplicateDependency { phase_id, depends_on } => format!(
            "{phase_id} lists dependency \"{depends_on}\" more than once.\n    Fix: keep one dependency edge."
        ),
        ValidationError::InvalidPhaseOrder { phase_id, depends_on } => format!(
            "{phase_id} is positioned before required predecessor {depends_on}.\n    Fix: move {depends_on} before {phase_id}, or remove the dependency."
        ),
        ValidationError::InvalidPhaseIdentity { phase_id } => format!(
            "phase id \"{phase_id}\" is invalid.\n    Fix: use a stable id beginning with a letter and containing only letters, digits, '-' or '_'."
        ),
        ValidationError::InvalidTaskIdentity { phase_id, task_id } => format!(
            "task id \"{task_id}\" in {phase_id} is invalid.\n    Fix: use a stable id beginning with a letter and containing only letters, digits, '-' or '_'."
        ),
        ValidationError::DuplicateTaskId { task_id } => format!(
            "task id \"{task_id}\" appears more than once.\n    Fix: give every task a unique stable id."
        ),
        ValidationError::MissingCompletionCriteria { phase_id, task_description } => format!(
            "task \"{task_description}\" in {phase_id} has no completionCriteria.\n    Fix: add a specific, measurable completionCriteria string to that task."
        ),
        ValidationError::InvalidTaskTitle { phase_id, task_description, title } => format!(
            "task \"{task_description}\" in {phase_id} has invalid title \"{title}\".\n    Fix: add a specific title of at most 72 characters after description and before completionCriteria; do not use generic placeholders such as Task, Implement Task, or New Task."
        ),
        ValidationError::DeclaredSoul { phase_id, task_description, soul } => format!(
            "task \"{task_description}\" in {phase_id} declares soul \"{soul}\".\n    Fix: remove the \"soul\" field — plan tasks never declare a worker. The worker is derived from the task's declared evidence kinds and output kind."
        ),
        ValidationError::MissingEvidenceKinds { phase_id, task_description, invalid_kinds } => {
            if invalid_kinds.is_empty() {
                format!(
                    "task \"{task_description}\" in {phase_id} does not declare evidence kinds.\n    Fix: give the task an evidenceRequirements array in which every entry declares \"kind\": one of {EVIDENCE_KIND_VALUES}. The worker is derived from these declared kinds."
                )
            } else {
                let quoted = invalid_kinds
                    .iter()
                    .map(|kind| format!("\"{kind}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "task \"{task_description}\" in {phase_id} declares evidence kind(s) {quoted}, which are not valid evidence kinds.\n    Fix: every evidenceRequirements entry must declare \"kind\": one of {EVIDENCE_KIND_VALUES}."
                )
            }
        }
        ValidationError::UnsatisfiableEvidenceKinds { phase_id, task_description, declared_kinds, output_kind } => {
            let kinds_list = join_kind_list(declared_kinds);
            let parsed: Vec<crate::agentic_types::EvidenceKind> = declared_kinds
                .iter()
                .filter_map(|kind| crate::agentic_types::EvidenceKind::parse(kind))
                .collect();
            let kinds_alone_satisfiable =
                crate::soul_capability_matrix::soul_for_evidence_kinds(&parsed).is_some();
            if !kinds_alone_satisfiable {
                let serves = if declared_kinds.len() == 2 { "both" } else { "all of them" };
                format!(
                    "task \"{task_description}\" in {phase_id} declares evidence kinds {kinds_list}; no worker serves {serves}; split the work into dependent tasks.\n    Fix: split into dependent tasks so each task declares only evidence kinds one worker can serve. A later task can consume an earlier task's deliverable through a dependency input."
                )
            } else if let Some(output_kind) = output_kind {
                format!(
                    "task \"{task_description}\" in {phase_id} declares evidence kinds {kinds_list} with output.kind \"{output_kind}\"; no worker serves that combination.\n    Fix: change output.kind to one a capable worker allows, or split the work into dependent tasks."
                )
            } else {
                format!(
                    "task \"{task_description}\" in {phase_id} declares evidence kinds {kinds_list} and no output; a task without an output defaults to an artifact output, which no worker can serve together with those evidence kinds.\n    Fix: declare output {{ \"kind\": \"none\" }} for observation-only work, or split the work into dependent tasks."
                )
            }
        }
        ValidationError::CircularDependency { cycle } => format!(
            "phase dependency cycle detected: {}.\n    Fix: remove or correct one dependsOn value so phases do not depend on themselves directly or transitively.",
            cycle.join(" -> ")
        ),
        ValidationError::DuplicatePhaseId { phase_id } => format!(
            "phase id \"{phase_id}\" appears more than once.\n    Fix: rename duplicate phase ids and update dependsOn references to match."
        ),
        ValidationError::EmptyNonDependentPhase { phase_id } => format!(
            "{phase_id} has dependsOn null or empty and no tasks.\n    Fix: add at least one task, or make it depend on another phase if it is intended to be populated dynamically."
        ),
        ValidationError::CapabilityMismatch { phase_id, task_description, reason } => format!(
            "task \"{task_description}\" in {phase_id} cannot run with the worker derived from its declared evidence kinds.\n    {reason}"
        ),
        ValidationError::EmptyInputs { phase_id, task_description } => format!(
            "task \"{task_description}\" in {phase_id} has no usable inputs.\n    Fix: add at least one input (file_read or codebase_search), or add a dependency input from a prior phase. Only a genuinely artifact-free task may instead declare output.kind \"none\" to mark itself coordination-only."
        ),
        ValidationError::DanglingDeliverable { phase_id, task_description, from_phase, deliverable } => format!(
            "task \"{task_description}\" in {phase_id} depends on deliverable \"{deliverable}\" from {from_phase}, but no task in {from_phase} declares it.\n    Fix: declare \"{deliverable}\" as an output deliverable of a task in {from_phase}, or correct the dependency reference."
        ),
        ValidationError::IncompatibleDependencyContract { phase_id, task_description, from_phase } => format!(
            "task \"{task_description}\" in {phase_id} consumes an output from {from_phase}, but {from_phase} is not in the phase dependsOn array.\n    Fix: add {from_phase} to {phase_id}.dependsOn or remove the dependency input."
        ),
        ValidationError::SourceInputMissing { phase_id, task_description, path } => format!(
            "task \"{task_description}\" in {phase_id} names file_read path \"{path}\", but that source input does not exist.\n    Fix: replace \"{path}\" with the exact path of an existing source input, or remove that input if it is not needed."
        ),
        ValidationError::SourceInputUnreadable { phase_id, task_description, path } => format!(
            "task \"{task_description}\" in {phase_id} names file_read path \"{path}\", but that source input is not readable.\n    Fix: replace \"{path}\" with the exact path of a readable source input."
        ),
        ValidationError::SourceOutsideApprovedRoot { phase_id, task_description, path } => format!(
            "task \"{task_description}\" in {phase_id} names file_read path \"{path}\", but that source input is outside every approved root.\n    Fix: replace \"{path}\" with a source path inside the project source root or artifact workspace."
        ),
        ValidationError::OutputOutsideApprovedRoot { phase_id, task_description, path } => format!(
            "task \"{task_description}\" in {phase_id} names output path \"{path}\", but that output is outside every approved root.\n    Fix: replace \"{path}\" with an output inside the project source root or artifact workspace."
        ),
        ValidationError::OutputFileCannotContainDeliverable { phase_id, task_description, path, deliverable } => format!(
            "task \"{task_description}\" in {phase_id} names existing file \"{path}\" as its output root but also declares child deliverable \"{deliverable}\".\n    Fix: either make \"{path}\" the deliverable itself, or change output.path to its containing directory."
        ),
    }
}

/// All errors joined into one localized summary block.
pub(crate) fn validation_summary(errors: &[ValidationError]) -> String {
    errors
        .iter()
        .map(validation_error_message)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Result of `validate_plan`. `{ valid: true }` or `{ valid: false, errors }`,
/// matching the spec's discriminated union.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationResult {
    pub valid: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ValidationError>,
}

impl ValidationResult {
    pub fn valid() -> Self {
        Self {
            valid: true,
            errors: Vec::new(),
        }
    }

    pub fn invalid(errors: Vec<ValidationError>) -> Self {
        Self {
            valid: false,
            errors,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.valid
    }

    /// Convenience for the `validationCodes[]` payload.
    pub fn codes(&self) -> Vec<String> {
        self.errors.iter().map(|e| e.code().to_string()).collect()
    }
}

// ---------------------------------------------------------------------------
// Normalization + validation
// ---------------------------------------------------------------------------

/// A phase reduced to the fields validation operates on, with IDs and
/// `dependsOn` whitespace-trimmed. The working copy never mutates the authored
/// plan (storage keeps the original — Resolution: graph normalization §).
struct NormalizedPhase {
    id: String,
    depends_on: Vec<String>,
    has_tasks: bool,
}

fn normalize_phase(phase: &PhasePlan) -> NormalizedPhase {
    let depends_on = phase
        .depends_on
        .iter()
        .map(|dependency| dependency.trim().to_string())
        .filter(|dependency| !dependency.is_empty())
        .collect();
    NormalizedPhase {
        id: phase.id.trim().to_string(),
        depends_on,
        has_tasks: !phase.tasks.is_empty(),
    }
}

/// A task's completion criteria is considered present when its `summary` is a
/// non-empty string after trimming. Schema parsing already guarantees the
/// object exists; this catches the empty/absent prose case.
fn has_completion_criteria(criteria: &CompletionCriteria) -> bool {
    !criteria.summary.trim().is_empty()
}

fn task_has_deliverable_truth_condition(task: &TaskPlan) -> bool {
    task.expected_deliverables.iter().any(|deliverable| {
        !deliverable.id.trim().is_empty()
            || deliverable
                .path
                .as_deref()
                .is_some_and(|path| !path.trim().is_empty())
    }) || task.output.as_ref().is_some_and(|output| {
        output.kind == OutputKind::SourceRootWrite
            && output
                .path
                .as_deref()
                .is_some_and(|path| !path.trim().is_empty())
            || output
                .deliverables
                .iter()
                .any(|deliverable| !deliverable.trim().is_empty())
    })
}

fn task_requires_deliverable_truth_condition(task: &TaskPlan) -> bool {
    matches!(
        task.output.as_ref().map(|output| &output.kind),
        Some(OutputKind::TheCave | OutputKind::SourceRootWrite)
    )
}

fn valid_node_id(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value.len() > 96 {
        return false;
    }
    let mut chars = value.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
        })
}

/// Run the six semantic checks on a normalized working copy and return a
/// structured result. Souls are never validated against an allowlist here —
/// plan tasks may not declare a soul at all (`DECLARED_SOUL`); the worker is
/// derived later from the declared evidence kinds (see `resolve_plan_souls`).
pub fn validate_plan(plan: &PlanEnvelope) -> ValidationResult {
    let mut errors: Vec<ValidationError> = Vec::new();

    let normalized: Vec<NormalizedPhase> = plan.phases.iter().map(normalize_phase).collect();

    // Check 5 — Duplicate phase IDs.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut phase_ids: HashSet<String> = HashSet::new();
    for phase in &normalized {
        if !valid_node_id(&phase.id) {
            errors.push(ValidationError::InvalidPhaseIdentity {
                phase_id: phase.id.clone(),
            });
        }
        phase_ids.insert(phase.id.clone());
        if !seen.insert(phase.id.as_str()) {
            errors.push(ValidationError::DuplicatePhaseId {
                phase_id: phase.id.clone(),
            });
        }
    }

    // Check 1 — Dangling dependsOn references.
    let phase_positions: HashMap<&str, usize> = normalized
        .iter()
        .enumerate()
        .map(|(position, phase)| (phase.id.as_str(), position))
        .collect();
    for (position, phase) in normalized.iter().enumerate() {
        let mut seen_dependencies = HashSet::new();
        for dep in &phase.depends_on {
            if !phase_ids.contains(dep) {
                errors.push(ValidationError::DanglingDependency {
                    phase_id: phase.id.clone(),
                    depends_on: dep.clone(),
                });
            }
            if dep == &phase.id {
                errors.push(ValidationError::SelfDependency {
                    phase_id: phase.id.clone(),
                });
            }
            if !seen_dependencies.insert(dep.as_str()) {
                errors.push(ValidationError::DuplicateDependency {
                    phase_id: phase.id.clone(),
                    depends_on: dep.clone(),
                });
            }
            if dep != &phase.id
                && phase_positions
                    .get(dep.as_str())
                    .is_some_and(|dependency_position| *dependency_position >= position)
            {
                errors.push(ValidationError::InvalidPhaseOrder {
                    phase_id: phase.id.clone(),
                    depends_on: dep.clone(),
                });
            }
        }
    }

    // Check 6 — Empty tasks on a non-dependent phase.
    for phase in &normalized {
        if phase.depends_on.is_empty() && !phase.has_tasks {
            errors.push(ValidationError::EmptyNonDependentPhase {
                phase_id: phase.id.clone(),
            });
        }
    }

    // Checks 2 & 3 — completion criteria + no declared soul, per task.
    let mut seen_task_ids = HashSet::new();
    for (phase, raw) in normalized.iter().zip(plan.phases.iter()) {
        for task in &raw.tasks {
            let task_id = task.id.trim();
            if !valid_node_id(task_id) {
                errors.push(ValidationError::InvalidTaskIdentity {
                    phase_id: phase.id.clone(),
                    task_id: task_id.to_string(),
                });
            } else if !seen_task_ids.insert(task_id) {
                errors.push(ValidationError::DuplicateTaskId {
                    task_id: task_id.to_string(),
                });
            }
            if !task.title.trim().is_empty() && invalid_authored_title(&task.title) {
                errors.push(ValidationError::InvalidTaskTitle {
                    phase_id: phase.id.clone(),
                    task_description: task.description.clone(),
                    title: task.title.trim().to_string(),
                });
            }
            if !has_completion_criteria(&task.completion_criteria)
                || (task_requires_deliverable_truth_condition(task)
                    && !task_has_deliverable_truth_condition(task))
            {
                errors.push(ValidationError::MissingCompletionCriteria {
                    phase_id: phase.id.clone(),
                    task_description: task.description.clone(),
                });
            }
            // Spec G3: a task-level soul is invalid structured output. The
            // emitted value is quoted verbatim; it is never used as a hint and
            // never silently dropped.
            if let Some(declared) = task.declared_soul.as_deref() {
                errors.push(ValidationError::DeclaredSoul {
                    phase_id: phase.id.clone(),
                    task_description: task.description.clone(),
                    soul: declared.to_string(),
                });
            }
        }
    }

    // Check 4 — Circular dependencies across the fan-in graph.
    for cycle in detect_cycles(&normalized, &phase_ids) {
        errors.push(ValidationError::CircularDependency { cycle });
    }

    if errors.is_empty() {
        ValidationResult::valid()
    } else {
        ValidationResult::invalid(errors)
    }
}

// ---------------------------------------------------------------------------
// WS3 — Plan preflight (capability + input/deliverable authored-graph checks)
//
// A NAMED stage that runs AFTER parser/graph validation (`validate_plan`) and
// BEFORE task materialization. It validates the AUTHORED plan only against the
// WS2 soul capability matrix and the authored deliverable graph. It never
// resolves runtime grants, allocates output roots, mutates readiness, creates
// board states, or spawns workers. Its failures are repairable R1 errors
// (`CAPABILITY_MISMATCH`, `EMPTY_INPUTS`, `DANGLING_DELIVERABLE`) each carrying
// a deterministic repair instruction via `validation_error_message`.
// ---------------------------------------------------------------------------

/// Stable kind string for an authored input (mirrors the serde `kind` tag and
/// the soul matrix `allowed_input_kinds` strings).
fn input_kind_str(input: &InputSpec) -> &'static str {
    match input {
        InputSpec::FileRead { .. } => "file_read",
        InputSpec::CodebaseSearch { .. } => "codebase_search",
        InputSpec::WebSearch { .. } => "web_search",
        InputSpec::Dependency { .. } => "dependency",
        InputSpec::ExternalRead { .. } => "external_read",
    }
}

/// Stable kind string for an authored output mode (mirrors the matrix
/// `allowed_output_kinds` strings).
fn output_kind_str(kind: &OutputKind) -> &'static str {
    match kind {
        OutputKind::TheCave => "the_cave",
        OutputKind::SourceRootWrite => "source_root_write",
        OutputKind::None => "none",
    }
}

/// Whether an authored input is structurally complete enough to count as a real
/// input. Authored-shape check only — no disk access, no path resolution. A
/// malformed input (e.g. an `external_read` or `file_read` with an empty path,
/// or a `dependency` missing its phase/deliverable) does not count, so a task
/// whose only input is malformed fails `EMPTY_INPUTS`.
fn input_is_structurally_valid(input: &InputSpec) -> bool {
    match input {
        InputSpec::FileRead { path } => !path.trim().is_empty(),
        InputSpec::CodebaseSearch { query, .. } => !query.trim().is_empty(),
        InputSpec::WebSearch { query } => !query.trim().is_empty(),
        InputSpec::Dependency {
            from_phase,
            deliverable,
        } => !from_phase.trim().is_empty() && !deliverable.trim().is_empty(),
        InputSpec::ExternalRead { path, .. } => !path.trim().is_empty(),
    }
}

/// Deterministic repair instruction for an input kind the DERIVED worker
/// cannot use. The instruction speaks in declarations the model owns (evidence
/// kinds, inputs) — never "assign a different soul", which is no longer a
/// field the model can write.
fn capability_input_reason(kind: &str) -> String {
    match kind {
        "web_search" => "Fix: input kind web_search requires a worker with a granted web tool, but the task's declared evidence kinds derive a worker without one. Declare a web_citation evidence requirement for the web-sourced claims, or remove the web_search input.".to_string(),
        other => format!(
            "Fix: input kind {other} is not available to the worker derived from this task's declared evidence kinds. Align the inputs with the declared evidence kinds, or split the work into dependent tasks."
        ),
    }
}

// ---------------------------------------------------------------------------
// G3 — Soul derivation. The model declares evidence kinds (closed enum) and an
// output kind; the backend derives the worker soul from that declaration via
// the canonical matrix resolver. There is exactly one assignment path:
//
//   model-declared evidence kinds
//   → capability-matrix derivation      (resolve_task_soul)
//   → validation                        (plan_preflight / validate_and_preflight)
//   → accepted resolved plan            (resolve_validated_plan)
//   → materialization                   (task_board::build_subtask, which only
//                                        stamps the already-derived soul)
//
// No stage reads a model-declared soul (that is DECLARED_SOUL, rejected in
// validate_plan), no stage mutates the evidence declaration, and no stage
// picks a partially-capable soul for an unsatisfiable union.
// ---------------------------------------------------------------------------

/// A plan task paired with the soul derived for it by the canonical resolver.
/// Produced ONLY by `resolve_plan_souls`; materialization consumes this type
/// so an unresolved task cannot reach the board by construction.
pub struct ResolvedTaskPlan<'a> {
    pub plan: &'a TaskPlan,
    /// Derived worker soul — a `SOUL_CAPABILITY_MATRIX` id.
    pub soul: &'static str,
}

pub struct ResolvedPhasePlan<'a> {
    pub plan: &'a PhasePlan,
    pub tasks: Vec<ResolvedTaskPlan<'a>>,
}

/// A plan whose every task carries its derived soul. The evidence
/// declarations are untouched — resolution reads them, never edits them.
pub struct ResolvedPlan<'a> {
    pub phases: Vec<ResolvedPhasePlan<'a>>,
}

/// Effective output kind for derivation: the authored kind, or the same
/// the_cave default that materialization applies when `output` is omitted
/// (`task_board::default_omitted_output_for_task`). Derivation and
/// materialization must agree on output semantics or the derived soul could
/// be incapable of the root it is later given.
fn effective_output_kind(task: &TaskPlan) -> &'static str {
    task.output
        .as_ref()
        .map(|output| output_kind_str(&output.kind))
        .unwrap_or("the_cave")
}

/// Read the task's declared evidence kinds, exactly as emitted. Ok carries
/// `(parsed kind, emitted string)` pairs deduplicated by parsed kind. Err
/// means the declaration is missing or malformed and carries every emitted
/// kind string that failed to parse (empty when the declaration was absent).
/// This function only READS the declaration — nothing is inferred from prose
/// and nothing is added or dropped.
fn declared_evidence_kinds(
    task: &TaskPlan,
) -> Result<Vec<(crate::agentic_types::EvidenceKind, String)>, Vec<String>> {
    let mut kinds: Vec<(crate::agentic_types::EvidenceKind, String)> = Vec::new();
    let mut invalid: Vec<String> = Vec::new();
    let mut missing = false;
    for requirement in &task.evidence_requirements {
        match requirement.kind.as_deref() {
            Some(raw) => match crate::agentic_types::EvidenceKind::parse(raw) {
                Some(kind) => {
                    if !kinds.iter().any(|(existing, _)| *existing == kind) {
                        kinds.push((kind, raw.to_string()));
                    }
                }
                None => invalid.push(raw.to_string()),
            },
            None => missing = true,
        }
    }
    if kinds.is_empty() || missing || !invalid.is_empty() {
        return Err(invalid);
    }
    Ok(kinds)
}

/// Canonical per-task resolution: declared evidence kinds + output kind →
/// derived soul, via `soul_capability_matrix::soul_for_task_requirements`.
/// Errors are the structured validation deltas the repair loop sends back —
/// they quote only fields the model emitted.
fn resolve_task_soul(phase_id: &str, task: &TaskPlan) -> Result<&'static str, ValidationError> {
    let task_description = task.description.trim().to_string();
    let declared = declared_evidence_kinds(task).map_err(|invalid_kinds| {
        ValidationError::MissingEvidenceKinds {
            phase_id: phase_id.to_string(),
            task_description: task_description.clone(),
            invalid_kinds,
        }
    })?;
    let kinds: Vec<crate::agentic_types::EvidenceKind> =
        declared.iter().map(|(kind, _)| *kind).collect();
    crate::soul_capability_matrix::soul_for_task_requirements(&kinds, effective_output_kind(task))
        .ok_or_else(|| ValidationError::UnsatisfiableEvidenceKinds {
            phase_id: phase_id.to_string(),
            task_description,
            declared_kinds: declared.iter().map(|(_, raw)| raw.clone()).collect(),
            output_kind: task
                .output
                .as_ref()
                .map(|output| output_kind_str(&output.kind).to_string()),
        })
}

/// Derive a soul for every task in the plan. Pure lookup — the evidence
/// declarations pass through unchanged. Err returns every task's resolution
/// failure so the repair delta covers the whole plan in one round.
pub fn resolve_plan_souls(plan: &PlanEnvelope) -> Result<ResolvedPlan<'_>, Vec<ValidationError>> {
    let mut errors: Vec<ValidationError> = Vec::new();
    let mut phases: Vec<ResolvedPhasePlan<'_>> = Vec::new();
    for phase in &plan.phases {
        let phase_id = phase.id.trim().to_string();
        let mut tasks: Vec<ResolvedTaskPlan<'_>> = Vec::new();
        for task in &phase.tasks {
            match resolve_task_soul(&phase_id, task) {
                Ok(soul) => tasks.push(ResolvedTaskPlan { plan: task, soul }),
                Err(error) => errors.push(error),
            }
        }
        phases.push(ResolvedPhasePlan { plan: phase, tasks });
    }
    if errors.is_empty() {
        Ok(ResolvedPlan { phases })
    } else {
        Err(errors)
    }
}

/// Run plan preflight on an already-parsed, schema-valid plan. Returns a
/// `ValidationResult` whose errors are the WS3/G3 repairable codes. Pure: no
/// I/O, no side effects. Soul derivation runs here (spec G3): every task must
/// resolve to a worker soul from its declared evidence kinds + output kind
/// (`MISSING_EVIDENCE_KINDS` / `UNSATISFIABLE_EVIDENCE_KINDS`), and the
/// authored input kinds are then validated against the DERIVED soul's matrix
/// entry (`CAPABILITY_MISMATCH`) — there is no declared soul to validate.
pub fn plan_preflight(plan: &PlanEnvelope) -> ValidationResult {
    use crate::soul_capability_matrix::soul_capability;
    let mut errors: Vec<ValidationError> = Vec::new();

    // Build the authored deliverable index + phase shape for DANGLING_DELIVERABLE.
    let mut all_phase_ids: HashSet<String> = HashSet::new();
    let mut phases_with_tasks: HashSet<String> = HashSet::new();
    let mut declared: HashMap<String, HashSet<String>> = HashMap::new();
    for phase in &plan.phases {
        let pid = phase.id.trim().to_string();
        all_phase_ids.insert(pid.clone());
        if !phase.tasks.is_empty() {
            phases_with_tasks.insert(pid.clone());
        }
        let entry = declared.entry(pid).or_default();
        for task in &phase.tasks {
            if let Some(output) = &task.output {
                for d in &output.deliverables {
                    let d = d.trim();
                    if !d.is_empty() {
                        entry.insert(d.to_string());
                    }
                }
            }
            for d in &task.expected_deliverables {
                let id = d.id.trim();
                if !id.is_empty() {
                    entry.insert(id.to_string());
                }
                if let Some(p) = &d.path {
                    if let Some(name) = p.trim().rsplit(['/', '\\']).next() {
                        let name = name.trim();
                        if !name.is_empty() {
                            entry.insert(name.to_string());
                        }
                    }
                }
            }
        }
    }

    for phase in &plan.phases {
        let phase_id = phase.id.trim().to_string();
        for task in &phase.tasks {
            let task_desc = task.description.trim().to_string();

            // --- EMPTY_INPUTS ---
            // An executable task must have at least one structurally-valid input,
            // unless it is explicitly coordination-only (output.kind == none).
            // A dependency input counts as a valid input, so dependency-only
            // tasks pass here naturally.
            let valid_input_count = task
                .inputs
                .iter()
                .filter(|i| input_is_structurally_valid(i))
                .count();
            let output_is_none = matches!(
                task.output.as_ref().map(|o| &o.kind),
                Some(OutputKind::None)
            );
            if valid_input_count == 0 && !output_is_none {
                errors.push(ValidationError::EmptyInputs {
                    phase_id: phase_id.clone(),
                    task_description: task_desc.clone(),
                });
            }

            // --- G3 soul derivation + capability checks on the DERIVED soul ---
            // Output-kind compatibility is inherent to derivation (the resolver
            // only returns souls whose allowed_output_kinds include the task's
            // effective output kind — source_root_write protection included),
            // so no separate output check exists to disagree with it.
            match resolve_task_soul(&phase_id, task) {
                Err(error) => errors.push(error),
                Ok(soul) => {
                    let cap =
                        soul_capability(soul).expect("derived soul always has a matrix entry");
                    // WS2/§9.1 authoring invariant: the soul's declared scalar
                    // capabilities (source_root_write / may_use_web_search /
                    // may_run_commands / write_scope) must agree with the
                    // canonical closed lists. Developer-facing consistency
                    // guard on the production preflight path (not
                    // user-repairable), so a mis-authored matrix is caught in
                    // dev builds before it ships.
                    debug_assert!(
                        crate::soul_capability_matrix::soul_capability_consistency_error(cap)
                            .is_none(),
                        "soul capability matrix inconsistent: {}",
                        crate::soul_capability_matrix::soul_capability_consistency_error(cap)
                            .unwrap_or_default()
                    );
                    for input in &task.inputs {
                        let kind = input_kind_str(input);
                        if !cap.allowed_input_kinds.contains(&kind) {
                            errors.push(ValidationError::CapabilityMismatch {
                                phase_id: phase_id.clone(),
                                task_description: task_desc.clone(),
                                reason: capability_input_reason(kind),
                            });
                        }
                    }
                }
            }

            // --- DANGLING_DELIVERABLE ---
            for input in &task.inputs {
                if let InputSpec::Dependency {
                    from_phase,
                    deliverable,
                } = input
                {
                    let fp = from_phase.trim();
                    let dv = deliverable.trim();
                    if fp.is_empty() || dv.is_empty() {
                        // Structural; surfaced via EMPTY_INPUTS when it is the
                        // sole input. Not a deliverable-graph error.
                        continue;
                    }
                    if !phase
                        .depends_on
                        .iter()
                        .any(|dependency| dependency.trim() == fp)
                    {
                        errors.push(ValidationError::IncompatibleDependencyContract {
                            phase_id: phase_id.clone(),
                            task_description: task_desc.clone(),
                            from_phase: fp.to_string(),
                        });
                    }
                    let exists = all_phase_ids.contains(fp);
                    let authored = phases_with_tasks.contains(fp);
                    let declared_here = declared.get(fp).is_some_and(|s| s.contains(dv));
                    // Flag only when the named phase cannot supply the
                    // deliverable: it does not exist at all, or it is authored
                    // with tasks none of which declare the deliverable. A
                    // deferred (empty-tasks) phase is populated later — its
                    // deliverables are unknown now, so it is not flagged.
                    if !exists || (authored && !declared_here) {
                        errors.push(ValidationError::DanglingDeliverable {
                            phase_id: phase_id.clone(),
                            task_description: task_desc.clone(),
                            from_phase: fp.to_string(),
                            deliverable: dv.to_string(),
                        });
                    }
                }
            }
        }
    }

    if errors.is_empty() {
        ValidationResult::valid()
    } else {
        ValidationResult::invalid(errors)
    }
}

/// Parser/graph validation followed by plan preflight (which performs soul
/// derivation). Parser errors are returned first (preflight assumes a
/// structurally-sound plan); a structurally-valid plan is then preflighted.
/// This is the single entry the intake/materialization chokepoint and the
/// repair loop call, so both stages' R1 errors are repairable and neither can
/// let a soul/evidence/input/deliverable mistake reach materialization.
pub fn validate_and_preflight(plan: &PlanEnvelope) -> ValidationResult {
    let base = validate_plan(plan);
    if !base.is_valid() {
        return base;
    }
    plan_preflight(plan)
}

/// The single plan-acceptance chokepoint (spec G3 order):
///
///   validate raw schema → derive souls → validate satisfiability/capability
///   → accept resolved plan
///
/// Err carries the full `ValidationResult` for the needs-review/repair paths;
/// Ok is the resolved plan materialization consumes. Because preflight already
/// ran the same canonical resolver, the trailing `resolve_plan_souls` cannot
/// fail — the defensive branch converts a would-be panic into a validation
/// failure.
pub fn resolve_validated_plan(plan: &PlanEnvelope) -> Result<ResolvedPlan<'_>, ValidationResult> {
    let validation = validate_and_preflight(plan);
    if !validation.is_valid() {
        return Err(validation);
    }
    resolve_plan_souls(plan).map_err(ValidationResult::invalid)
}

#[derive(Clone, Copy, PartialEq)]
enum Color {
    White,
    Gray,
    Black,
}

/// Detect dependency cycles in the fan-in phase graph. Dangling edges are
/// ignored here because the dependency validator reports them directly.
fn detect_cycles(phases: &[NormalizedPhase], phase_ids: &HashSet<String>) -> Vec<Vec<String>> {
    let edges: HashMap<&str, Vec<&str>> = phases
        .iter()
        .map(|phase| {
            let dependencies = phase
                .depends_on
                .iter()
                .map(String::as_str)
                .filter(|dependency| phase_ids.contains(*dependency))
                .collect();
            (phase.id.as_str(), dependencies)
        })
        .collect();
    let mut colors: HashMap<&str, Color> = phases
        .iter()
        .map(|phase| (phase.id.as_str(), Color::White))
        .collect();
    let mut cycles: Vec<Vec<String>> = Vec::new();

    fn visit<'a>(
        node: &'a str,
        edges: &HashMap<&'a str, Vec<&'a str>>,
        colors: &mut HashMap<&'a str, Color>,
        stack: &mut Vec<&'a str>,
        cycles: &mut Vec<Vec<String>>,
    ) {
        colors.insert(node, Color::Gray);
        stack.push(node);
        for dependency in edges.get(node).into_iter().flatten() {
            match colors.get(dependency) {
                Some(Color::Gray) => {
                    if let Some(position) = stack.iter().position(|candidate| candidate == dependency)
                    {
                        let cycle = stack[position..]
                            .iter()
                            .map(|entry| (*entry).to_string())
                            .collect::<Vec<_>>();
                        if !cycles.contains(&cycle) {
                            cycles.push(cycle);
                        }
                    }
                }
                Some(Color::White) => visit(dependency, edges, colors, stack, cycles),
                Some(Color::Black) | None => {}
            }
        }
        stack.pop();
        colors.insert(node, Color::Black);
    }

    let mut stack = Vec::new();
    for phase in phases {
        if colors.get(phase.id.as_str()) == Some(&Color::White) {
            visit(
                phase.id.as_str(),
                &edges,
                &mut colors,
                &mut stack,
                &mut cycles,
            );
        }
    }
    cycles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_types::CompletionCriteria;

    fn criteria(summary: &str) -> CompletionCriteria {
        CompletionCriteria {
            summary: summary.to_string(),
            ..Default::default()
        }
    }

    fn evidence(id: &str, kind: &str) -> EvidenceRequirement {
        EvidenceRequirement {
            id: id.to_string(),
            checks: Some(format!("{id} is verifiably present")),
            kind: Some(kind.to_string()),
            ..Default::default()
        }
    }

    fn task(desc: &str, summary: &str) -> TaskPlan {
        TaskPlan {
            id: format!("task_{}", uuid::Uuid::new_v4().simple()),
            description: desc.to_string(),
            completion_criteria: criteria(summary),
            evidence_requirements: vec![evidence("proof", "inline_analysis")],
            ..Default::default()
        }
    }

    fn phase(id: &str, depends_on: Option<&str>, tasks: Vec<TaskPlan>) -> PhasePlan {
        PhasePlan {
            id: id.to_string(),
            description: format!("desc {id}"),
            depends_on: depends_on.into_iter().map(str::to_string).collect(),
            completion_criteria: criteria("phase criteria"),
            tasks,
        }
    }

    fn valid_plan() -> PlanEnvelope {
        PlanEnvelope {
            phases: vec![
                phase(
                    "phase_build",
                    None,
                    vec![task("Build the artifact", "Builds a thing")],
                ),
                phase(
                    "phase_write",
                    Some("phase_build"),
                    vec![task("Write the handoff", "Writes a thing")],
                ),
            ],
            ..Default::default()
        }
    }

    fn codes(result: &ValidationResult) -> Vec<String> {
        result.codes()
    }

    #[test]
    fn task_title_uses_authored_value_or_deterministic_description_fallback() {
        let mut plan = task(
            "  Fix   image-mark geometry. Preserve selection anchors. ",
            "fixed",
        );
        assert_eq!(task_title(&plan), "Fix image-mark geometry");
        plan.title = "Geometry anchors".to_string();
        assert_eq!(task_title(&plan), "Geometry anchors");
    }

    #[test]
    fn generic_or_overlong_authored_titles_are_rejected() {
        let mut generic = valid_plan();
        generic.phases[0].tasks[0].title = "Implement Task".to_string();
        assert!(codes(&validate_plan(&generic)).contains(&"INVALID_TASK_TITLE".to_string()));

        generic.phases[0].tasks[0].title = "x".repeat(73);
        assert!(codes(&validate_plan(&generic)).contains(&"INVALID_TASK_TITLE".to_string()));
    }

    #[test]
    fn valid_multi_phase_plan_passes() {
        let result = validate_plan(&valid_plan());
        assert!(result.is_valid(), "expected valid, got {:?}", result.errors);
    }

    #[test]
    fn dangling_dependency_fails() {
        let mut plan = valid_plan();
        plan.phases[1].depends_on = vec!["phase_missing".to_string()];
        let result = validate_plan(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"DANGLING_DEPENDENCY".to_string()));
    }

    #[test]
    fn missing_completion_criteria_fails() {
        let mut plan = valid_plan();
        plan.phases[0].tasks[0].completion_criteria = CompletionCriteria::default();
        let result = validate_plan(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"MISSING_COMPLETION_CRITERIA".to_string()));
    }

    #[test]
    fn real_output_task_needs_deliverable_truth_condition() {
        let mut plan = valid_plan();
        plan.phases[0].tasks[0].output = Some(OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("research".to_string()),
            deliverables: Vec::new(),
            reason: None,
        });
        let result = validate_plan(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"MISSING_COMPLETION_CRITERIA".to_string()));

        plan.phases[0].tasks[0]
            .output
            .as_mut()
            .unwrap()
            .deliverables
            .push("findings.md".to_string());
        let result = validate_plan(&plan);
        assert!(result.is_valid(), "got {:?}", result.errors);
    }

    // Spec G3: a model-declared task soul is invalid structured output — even
    // when the name is a real worker soul. There is no allowlist to satisfy.
    #[test]
    fn any_declared_soul_fails_as_declared_soul() {
        for declared in ["WIZARD", "CAVEMAN", "REVIEWER", "CODING"] {
            let mut plan = valid_plan();
            plan.phases[0].tasks[0].declared_soul = Some(declared.to_string());
            let result = validate_plan(&plan);
            assert!(!result.is_valid(), "{declared} must be rejected");
            let has_declared_soul = result.errors.iter().any(
                |e| matches!(e, ValidationError::DeclaredSoul { soul, .. } if soul == declared),
            );
            assert!(has_declared_soul, "{declared} must produce DECLARED_SOUL");
            let message = validation_summary(&result.errors);
            assert!(
                message.contains(&format!("declares soul \"{declared}\"")),
                "delta must quote the emitted soul: {message}"
            );
        }
    }

    // The declared-soul rejection also fires from raw plan JSON — the wire
    // shape a model actually emits.
    #[test]
    fn plan_json_with_soul_is_rejected() {
        let task: TaskPlan = serde_json::from_str(
            r#"{
            "description": "Do the thing",
            "soul": "CODING",
            "completionCriteria": { "summary": "done" },
            "evidenceRequirements": [ { "id": "e", "kind": "inline_analysis", "checks": "x" } ]
        }"#,
        )
        .expect("task json");
        assert_eq!(task.declared_soul.as_deref(), Some("CODING"));
        let plan = PlanEnvelope {
            phases: vec![phase("phase_1", None, vec![task])],
            ..Default::default()
        };
        let result = validate_plan(&plan);
        assert!(codes(&result).contains(&"DECLARED_SOUL".to_string()));
        // And the acceptance chokepoint refuses to resolve it.
        assert!(resolve_validated_plan(&plan).is_err());
    }

    #[test]
    fn circular_dependency_fails() {
        let plan = PlanEnvelope {
            phases: vec![
                phase("phase_a", Some("phase_b"), vec![task("a", "does a")]),
                phase("phase_b", Some("phase_a"), vec![task("b", "does b")]),
            ],
            ..Default::default()
        };
        let result = validate_plan(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"CIRCULAR_DEPENDENCY".to_string()));
    }

    #[test]
    fn self_dependency_is_circular() {
        let plan = PlanEnvelope {
            phases: vec![phase("phase_a", Some("phase_a"), vec![task("a", "does a")])],
            ..Default::default()
        };
        let result = validate_plan(&plan);
        assert!(codes(&result).contains(&"CIRCULAR_DEPENDENCY".to_string()));
    }

    #[test]
    fn duplicate_phase_ids_fail() {
        let plan = PlanEnvelope {
            phases: vec![
                phase("phase_dup", None, vec![task("a", "does a")]),
                phase("phase_dup", Some("phase_dup"), vec![task("b", "does b")]),
            ],
            ..Default::default()
        };
        let result = validate_plan(&plan);
        assert!(codes(&result).contains(&"DUPLICATE_PHASE_ID".to_string()));
    }

    #[test]
    fn empty_non_dependent_phase_fails() {
        let plan = PlanEnvelope {
            phases: vec![phase("phase_empty", None, vec![])],
            ..Default::default()
        };
        let result = validate_plan(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"EMPTY_NON_DEPENDENT_PHASE".to_string()));
    }

    #[test]
    fn dependent_empty_phase_is_valid() {
        // A phase with a dependency and no tasks yet is a dynamic phase waiting
        // to be populated — not an error.
        let plan = PlanEnvelope {
            phases: vec![
                phase("phase_build", None, vec![task("Build", "builds")]),
                phase("phase_final_judgment", Some("phase_build"), vec![]),
            ],
            ..Default::default()
        };
        let result = validate_plan(&plan);
        assert!(result.is_valid(), "got {:?}", result.errors);
    }

    #[test]
    fn whitespace_normalization_prevents_false_dangling_dependency() {
        let mut plan = valid_plan();
        plan.phases[0].id = "phase_build ".to_string();
        plan.phases[1].depends_on = vec![" phase_build".to_string()];
        let result = validate_plan(&plan);
        assert!(
            result.is_valid(),
            "trimmed ids must match: {:?}",
            result.errors
        );
    }

    // -----------------------------------------------------------------------
    // WS1: canonical schema deserialization tests (worked examples §2–§7)
    // -----------------------------------------------------------------------

    fn parse_task(json: &str) -> TaskPlan {
        let mut task: TaskPlan = serde_json::from_str(json).expect("task json");
        if task.id.is_empty() {
            task.id = format!("task_{}", uuid::Uuid::new_v4().simple());
        }
        task
    }

    #[test]
    fn ws1_section2_coding_audit_deserializes() {
        let task = parse_task(
            r#"{
            "id": "audit-ipc",
            "description": "Audit Tauri IPC command handlers.",
            "completionCriteria": { "summary": "Every handler reviewed." },
            "inputs": [
                { "kind": "codebase_search", "root": "source_root", "query": "tauri::command shell Command path traversal" },
                { "kind": "file_read", "path": "src-tauri/src/sub_agents.rs" }
            ],
            "output": { "kind": "the_cave", "path": "audits/tauri-pentest/ipc", "deliverables": ["findings.md", "evidence.json"] }
        }"#,
        );
        assert_eq!(task.inputs.len(), 2);
        assert!(
            matches!(&task.inputs[0], InputSpec::CodebaseSearch { query, .. } if query.contains("tauri"))
        );
        assert!(
            matches!(&task.inputs[1], InputSpec::FileRead { path } if path.contains("sub_agents"))
        );
        let out = task.output.unwrap();
        assert_eq!(out.kind, OutputKind::TheCave);
        assert_eq!(out.path.as_deref(), Some("audits/tauri-pentest/ipc"));
        assert_eq!(out.deliverables, vec!["findings.md", "evidence.json"]);
    }

    #[test]
    fn ws1_section3_research_local_deserializes() {
        let task = parse_task(
            r#"{
            "id": "research-toolcall-emit",
            "description": "Determine why native tool-call transport emits cleanly.",
            "completionCriteria": { "summary": "Explanation citing file:line." },
            "inputs": [
                { "kind": "codebase_search", "root": "source_root", "query": "finishReason tool transport arbitration native envelope" },
                { "kind": "file_read", "path": "src-tauri/src/messaging.rs" }
            ],
            "output": { "kind": "the_cave", "path": "research/toolcall-emit", "deliverables": ["findings.md"] }
        }"#,
        );
        assert_eq!(task.inputs.len(), 2);
        assert!(matches!(&task.output, Some(o) if o.kind == OutputKind::TheCave));
    }

    #[test]
    fn ws1_section4_writer_dependency_deserializes() {
        let task = parse_task(
            r#"{
            "id": "compile-report",
            "description": "Compile the penetration-test report.",
            "completionCriteria": { "summary": "Single report.md with severity table." },
            "inputs": [
                { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
                { "kind": "dependency", "fromPhase": "phase_2", "deliverable": "evidence.json" }
            ],
            "output": { "kind": "the_cave", "path": "audits/tauri-pentest", "deliverables": ["report.md"] }
        }"#,
        );
        assert_eq!(task.inputs.len(), 2);
        assert!(
            matches!(&task.inputs[0], InputSpec::Dependency { from_phase, deliverable }
            if from_phase == "phase_1" && deliverable == "findings.md")
        );
        assert!(
            matches!(&task.inputs[1], InputSpec::Dependency { from_phase, deliverable }
            if from_phase == "phase_2" && deliverable == "evidence.json")
        );
    }

    #[test]
    fn ws1_section5_generalist_synth_deserializes() {
        let task = parse_task(
            r#"{
            "id": "synthesize-themes",
            "description": "Cluster audit outputs into cross-cutting themes.",
            "completionCriteria": { "summary": "themes.md listing each theme." },
            "inputs": [
                { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
                { "kind": "dependency", "fromPhase": "phase_3", "deliverable": "deps-report.md" }
            ],
            "output": { "kind": "the_cave", "path": "audits/tauri-pentest/synthesis", "deliverables": ["themes.md"] }
        }"#,
        );
        assert_eq!(task.inputs.len(), 2);
    }

    #[test]
    fn ws1_section6_external_read_deserializes() {
        let task = parse_task(
            r#"{
            "id": "compare-controller",
            "description": "Compare tool-call emission between repos.",
            "completionCriteria": { "summary": "Diff with causal delta named." },
            "inputs": [
                { "kind": "codebase_search", "root": "source_root", "query": "tool transport emit arbitration" },
                { "kind": "external_read", "path": "E:\\code_dweller_controller", "grantRequired": true }
            ],
            "output": { "kind": "the_cave", "path": "research/controller-divergence", "deliverables": ["diff.md"] }
        }"#,
        );
        assert_eq!(task.inputs.len(), 2);
        assert!(
            matches!(&task.inputs[1], InputSpec::ExternalRead { path, grant_required }
            if path.contains("controller") && *grant_required)
        );
    }

    #[test]
    fn ws1_section7_output_none_deserializes() {
        let task = parse_task(
            r#"{
            "id": "gate-phase",
            "description": "Confirm all phase-2 producers reported.",
            "completionCriteria": { "summary": "All phase_2 deliverables present." },
            "inputs": [
                { "kind": "dependency", "fromPhase": "phase_2", "deliverable": "evidence.json" }
            ],
            "output": { "kind": "none", "reason": "coordination-only task; no worker artifact expected" }
        }"#,
        );
        let out = task.output.unwrap();
        assert_eq!(out.kind, OutputKind::None);
        assert_eq!(
            out.reason.as_deref(),
            Some("coordination-only task; no worker artifact expected")
        );
    }

    #[test]
    fn ws1_back_compat_source_inputs_translates_via_normalize() {
        // Old `sourceInputs` + `outputRoot` format must survive the normalization
        // layer before reaching serde. Direct deserialization of the raw old
        // format should result in empty inputs/output (normalization handles it
        // at the JSON level, not here). This test verifies the canonical fields
        // accept the worked-example JSON as produced by the normalization layer.
        let task = parse_task(
            r#"{
            "inputs": [{ "kind": "file_read", "path": "src/lib.rs" }],
            "output": { "kind": "the_cave", "path": "audits/x" }
        }"#,
        );
        assert_eq!(task.inputs.len(), 1);
        assert!(matches!(&task.output, Some(o) if o.kind == OutputKind::TheCave));
    }

    // -----------------------------------------------------------------------
    // WS3: plan preflight (capability / empty-inputs / dangling-deliverable)
    // -----------------------------------------------------------------------

    fn pf_phase(id: &str, depends_on: Option<&str>, tasks: Vec<TaskPlan>) -> PhasePlan {
        PhasePlan {
            id: id.to_string(),
            description: format!("phase {id}"),
            depends_on: depends_on.into_iter().map(str::to_string).collect(),
            completion_criteria: criteria("phase criteria"),
            tasks,
        }
    }

    fn pf_phase_multi(id: &str, depends_on: &[&str], tasks: Vec<TaskPlan>) -> PhasePlan {
        PhasePlan {
            id: id.to_string(),
            description: format!("phase {id}"),
            depends_on: depends_on.iter().map(|dependency| (*dependency).to_string()).collect(),
            completion_criteria: criteria("phase criteria"),
            tasks,
        }
    }

    fn envelope(phases: Vec<PhasePlan>) -> PlanEnvelope {
        PlanEnvelope {
            phases,
            ..Default::default()
        }
    }

    /// A coherent multi-phase audit plan exercising the §2–§7 worked-example
    /// shapes with dependencies wired to declared deliverables. Used to prove
    /// all valid worked examples pass preflight unchanged (WS3 Test A).
    fn worked_examples_plan() -> PlanEnvelope {
        envelope(vec![
            // §2 CODING read-only audit → declares findings.md + evidence.json.
            pf_phase(
                "phase_1",
                None,
                vec![parse_task(
                    r#"{
                    "description": "Audit Tauri IPC command handlers.",
                    "completionCriteria": { "summary": "Every handler reviewed." },
                    "inputs": [
                        { "kind": "codebase_search", "root": "source_root", "query": "tauri::command path traversal" },
                        { "kind": "file_read", "path": "src-tauri/src/sub_agents.rs" }
                    ],
                    "output": { "kind": "the_cave", "path": "audits/ipc", "deliverables": ["findings.md", "evidence.json"] },
                    "evidenceRequirements": [
                        { "id": "findings", "kind": "file_artifact", "checks": "findings.md cites file:line" },
                        { "id": "coverage", "kind": "inline_analysis", "checks": "every handler reviewed" }
                    ]
                }"#,
                )],
            ),
            // §3 RESEARCH local-only → declares research.md.
            pf_phase(
                "phase_2",
                None,
                vec![parse_task(
                    r#"{
                    "description": "Determine why native tool-call transport emits cleanly.",
                    "completionCriteria": { "summary": "Explanation citing file:line." },
                    "inputs": [
                        { "kind": "codebase_search", "root": "source_root", "query": "finishReason transport arbitration" },
                        { "kind": "file_read", "path": "src-tauri/src/messaging.rs" }
                    ],
                    "output": { "kind": "the_cave", "path": "research/emit", "deliverables": ["research.md"] },
                    "evidenceRequirements": [
                        { "id": "research", "kind": "file_artifact", "checks": "research.md cites file:line" }
                    ]
                }"#,
                )],
            ),
            // §4 WRITER report from dependencies (phase_1 deliverables).
            pf_phase(
                "phase_3",
                Some("phase_1"),
                vec![parse_task(
                    r#"{
                    "description": "Compile the penetration-test report.",
                    "completionCriteria": { "summary": "Single report.md with severity table." },
                    "inputs": [
                        { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
                        { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "evidence.json" }
                    ],
                    "output": { "kind": "the_cave", "path": "audits", "deliverables": ["report.md"] },
                    "evidenceRequirements": [
                        { "id": "report", "kind": "file_artifact", "checks": "report.md has a severity table" }
                    ]
                }"#,
                )],
            ),
            // §5 GENERALIST synthesis from phase_1 + phase_2 deliverables.
            pf_phase_multi(
                "phase_4",
                &["phase_1", "phase_2"],
                vec![parse_task(
                    r#"{
                    "description": "Cluster audit outputs into cross-cutting themes.",
                    "completionCriteria": { "summary": "themes.md listing each theme." },
                    "inputs": [
                        { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
                        { "kind": "dependency", "fromPhase": "phase_2", "deliverable": "research.md" }
                    ],
                    "output": { "kind": "the_cave", "path": "audits/synthesis", "deliverables": ["themes.md"] },
                    "evidenceRequirements": [
                        { "id": "themes", "kind": "file_artifact", "checks": "themes.md lists each theme" }
                    ]
                }"#,
                )],
            ),
            // §6 external_read correctly authored (grant handling is WS5).
            pf_phase(
                "phase_5",
                None,
                vec![parse_task(
                    r#"{
                    "description": "Compare tool-call emission between repos.",
                    "completionCriteria": { "summary": "Diff with causal delta named." },
                    "inputs": [
                        { "kind": "codebase_search", "root": "source_root", "query": "tool transport emit" },
                        { "kind": "external_read", "path": "E:\\code_dweller_controller", "grantRequired": true }
                    ],
                    "output": { "kind": "the_cave", "path": "research/divergence", "deliverables": ["diff.md"] },
                    "evidenceRequirements": [
                        { "id": "diff", "kind": "file_artifact", "checks": "diff.md names the causal delta" }
                    ]
                }"#,
                )],
            ),
            // §7 explicit coordination-only task (output.kind == none).
            pf_phase(
                "phase_6",
                Some("phase_1"),
                vec![parse_task(
                    r#"{
                    "description": "Confirm all phase_1 producers reported.",
                    "completionCriteria": { "summary": "All phase_1 deliverables present." },
                    "inputs": [
                        { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "evidence.json" }
                    ],
                    "output": { "kind": "none", "reason": "coordination-only task; no worker artifact expected" },
                    "evidenceRequirements": [
                        { "id": "presence", "kind": "inline_analysis", "checks": "each phase_1 deliverable confirmed present" }
                    ]
                }"#,
                )],
            ),
        ])
    }

    // Test A — every valid worked example (§2–§7) passes preflight unchanged.
    #[test]
    fn ws3_worked_examples_pass_preflight() {
        let result = plan_preflight(&worked_examples_plan());
        assert!(
            result.is_valid(),
            "worked examples must pass preflight, got {:?}",
            result.errors
        );
        // And the combined entry passes too (parser validation + preflight).
        let combined = validate_and_preflight(&worked_examples_plan());
        assert!(combined.is_valid(), "got {:?}", combined.errors);
    }

    // The worked examples resolve to the expected least-privilege souls, and
    // resolution leaves every evidence declaration untouched.
    #[test]
    fn ws3_worked_examples_resolve_expected_souls() {
        let plan = worked_examples_plan();
        let resolved = resolve_validated_plan(&plan).expect("worked examples resolve");
        let souls: Vec<&str> = resolved
            .phases
            .iter()
            .flat_map(|phase| phase.tasks.iter().map(|task| task.soul))
            .collect();
        // file_artifact(+inline_analysis) with the_cave output → RESEARCH is
        // the least-privilege artifact writer; inline_analysis with output
        // none → RESEARCH as well.
        assert_eq!(
            souls,
            vec!["RESEARCH", "RESEARCH", "RESEARCH", "RESEARCH", "RESEARCH", "RESEARCH"]
        );
        // Evidence declarations pass through resolution byte-for-byte: same
        // count, same ids, same kind strings as authored.
        for (resolved_phase, authored_phase) in resolved.phases.iter().zip(plan.phases.iter()) {
            for (resolved_task, authored_task) in
                resolved_phase.tasks.iter().zip(authored_phase.tasks.iter())
            {
                assert!(std::ptr::eq(resolved_task.plan, authored_task));
                assert_eq!(
                    resolved_task.plan.evidence_requirements.len(),
                    authored_task.evidence_requirements.len()
                );
            }
        }
    }

    // Test B / §8.2 rewritten for G3 — output-kind protection now lives in
    // derivation: web-sourced evidence with a source_root_write output has no
    // qualifying worker (RESEARCH is the only web soul and may not write
    // source), so the union is unsatisfiable. No partially-capable soul is
    // ever selected.
    #[test]
    fn ws3_section82_source_write_with_web_evidence_is_unsatisfiable() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Patch the parser from upstream docs.",
                "completionCriteria": { "summary": "Patch applied." },
                "inputs": [ { "kind": "file_read", "path": "src/patch.ts" } ],
                "output": { "kind": "source_root_write", "path": "src/patch.ts" },
                "evidenceRequirements": [
                    { "id": "citation", "kind": "web_citation", "checks": "upstream doc cited" }
                ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"UNSATISFIABLE_EVIDENCE_KINDS".to_string()));
        let message = validation_summary(&result.errors);
        assert!(
            message.contains("web_citation") && message.contains("source_root_write"),
            "delta must quote the emitted declaration: {message}"
        );
    }

    // Test B / §8.3 — dependency on an undeclared deliverable → DANGLING_DELIVERABLE.
    #[test]
    fn ws3_section83_undeclared_dependency_is_dangling_deliverable() {
        let plan = envelope(vec![
            pf_phase(
                "phase_1",
                None,
                vec![parse_task(
                    r#"{
                    "description": "Audit handlers.",
                    "completionCriteria": { "summary": "Reviewed." },
                    "inputs": [ { "kind": "file_read", "path": "src-tauri/src/sub_agents.rs" } ],
                    "output": { "kind": "the_cave", "path": "audits/ipc", "deliverables": ["findings.md"] },
                    "evidenceRequirements": [ { "id": "findings", "kind": "file_artifact", "checks": "findings.md exists" } ]
                }"#,
                )],
            ),
            pf_phase(
                "phase_2",
                Some("phase_1"),
                vec![parse_task(
                    r#"{
                    "description": "Write report.",
                    "completionCriteria": { "summary": "report.md produced." },
                    "inputs": [ { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "summary.json" } ],
                    "output": { "kind": "the_cave", "path": "audits", "deliverables": ["report.md"] },
                    "evidenceRequirements": [ { "id": "report", "kind": "file_artifact", "checks": "report.md exists" } ]
                }"#,
                )],
            ),
        ]);
        let result = plan_preflight(&plan);
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"DANGLING_DELIVERABLE".to_string()));
    }

    // Test C — a correctly-authored external_read passes preflight (no grant
    // request, no board state — that is entirely WS5).
    #[test]
    fn ws3_external_read_well_formed_passes_preflight() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Compare repos.",
                "completionCriteria": { "summary": "Diff named." },
                "inputs": [
                    { "kind": "codebase_search", "root": "source_root", "query": "emit" },
                    { "kind": "external_read", "path": "E:\\code_dweller_controller", "grantRequired": true }
                ],
                "output": { "kind": "the_cave", "path": "research/diff", "deliverables": ["diff.md"] },
                "evidenceRequirements": [ { "id": "diff", "kind": "file_artifact", "checks": "diff.md exists" } ]
            }"#,
            )],
        )]);
        assert!(plan_preflight(&plan).is_valid());
    }

    // Test D — a malformed external_read (empty path) is not a usable input;
    // when it is the only input the task fails preflight (EMPTY_INPUTS).
    #[test]
    fn ws3_external_read_malformed_fails_preflight() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Compare repos.",
                "completionCriteria": { "summary": "Diff named." },
                "inputs": [ { "kind": "external_read", "path": "   ", "grantRequired": true } ],
                "output": { "kind": "the_cave", "path": "research/diff" },
                "evidenceRequirements": [ { "id": "diff", "kind": "file_artifact", "checks": "diff.md exists" } ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(
            !result.is_valid(),
            "malformed external_read must fail preflight"
        );
        assert!(codes(&result).contains(&"EMPTY_INPUTS".to_string()));
    }

    // Test F (no WS4) — a task with valid inputs and OMITTED output passes
    // preflight; preflight neither injects nor defaults an output (default-to-
    // the_cave is WS4). Omitted output is simply not an EMPTY_INPUTS trigger.
    #[test]
    fn ws3_omitted_output_with_valid_input_passes_preflight() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Inspect a file.",
                "completionCriteria": { "summary": "Inspected." },
                "inputs": [ { "kind": "file_read", "path": "src-tauri/src/lib.rs" } ],
                "evidenceRequirements": [ { "id": "inspection", "kind": "inline_analysis", "checks": "file inspected" } ]
            }"#,
            )],
        )]);
        let parsed = &plan.phases[0].tasks[0];
        assert!(parsed.output.is_none(), "fixture: output omitted");
        assert!(plan_preflight(&plan).is_valid());
    }

    // EMPTY_INPUTS — a task with neither inputs nor an explicit none-output
    // marker (the 2026-06-23 incident shape) fails preflight.
    #[test]
    fn ws3_no_inputs_and_no_marker_is_empty_inputs() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Do something.",
                "completionCriteria": { "summary": "Done." },
                "inputs": [],
                "output": { "kind": "the_cave", "path": "audits/x" },
                "evidenceRequirements": [ { "id": "out", "kind": "file_artifact", "checks": "artifact exists" } ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"EMPTY_INPUTS".to_string()));
    }

    // EMPTY_INPUTS exception — an explicit coordination-only task (output none)
    // with no inputs passes preflight.
    #[test]
    fn ws3_output_none_with_no_inputs_passes_preflight() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Gate.",
                "completionCriteria": { "summary": "Gate passed." },
                "inputs": [],
                "output": { "kind": "none", "reason": "coordination-only" },
                "evidenceRequirements": [ { "id": "gate", "kind": "inline_analysis", "checks": "gate confirmed" } ]
            }"#,
            )],
        )]);
        assert!(plan_preflight(&plan).is_valid());
    }

    // A dependency on a deferred (empty-tasks) phase is NOT dangling: the
    // producing phase is populated later, so its deliverables are unknown now.
    #[test]
    fn ws3_dependency_on_deferred_phase_is_not_dangling() {
        let plan = envelope(vec![
            pf_phase("phase_1", None, vec![]), // deferred: populated later
            pf_phase(
                "phase_2",
                Some("phase_1"),
                vec![parse_task(
                    r#"{
                    "description": "Write report.",
                    "completionCriteria": { "summary": "report.md produced." },
                    "inputs": [ { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "anything.md" } ],
                    "output": { "kind": "the_cave", "path": "audits", "deliverables": ["report.md"] },
                    "evidenceRequirements": [ { "id": "report", "kind": "file_artifact", "checks": "report.md exists" } ]
                }"#,
                )],
            ),
        ]);
        assert!(
            plan_preflight(&plan).is_valid(),
            "deferred-phase dependency must not be flagged dangling"
        );
    }

    // Guard (no preflight over-reach): preflight does not touch the
    // EMPTY_NON_DEPENDENT parser code or any parser-owned code — those remain
    // owned by validate_plan. Preflight's vocabulary is the WS3 codes plus the
    // G3 derivation codes.
    #[test]
    fn ws3_preflight_emits_only_preflight_codes() {
        // Parser-valid but preflight-invalid: no evidence kinds declared.
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                    "description": "Bad web research.",
                    "completionCriteria": { "summary": "x" },
                    "inputs": [ { "kind": "web_search", "query": "q" } ],
                    "output": { "kind": "the_cave", "path": "r" }
                }"#,
            )],
        )]);
        let allowed: HashSet<&str> = [
            "CAPABILITY_MISMATCH",
            "EMPTY_INPUTS",
            "DANGLING_DELIVERABLE",
            "MISSING_EVIDENCE_KINDS",
            "UNSATISFIABLE_EVIDENCE_KINDS",
        ]
        .into_iter()
        .collect();
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"MISSING_EVIDENCE_KINDS".to_string()));
        for code in codes(&result) {
            assert!(allowed.contains(code.as_str()), "unexpected code {code}");
        }
    }

    // -----------------------------------------------------------------------
    // G3: soul derivation at the plan-acceptance chokepoint
    // -----------------------------------------------------------------------

    // Missing evidence kinds are invalid structured output — never rescued by
    // any fallback, declared soul or otherwise.
    #[test]
    fn g3_missing_evidence_kinds_are_rejected() {
        assert_eq!(
            crate::agentic_types::EvidenceKind::parse("COMMAND_OUTPUT"),
            None,
            "closed evidence kinds must not be case-folded or reinterpreted"
        );
        // Absent evidenceRequirements entirely.
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Do work.",
                "completionCriteria": { "summary": "done" },
                "inputs": [ { "kind": "file_read", "path": "src/lib.rs" } ],
                "output": { "kind": "the_cave", "path": "work", "deliverables": ["out.md"] }
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"MISSING_EVIDENCE_KINDS".to_string()));
        assert!(resolve_validated_plan(&plan).is_err());

        // An entry with an out-of-enum kind is quoted exactly as emitted.
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Do work.",
                "completionCriteria": { "summary": "done" },
                "inputs": [ { "kind": "file_read", "path": "src/lib.rs" } ],
                "output": { "kind": "the_cave", "path": "work", "deliverables": ["out.md"] },
                "evidenceRequirements": [ { "id": "e", "kind": "shell_transcript", "checks": "x" } ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"MISSING_EVIDENCE_KINDS".to_string()));
        let message = validation_summary(&result.errors);
        assert!(
            message.contains("\"shell_transcript\""),
            "delta must quote the emitted kind: {message}"
        );
    }

    // The spec's canonical unsatisfiable union produces the exact repair delta.
    #[test]
    fn g3_unsatisfiable_union_is_rejected_with_exact_delta() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Run the build and verify the page renders.",
                "completionCriteria": { "summary": "build passes and page renders" },
                "inputs": [ { "kind": "file_read", "path": "package.json" } ],
                "output": { "kind": "none", "reason": "observation only" },
                "evidenceRequirements": [
                    { "id": "build", "kind": "command_output", "checks": "build exits 0" },
                    { "id": "render", "kind": "browser_observation", "checks": "page renders" }
                ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"UNSATISFIABLE_EVIDENCE_KINDS".to_string()));
        let message = validation_summary(&result.errors);
        assert!(
            message.contains(
                "declares evidence kinds command_output and browser_observation; no worker serves both; split the work into dependent tasks"
            ),
            "delta must match the spec shape: {message}"
        );
        assert!(resolve_validated_plan(&plan).is_err());
    }

    // BROWSER evidence plus a file artifact never grants BROWSER writes — the
    // union is unsatisfiable at the plan chokepoint too.
    #[test]
    fn g3_browser_plus_file_artifact_is_unsatisfiable() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Screenshot the page and write findings.",
                "completionCriteria": { "summary": "screenshot captured, findings written" },
                "inputs": [ { "kind": "file_read", "path": "src/App.tsx" } ],
                "output": { "kind": "the_cave", "path": "ui-audit", "deliverables": ["findings.md"] },
                "evidenceRequirements": [
                    { "id": "shot", "kind": "browser_observation", "checks": "screenshot captured" },
                    { "id": "findings", "kind": "file_artifact", "checks": "findings.md exists" }
                ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"UNSATISFIABLE_EVIDENCE_KINDS".to_string()));
        assert!(resolve_validated_plan(&plan).is_err());
    }

    // A browser-observation task with output none resolves to BROWSER, and the
    // capability check runs against the DERIVED soul: BROWSER has no
    // codebase_search input, so that input mismatches.
    #[test]
    fn g3_input_kinds_are_checked_against_the_derived_soul() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Verify console is clean.",
                "completionCriteria": { "summary": "no console errors" },
                "inputs": [ { "kind": "codebase_search", "query": "console.error" } ],
                "output": { "kind": "none", "reason": "observation only" },
                "evidenceRequirements": [
                    { "id": "console", "kind": "browser_observation", "checks": "console inspected" }
                ]
            }"#,
            )],
        )]);
        let result = plan_preflight(&plan);
        assert!(codes(&result).contains(&"CAPABILITY_MISMATCH".to_string()));

        // Same task with a file_read input instead resolves cleanly to BROWSER.
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Verify console is clean.",
                "completionCriteria": { "summary": "no console errors" },
                "inputs": [ { "kind": "file_read", "path": "src/App.tsx" } ],
                "output": { "kind": "none", "reason": "observation only" },
                "evidenceRequirements": [
                    { "id": "console", "kind": "browser_observation", "checks": "console inspected" }
                ]
            }"#,
            )],
        )]);
        let resolved = resolve_validated_plan(&plan).expect("browser task resolves");
        assert_eq!(resolved.phases[0].tasks[0].soul, "BROWSER");
    }

    // command_output evidence derives a shell-capable worker; the derived soul
    // and the untouched evidence declaration ride the resolved plan together.
    #[test]
    fn g3_command_output_derives_shell_capable_worker() {
        let plan = envelope(vec![pf_phase(
            "phase_1",
            None,
            vec![parse_task(
                r#"{
                "description": "Run cargo check.",
                "completionCriteria": { "summary": "cargo check exits 0" },
                "inputs": [ { "kind": "file_read", "path": "src-tauri/Cargo.toml" } ],
                "output": { "kind": "the_cave", "path": "check", "deliverables": ["check.log"] },
                "evidenceRequirements": [
                    { "id": "check", "kind": "command_output", "checks": "cargo check exits 0" }
                ]
            }"#,
            )],
        )]);
        let resolved = resolve_validated_plan(&plan).expect("command task resolves");
        let task = &resolved.phases[0].tasks[0];
        assert_eq!(task.soul, "CODING");
        assert_eq!(task.plan.evidence_requirements.len(), 1);
        assert_eq!(
            task.plan.evidence_requirements[0].kind.as_deref(),
            Some("command_output")
        );
    }

    #[test]
    fn dependency_compatibility_normalizes_string_null_and_array() {
        let string_shape: PhasePlan = serde_json::from_value(serde_json::json!({
            "id": "consumer", "dependsOn": "producer", "tasks": []
        }))
        .expect("old string dependency");
        let null_shape: PhasePlan = serde_json::from_value(serde_json::json!({
            "id": "root", "dependsOn": null, "tasks": []
        }))
        .expect("old null dependency");
        let array_shape: PhasePlan = serde_json::from_value(serde_json::json!({
            "id": "fan_in", "dependsOn": ["left", "right"], "tasks": []
        }))
        .expect("canonical dependency array");
        assert_eq!(string_shape.depends_on, vec!["producer"]);
        assert!(null_shape.depends_on.is_empty());
        assert_eq!(array_shape.depends_on, vec!["left", "right"]);
        assert!(serde_json::to_value(string_shape).expect("serialize")["dependsOn"].is_array());
    }

    #[test]
    fn fan_in_validation_accepts_all_predecessors_and_rejects_bad_graphs() {
        let mut plan = valid_plan();
        plan.phases.insert(1, phase("phase_research", None, vec![task("research", "done")]));
        plan.phases[2].depends_on = vec!["phase_build".to_string(), "phase_research".to_string()];
        assert!(validate_plan(&plan).valid);

        plan.phases[2].depends_on.push("phase_build".to_string());
        assert!(validate_plan(&plan).codes().contains(&"DUPLICATE_DEPENDENCY".to_string()));
        plan.phases[2].depends_on = vec!["phase_missing".to_string()];
        assert!(validate_plan(&plan).codes().contains(&"DANGLING_DEPENDENCY".to_string()));
        plan.phases[0].depends_on = vec!["phase_research".to_string()];
        assert!(validate_plan(&plan).codes().contains(&"INVALID_PHASE_ORDER".to_string()));
    }
}
