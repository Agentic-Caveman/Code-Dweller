use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PhaseState {
    Waiting,
    Active,
    Completed,
    Skipped,
    Blocked,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhaseRecord {
    pub id: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<String>,
    #[serde(default)]
    pub tasks: Vec<String>,
    pub state: PhaseState,
}

pub type PhaseRegistry = BTreeMap<String, PhaseRecord>;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedInputKind {
    File,
    Directory,
    Inline,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSourceInput {
    pub name: String,
    pub path: String,
    pub kind: ResolvedInputKind,
    pub exists: bool,
    pub approved_root: bool,
    pub kind_matches: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedOutputRoot {
    pub path: String,
    pub parent_exists: bool,
    pub approved_root: bool,
    pub creatable: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedDependencyInput {
    pub from_phase: String,
    pub deliverable: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_evidence: Option<String>,
    pub available: bool,
}

/// WS4 derived runtime write scope. Backend-derived from the planner-authored
/// `output.kind`; never planner-authored. A worker may write only within its
/// declared output root; `None` means no artifact write is authorized at all.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WriteScope {
    /// Writes are confined to the task's declared output root (the_cave for
    /// `the_cave`, or the source-root-nested output path for `source_root_write`).
    DeclaredOutputRootOnly,
    /// No artifact write authorized (output.kind == none).
    #[default]
    None,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTaskInputs {
    #[serde(default)]
    pub source_inputs: Vec<ResolvedSourceInput>,
    pub output_root: ResolvedOutputRoot,
    #[serde(default)]
    pub dependency_inputs: Vec<ResolvedDependencyInput>,
    // --- WS4 derived write scope (from authored output.kind) ---
    /// Derived write confinement for this task.
    #[serde(default)]
    pub write_scope: WriteScope,
    /// Whether the task may write inside the source root (output.kind ==
    /// source_root_write). Only CODING qualifies; enforced by the WS2 matrix.
    #[serde(default)]
    pub source_root_write: bool,
    /// Whether the task may produce any artifact at all (output.kind != none).
    /// When false, no write tool is granted to the worker.
    #[serde(default)]
    pub artifact_write: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyContract {
    pub from_phase: String,
    pub deliverable: String,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedDeliverableKind {
    File,
    Directory,
    InlineSummary,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedDeliverable {
    pub id: String,
    pub kind: ExpectedDeliverableKind,
    pub path: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSeverity {
    HardBlocker,
    SoftFinding,
    ReviewNote,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCheck {
    pub id: String,
    pub description: String,
    pub severity: EvidenceSeverity,
    pub satisfied: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RetryScope {
    DataOnly,
    TransportOnly,
    LayoutOnly,
    LogicOnly,
    FullRebuildAllowed,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryConstraints {
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RetryScope>,
    #[serde(default)]
    pub preserve: Vec<String>,
    #[serde(default)]
    pub change_only: Vec<String>,
    #[serde(default)]
    pub forbidden: Vec<String>,
    #[serde(default)]
    pub required_tools: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RejectionClass {
    MissingArtifact,
    WrongFormat,
    IncompleteEvidence,
    InsufficientScope,
    ToolFailure,
    PermissionBlocked,
    DependencyUnavailable,
    SemanticMismatch,
    AcceptableSubstitution,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionPacketStatus {
    Revise,
    Accepted,
    Escalate,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionSeverity {
    FormatOnly,
    Minor,
    Major,
    Blocking,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionPacket {
    pub status: CorrectionPacketStatus,
    pub severity: CorrectionSeverity,
    #[serde(default)]
    pub accepted_work: Vec<String>,
    #[serde(default)]
    pub required_delta: Vec<String>,
    #[serde(default)]
    pub do_not_redo: Vec<String>,
    pub next_worker_instruction: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptLedgerEntry {
    pub at: String,
    pub actor: String,
    pub decision: String,
    pub summary: String,
    pub model_called: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_constraints: Option<RetryConstraints>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_packet: Option<CorrectionPacket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_class: Option<RejectionClass>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targeted_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliverableRecord {
    pub id: String,
    pub task_id: String,
    pub kind: ExpectedDeliverableKind,
    pub path: String,
    pub summary: String,
    pub accepted_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerDecision {
    Accept,
    Reject,
    AcceptPartial,
    Abandon,
}

/// Classification of why a reviewer could not accept a deliverable. Routes the
/// failure lane in later slices; carried on verdicts and persisted task records.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BlockerType {
    QualityDefect,
    MissingInput,
    ToolLimitation,
    DependencyMissing,
    ScopeMismatch,
}

/// A request, emitted by the reviewer/failure lane, to insert an upstream
/// prerequisite task before the blocked task can proceed. Schema only in
/// Slice A; the parking/resume machinery lands in a later slice.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrerequisiteTaskRequest {
    pub blocked_task_id: String,
    pub reason: String,
    #[serde(default)]
    pub required_evidence: Vec<String>,
    pub prerequisite_title: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewerVerdict {
    pub decision: ReviewerDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RetryScope>,
    #[serde(default)]
    pub findings: Vec<String>,
    pub summary: String,
    #[serde(default)]
    pub preserve: Vec<String>,
    #[serde(default)]
    pub change_only: Vec<String>,
    #[serde(default)]
    pub forbidden: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker_type: Option<BlockerType>,
    #[serde(default)]
    pub missing_evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_prerequisite: Option<PrerequisiteTaskRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_class: Option<RejectionClass>,
    #[serde(default)]
    pub targeted_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_packet: Option<CorrectionPacket>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentLaneStatus {
    Active,
    PendingReview,
    Completed,
    FailedReview,
    Blocked,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLaneRecord {
    pub agent_id: String,
    pub soul_id: String,
    pub soul_label: String,
    pub task_id: String,
    pub status: AgentLaneStatus,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgenticTaskMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soul_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_inputs: Option<ResolvedTaskInputs>,
    #[serde(default)]
    pub dependency_contracts: Vec<DependencyContract>,
    #[serde(default)]
    pub expected_deliverables: Vec<ExpectedDeliverable>,
    #[serde(default)]
    pub evidence_checks: Vec<EvidenceCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_constraints: Option<RetryConstraints>,
    #[serde(default)]
    pub attempt_ledger: Vec<AttemptLedgerEntry>,
    #[serde(default)]
    pub deliverables: Vec<DeliverableRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_verdict: Option<ReviewerVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    /// WS5 — external roots this task requested grant for. Populated at intake
    /// when the task holds at `blocked_pending_external_read_grant`; surfaced to
    /// the grant/deny UI so the user can see exactly which out-of-root path is
    /// being requested. Empty for every non-`external_read` task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_read_requests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_state: Option<AgentLaneRecord>,
    #[serde(default)]
    pub scoped_tools: Vec<String>,
    /// TASK_BOARD_AGENT intake proposal — NOT canonical. CAVEMAN ratifies or
    /// rewrites it into `task.completion_criteria` before any run/delegation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_completion_criteria: Option<String>,
    /// Worker soul TASK_BOARD_AGENT proposed during intake (advisory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intended_soul_id: Option<String>,
    /// Free-text intake triage notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_notes: Option<String>,
    /// Non-executable planning-review repair context. Present only for failed
    /// planner intake cards; never consumed as executable task data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planning_repair_context: Option<PlanningRepairContext>,
    /// Who authored the canonical `task.completion_criteria`. Delegation and
    /// CAVEMAN slot-0 runs require `"CAVEMAN"` (the ratification gate) — never
    /// inferred from the criteria string merely existing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria_source: Option<String>,
}

impl Default for AgenticTaskMetadata {
    fn default() -> Self {
        Self {
            parent_task_id: None,
            phase_id: None,
            soul_id: None,
            executable: Some(true),
            resolved_inputs: None,
            dependency_contracts: Vec::new(),
            expected_deliverables: Vec::new(),
            evidence_checks: Vec::new(),
            retry_constraints: None,
            attempt_ledger: Vec::new(),
            deliverables: Vec::new(),
            reviewer_verdict: None,
            blocked_reason: None,
            external_read_requests: Vec::new(),
            lane_state: None,
            scoped_tools: Vec::new(),
            proposed_completion_criteria: None,
            intended_soul_id: None,
            intake_notes: None,
            planning_repair_context: None,
            completion_criteria_source: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlanningRepairContext {
    pub original_user_request: String,
    pub raw_response: String,
    pub parse_error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_field_path: Option<String>,
    pub actionable_schema_correction: String,
}

/// One acceptance-rubric line: a criterion and the condition under which it
/// passes. Consumed by the reviewer lane in a later slice.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AcceptanceRubricItem {
    #[serde(default)]
    pub criterion: String,
    #[serde(default)]
    pub pass_condition: String,
}

/// Structured completion criteria normalized (mechanically, traceably) from the
/// authored prose `completion_criteria: Option<String>` at intake. The prose
/// field remains the authored source of truth (Resolution 5); this is derived.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CompletionCriteria {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub must_have: Vec<String>,
    #[serde(default)]
    pub must_not_have: Vec<String>,
    #[serde(default)]
    pub quality_bar: Vec<String>,
    #[serde(default)]
    pub acceptance_rubric: Vec<AcceptanceRubricItem>,
}

/// A file/path a retrieval tool could not fully cover, with an actionable
/// follow-up. Consumed by the coverage/evidence work in a later slice.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSkip {
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_next_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_args: Option<Value>,
}

/// Honest coverage semantics for a retrieval tool result. `complete:false` plus
/// `skips` signal that absence is not proof. Schema only in Slice A.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCoverageResult {
    pub ok: bool,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Value>,
    #[serde(default)]
    pub skips: Vec<ToolSkip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Classification of an inference/review call failure. Routes retry vs. terminal
/// handling in the reviewer lane (later slice).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InferenceFailureClass {
    LocalModelUnavailable,
    ProviderTransportFailure,
    RateLimit,
    AuthenticationFailure,
    PermanentConfigurationError,
    /// Generation was truncated (finish reason `length`) before a parseable
    /// verdict was emitted — with uncapped reviewer output this means the
    /// context bound itself was hit. Deterministic for an identical request,
    /// so it gets exactly one retry, not the blind transient-retry ladder.
    OutputBudgetExhausted,
    Unknown,
}

/// Persisted retry state for a review that hit a recoverable inference failure.
/// Ensures no task strands in review without a future wake source (later slice).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRetryState {
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<InferenceFailureClass>,
}
