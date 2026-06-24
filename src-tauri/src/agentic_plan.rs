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
    FileRead { path: String },
    CodebaseSearch {
        #[serde(default)]
        root: Option<String>,
        query: String,
    },
    WebSearch { query: String },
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
    #[serde(default)]
    pub depends_on: Option<String>,
    #[serde(default)]
    pub completion_criteria: CompletionCriteria,
    #[serde(default)]
    pub tasks: Vec<TaskPlan>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskPlan {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub soul: String,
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

/// A read-from location named by CAVEMAN. The system resolves it against disk
/// truth at intake (see `path_resolution`); the model never supplies a trusted
/// resolved path.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceInputName {
    Path { named: String },
    Search { scope: String },
}

/// The write-to destination named by CAVEMAN.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputRootName {
    pub named: String,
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
    MissingCompletionCriteria {
        phase_id: String,
        task_description: String,
    },
    #[serde(rename_all = "camelCase")]
    InvalidSoul {
        phase_id: String,
        task_description: String,
        soul: String,
    },
    #[serde(rename_all = "camelCase")]
    CircularDependency { cycle: Vec<String> },
    #[serde(rename_all = "camelCase")]
    DuplicatePhaseId { phase_id: String },
    #[serde(rename_all = "camelCase")]
    EmptyNonDependentPhase { phase_id: String },
}

impl ValidationError {
    /// Stable error code string. Mirrors the serde tag; used for the
    /// `validationCodes[]` payload and test assertions.
    pub fn code(&self) -> &'static str {
        match self {
            ValidationError::DanglingDependency { .. } => "DANGLING_DEPENDENCY",
            ValidationError::MissingCompletionCriteria { .. } => "MISSING_COMPLETION_CRITERIA",
            ValidationError::InvalidSoul { .. } => "INVALID_SOUL",
            ValidationError::CircularDependency { .. } => "CIRCULAR_DEPENDENCY",
            ValidationError::DuplicatePhaseId { .. } => "DUPLICATE_PHASE_ID",
            ValidationError::EmptyNonDependentPhase { .. } => "EMPTY_NON_DEPENDENT_PHASE",
        }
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
        ValidationError::MissingCompletionCriteria { phase_id, task_description } => format!(
            "task \"{task_description}\" in {phase_id} has no completionCriteria.\n    Fix: add a specific, measurable completionCriteria string to that task."
        ),
        ValidationError::InvalidSoul { phase_id, task_description, soul } => format!(
            "task \"{task_description}\" in {phase_id} uses invalid soul \"{soul}\".\n    Fix: assign that task to a registered enabled worker soul. CAVEMAN is not a worker soul."
        ),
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
    depends_on: Option<String>,
    has_tasks: bool,
}

fn normalize_phase(phase: &PhasePlan) -> NormalizedPhase {
    let depends_on = phase
        .depends_on
        .as_ref()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());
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

/// Run the six semantic checks on a normalized working copy and return a
/// structured result. `registered_souls` is the set of valid worker souls
/// (uppercased); CAVEMAN/REVIEWER and unknown souls are rejected by their
/// absence from this set. See `soul_defaults::worker_soul_allowlist`.
pub fn validate_plan(plan: &PlanEnvelope, registered_souls: &[String]) -> ValidationResult {
    let mut errors: Vec<ValidationError> = Vec::new();

    let normalized: Vec<NormalizedPhase> = plan.phases.iter().map(normalize_phase).collect();

    // Check 5 — Duplicate phase IDs.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut phase_ids: HashSet<String> = HashSet::new();
    for phase in &normalized {
        phase_ids.insert(phase.id.clone());
        if !seen.insert(phase.id.as_str()) {
            errors.push(ValidationError::DuplicatePhaseId {
                phase_id: phase.id.clone(),
            });
        }
    }

    // Check 1 — Dangling dependsOn references.
    for phase in &normalized {
        if let Some(dep) = &phase.depends_on {
            if !phase_ids.contains(dep) {
                errors.push(ValidationError::DanglingDependency {
                    phase_id: phase.id.clone(),
                    depends_on: dep.clone(),
                });
            }
        }
    }

    // Check 6 — Empty tasks on a non-dependent phase.
    for phase in &normalized {
        if phase.depends_on.is_none() && !phase.has_tasks {
            errors.push(ValidationError::EmptyNonDependentPhase {
                phase_id: phase.id.clone(),
            });
        }
    }

    // Checks 2 & 3 — completion criteria + soul, per task.
    let allowed: HashSet<String> = registered_souls
        .iter()
        .map(|s| s.trim().to_uppercase())
        .collect();
    for (phase, raw) in normalized.iter().zip(plan.phases.iter()) {
        for task in &raw.tasks {
            if !has_completion_criteria(&task.completion_criteria) {
                errors.push(ValidationError::MissingCompletionCriteria {
                    phase_id: phase.id.clone(),
                    task_description: task.description.clone(),
                });
            }
            let soul = task.soul.trim().to_uppercase();
            if !allowed.contains(&soul) {
                errors.push(ValidationError::InvalidSoul {
                    phase_id: phase.id.clone(),
                    task_description: task.description.clone(),
                    soul: task.soul.trim().to_string(),
                });
            }
        }
    }

    // Check 4 — Circular dependencies (each phase has at most one out-edge).
    for cycle in detect_cycles(&normalized, &phase_ids) {
        errors.push(ValidationError::CircularDependency { cycle });
    }

    if errors.is_empty() {
        ValidationResult::valid()
    } else {
        ValidationResult::invalid(errors)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Color {
    White,
    Gray,
    Black,
}

/// Detect dependency cycles in the single-out-edge phase graph. Returns one
/// path per distinct cycle (including direct self-dependencies). Dangling edges
/// are ignored here — Check 1 reports them.
fn detect_cycles(phases: &[NormalizedPhase], phase_ids: &HashSet<String>) -> Vec<Vec<String>> {
    let edges: HashMap<&str, &str> = phases
        .iter()
        .filter_map(|p| {
            p.depends_on
                .as_deref()
                .filter(|dep| phase_ids.contains(*dep))
                .map(|dep| (p.id.as_str(), dep))
        })
        .collect();

    let mut colors: HashMap<&str, Color> = phases
        .iter()
        .map(|p| (p.id.as_str(), Color::White))
        .collect();
    let mut cycles: Vec<Vec<String>> = Vec::new();

    for phase in phases {
        let start = phase.id.as_str();
        if colors.get(start) != Some(&Color::White) {
            continue;
        }
        // Iterative walk of the single-edge chain from `start`.
        let mut stack: Vec<&str> = Vec::new();
        let mut node = start;
        loop {
            match colors.get(node) {
                Some(Color::Gray) => {
                    // Back edge — extract the cycle from where `node` first
                    // entered the current chain.
                    if let Some(pos) = stack.iter().position(|n| *n == node) {
                        cycles.push(stack[pos..].iter().map(|n| n.to_string()).collect());
                    }
                    break;
                }
                Some(Color::Black) | None => break,
                Some(Color::White) => {
                    colors.insert(node, Color::Gray);
                    stack.push(node);
                    match edges.get(node) {
                        Some(next) => node = next,
                        None => break,
                    }
                }
            }
        }
        for n in stack {
            colors.insert(n, Color::Black);
        }
    }

    cycles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_types::CompletionCriteria;

    fn souls() -> Vec<String> {
        crate::soul_defaults::worker_soul_allowlist()
    }

    fn criteria(summary: &str) -> CompletionCriteria {
        CompletionCriteria {
            summary: summary.to_string(),
            ..Default::default()
        }
    }

    fn task(desc: &str, soul: &str, summary: &str) -> TaskPlan {
        TaskPlan {
            description: desc.to_string(),
            soul: soul.to_string(),
            completion_criteria: criteria(summary),
            ..Default::default()
        }
    }

    fn phase(id: &str, depends_on: Option<&str>, tasks: Vec<TaskPlan>) -> PhasePlan {
        PhasePlan {
            id: id.to_string(),
            description: format!("desc {id}"),
            depends_on: depends_on.map(str::to_string),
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
                    vec![task("Build the artifact", "CODING", "Builds a thing")],
                ),
                phase(
                    "phase_write",
                    Some("phase_build"),
                    vec![task("Write the handoff", "WRITER", "Writes a thing")],
                ),
            ],
            ..Default::default()
        }
    }

    fn codes(result: &ValidationResult) -> Vec<String> {
        result.codes()
    }

    #[test]
    fn valid_multi_phase_plan_passes() {
        let result = validate_plan(&valid_plan(), &souls());
        assert!(result.is_valid(), "expected valid, got {:?}", result.errors);
    }

    #[test]
    fn dangling_dependency_fails() {
        let mut plan = valid_plan();
        plan.phases[1].depends_on = Some("phase_missing".to_string());
        let result = validate_plan(&plan, &souls());
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"DANGLING_DEPENDENCY".to_string()));
    }

    #[test]
    fn missing_completion_criteria_fails() {
        let mut plan = valid_plan();
        plan.phases[0].tasks[0].completion_criteria = CompletionCriteria::default();
        let result = validate_plan(&plan, &souls());
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"MISSING_COMPLETION_CRITERIA".to_string()));
    }

    #[test]
    fn invalid_soul_fails() {
        let mut plan = valid_plan();
        plan.phases[0].tasks[0].soul = "WIZARD".to_string();
        let result = validate_plan(&plan, &souls());
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"INVALID_SOUL".to_string()));
    }

    #[test]
    fn caveman_and_reviewer_are_invalid_worker_souls() {
        for bad in ["CAVEMAN", "REVIEWER"] {
            let mut plan = valid_plan();
            plan.phases[0].tasks[0].soul = bad.to_string();
            let result = validate_plan(&plan, &souls());
            assert!(!result.is_valid(), "{bad} must be rejected");
            let has_invalid_soul = result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidSoul { soul, .. } if soul == bad));
            assert!(has_invalid_soul, "{bad} must produce INVALID_SOUL");
        }
    }

    #[test]
    fn circular_dependency_fails() {
        let plan = PlanEnvelope {
            phases: vec![
                phase(
                    "phase_a",
                    Some("phase_b"),
                    vec![task("a", "CODING", "does a")],
                ),
                phase(
                    "phase_b",
                    Some("phase_a"),
                    vec![task("b", "CODING", "does b")],
                ),
            ],
            ..Default::default()
        };
        let result = validate_plan(&plan, &souls());
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"CIRCULAR_DEPENDENCY".to_string()));
    }

    #[test]
    fn self_dependency_is_circular() {
        let plan = PlanEnvelope {
            phases: vec![phase(
                "phase_a",
                Some("phase_a"),
                vec![task("a", "CODING", "does a")],
            )],
            ..Default::default()
        };
        let result = validate_plan(&plan, &souls());
        assert!(codes(&result).contains(&"CIRCULAR_DEPENDENCY".to_string()));
    }

    #[test]
    fn duplicate_phase_ids_fail() {
        let plan = PlanEnvelope {
            phases: vec![
                phase("phase_dup", None, vec![task("a", "CODING", "does a")]),
                phase(
                    "phase_dup",
                    Some("phase_dup"),
                    vec![task("b", "WRITER", "does b")],
                ),
            ],
            ..Default::default()
        };
        let result = validate_plan(&plan, &souls());
        assert!(codes(&result).contains(&"DUPLICATE_PHASE_ID".to_string()));
    }

    #[test]
    fn empty_non_dependent_phase_fails() {
        let plan = PlanEnvelope {
            phases: vec![phase("phase_empty", None, vec![])],
            ..Default::default()
        };
        let result = validate_plan(&plan, &souls());
        assert!(!result.is_valid());
        assert!(codes(&result).contains(&"EMPTY_NON_DEPENDENT_PHASE".to_string()));
    }

    #[test]
    fn dependent_empty_phase_is_valid() {
        // A phase with a dependency and no tasks yet is a dynamic phase waiting
        // to be populated — not an error.
        let plan = PlanEnvelope {
            phases: vec![
                phase("phase_build", None, vec![task("Build", "CODING", "builds")]),
                phase("phase_final_judgment", Some("phase_build"), vec![]),
            ],
            ..Default::default()
        };
        let result = validate_plan(&plan, &souls());
        assert!(result.is_valid(), "got {:?}", result.errors);
    }

    #[test]
    fn whitespace_normalization_prevents_false_dangling_dependency() {
        let mut plan = valid_plan();
        plan.phases[0].id = "phase_build ".to_string();
        plan.phases[1].depends_on = Some(" phase_build".to_string());
        let result = validate_plan(&plan, &souls());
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
        serde_json::from_str(json).expect("task json")
    }

    #[test]
    fn ws1_section2_coding_audit_deserializes() {
        let task = parse_task(r#"{
            "id": "audit-ipc", "soul": "CODING",
            "description": "Audit Tauri IPC command handlers.",
            "completionCriteria": { "summary": "Every handler reviewed." },
            "inputs": [
                { "kind": "codebase_search", "root": "source_root", "query": "tauri::command shell Command path traversal" },
                { "kind": "file_read", "path": "src-tauri/src/sub_agents.rs" }
            ],
            "output": { "kind": "the_cave", "path": "audits/tauri-pentest/ipc", "deliverables": ["findings.md", "evidence.json"] }
        }"#);
        assert_eq!(task.inputs.len(), 2);
        assert!(matches!(&task.inputs[0], InputSpec::CodebaseSearch { query, .. } if query.contains("tauri")));
        assert!(matches!(&task.inputs[1], InputSpec::FileRead { path } if path.contains("sub_agents")));
        let out = task.output.unwrap();
        assert_eq!(out.kind, OutputKind::TheCave);
        assert_eq!(out.path.as_deref(), Some("audits/tauri-pentest/ipc"));
        assert_eq!(out.deliverables, vec!["findings.md", "evidence.json"]);
    }

    #[test]
    fn ws1_section3_research_local_deserializes() {
        let task = parse_task(r#"{
            "id": "research-toolcall-emit", "soul": "RESEARCH",
            "description": "Determine why native tool-call transport emits cleanly.",
            "completionCriteria": { "summary": "Explanation citing file:line." },
            "inputs": [
                { "kind": "codebase_search", "root": "source_root", "query": "finishReason tool transport arbitration native envelope" },
                { "kind": "file_read", "path": "src-tauri/src/messaging.rs" }
            ],
            "output": { "kind": "the_cave", "path": "research/toolcall-emit", "deliverables": ["findings.md"] }
        }"#);
        assert_eq!(task.inputs.len(), 2);
        assert!(matches!(&task.output, Some(o) if o.kind == OutputKind::TheCave));
    }

    #[test]
    fn ws1_section4_writer_dependency_deserializes() {
        let task = parse_task(r#"{
            "id": "compile-report", "soul": "WRITER",
            "description": "Compile the penetration-test report.",
            "completionCriteria": { "summary": "Single report.md with severity table." },
            "inputs": [
                { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
                { "kind": "dependency", "fromPhase": "phase_2", "deliverable": "evidence.json" }
            ],
            "output": { "kind": "the_cave", "path": "audits/tauri-pentest", "deliverables": ["report.md"] }
        }"#);
        assert_eq!(task.inputs.len(), 2);
        assert!(matches!(&task.inputs[0], InputSpec::Dependency { from_phase, deliverable }
            if from_phase == "phase_1" && deliverable == "findings.md"));
        assert!(matches!(&task.inputs[1], InputSpec::Dependency { from_phase, deliverable }
            if from_phase == "phase_2" && deliverable == "evidence.json"));
    }

    #[test]
    fn ws1_section5_generalist_synth_deserializes() {
        let task = parse_task(r#"{
            "id": "synthesize-themes", "soul": "GENERALIST",
            "description": "Cluster audit outputs into cross-cutting themes.",
            "completionCriteria": { "summary": "themes.md listing each theme." },
            "inputs": [
                { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
                { "kind": "dependency", "fromPhase": "phase_3", "deliverable": "deps-report.md" }
            ],
            "output": { "kind": "the_cave", "path": "audits/tauri-pentest/synthesis", "deliverables": ["themes.md"] }
        }"#);
        assert_eq!(task.inputs.len(), 2);
    }

    #[test]
    fn ws1_section6_external_read_deserializes() {
        let task = parse_task(r#"{
            "id": "compare-controller", "soul": "RESEARCH",
            "description": "Compare tool-call emission between repos.",
            "completionCriteria": { "summary": "Diff with causal delta named." },
            "inputs": [
                { "kind": "codebase_search", "root": "source_root", "query": "tool transport emit arbitration" },
                { "kind": "external_read", "path": "E:\\code_dweller_controller", "grantRequired": true }
            ],
            "output": { "kind": "the_cave", "path": "research/controller-divergence", "deliverables": ["diff.md"] }
        }"#);
        assert_eq!(task.inputs.len(), 2);
        assert!(matches!(&task.inputs[1], InputSpec::ExternalRead { path, grant_required }
            if path.contains("controller") && *grant_required));
    }

    #[test]
    fn ws1_section7_output_none_deserializes() {
        let task = parse_task(r#"{
            "id": "gate-phase", "soul": "GENERALIST",
            "description": "Confirm all phase-2 producers reported.",
            "completionCriteria": { "summary": "All phase_2 deliverables present." },
            "inputs": [
                { "kind": "dependency", "fromPhase": "phase_2", "deliverable": "evidence.json" }
            ],
            "output": { "kind": "none", "reason": "coordination-only task; no worker artifact expected" }
        }"#);
        let out = task.output.unwrap();
        assert_eq!(out.kind, OutputKind::None);
        assert_eq!(out.reason.as_deref(), Some("coordination-only task; no worker artifact expected"));
    }

    #[test]
    fn ws1_back_compat_source_inputs_translates_via_normalize() {
        // Old `sourceInputs` + `outputRoot` format must survive the normalization
        // layer before reaching serde. Direct deserialization of the raw old
        // format should result in empty inputs/output (normalization handles it
        // at the JSON level, not here). This test verifies the canonical fields
        // accept the worked-example JSON as produced by the normalization layer.
        let task = parse_task(r#"{
            "inputs": [{ "kind": "file_read", "path": "src/lib.rs" }],
            "output": { "kind": "the_cave", "path": "audits/x" }
        }"#);
        assert_eq!(task.inputs.len(), 1);
        assert!(matches!(&task.output, Some(o) if o.kind == OutputKind::TheCave));
    }
}
