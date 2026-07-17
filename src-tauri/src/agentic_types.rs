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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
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
    pub approved_root: bool,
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

/// Closed vocabulary for what kind of proof an evidence check demands. This is
/// the single declaration the whole pipeline derives from (spec G3): staffing
/// (soul derivation), review scope, and verifier relevance all key off these
/// tags — prose criteria are never parsed for intent. `Unspecified` exists only
/// for legacy records written before the tag existed.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    FileArtifact,
    CommandOutput,
    BrowserObservation,
    WebCitation,
    InlineAnalysis,
    #[default]
    Unspecified,
}

impl EvidenceKind {
    pub fn parse(raw: &str) -> Option<Self> {
        // Structured evidence declarations use a closed enum. Do not trim,
        // case-fold, or otherwise reinterpret model/user-authored values.
        match raw {
            "file_artifact" => Some(Self::FileArtifact),
            "command_output" => Some(Self::CommandOutput),
            "browser_observation" => Some(Self::BrowserObservation),
            "web_citation" => Some(Self::WebCitation),
            "inline_analysis" => Some(Self::InlineAnalysis),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FileArtifact => "file_artifact",
            Self::CommandOutput => "command_output",
            Self::BrowserObservation => "browser_observation",
            Self::WebCitation => "web_citation",
            Self::InlineAnalysis => "inline_analysis",
            Self::Unspecified => "unspecified",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCheck {
    pub id: String,
    pub description: String,
    pub severity: EvidenceSeverity,
    pub satisfied: bool,
    /// What kind of proof this check demands (spec G3). Legacy records
    /// deserialize as `Unspecified`.
    #[serde(default)]
    pub kind: EvidenceKind,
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
    /// Evidence kinds the prerequisite must produce (spec D3/G3). The
    /// prerequisite's soul and toolset are derived from these — never
    /// hardcoded. Empty (legacy/omitted) derives as read-only research.
    #[serde(default)]
    pub evidence_kinds: Vec<EvidenceKind>,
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
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from_task_id: Option<String>,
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
    /// When the current `blocked_reason` was first stamped (RFC3339). Reset on
    /// every reason change; cleared with the reason on spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_since: Option<String>,
    /// Number of consecutive pump passes that observed the same blocker.
    /// Reaching the pump threshold stalls immediately even before the wall-clock
    /// threshold expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_pump_count: Option<u32>,
    /// True once the same blocker has persisted past the stall threshold — the
    /// board surfaces these in a dedicated STALLED section instead of letting
    /// them camouflage as patient QUEUED cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled: Option<bool>,
    /// Structured completion criteria (must-have / must-not-have / quality bar /
    /// acceptance rubric) persisted at materialization so the worker and the
    /// reviewer judge against the same rubric the planner authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria_detail: Option<CompletionCriteria>,
    /// Dynamic phase-population failure counter, keyed by phase id. Below the
    /// cap the phase stays Active-empty and the pending-population scan retries;
    /// at the cap the parent escalates to AwaitingUserReview.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub phase_population_attempts: std::collections::BTreeMap<String, u32>,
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
    /// How many prerequisite hops separate this task from a real (non-prereq)
    /// task (spec D1). 0 for plan/board tasks; a prerequisite gets its blocked
    /// task's depth + 1. Bounds prereq-of-prereq recursion.
    #[serde(default)]
    pub prerequisite_depth: u32,
    /// Repair lineage: the failed planning-review card this plan was repaired
    /// from. Surfaced in the UI so Repair never looks like it materialized
    /// unrelated work out of thin air.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repaired_from_task_id: Option<String>,
}

impl Default for AgenticTaskMetadata {
    fn default() -> Self {
        Self {
            workspace_root: None,
            title: None,
            plan_node_id: None,
            derived_from_task_id: None,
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
            blocked_since: None,
            blocked_pump_count: None,
            stalled: None,
            completion_criteria_detail: None,
            phase_population_attempts: std::collections::BTreeMap::new(),
            external_read_requests: Vec::new(),
            lane_state: None,
            scoped_tools: Vec::new(),
            proposed_completion_criteria: None,
            intended_soul_id: None,
            intake_notes: None,
            planning_repair_context: None,
            completion_criteria_source: None,
            prerequisite_depth: 0,
            repaired_from_task_id: None,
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
/// passes. Persisted on the task record and serialized into both the worker
/// context package and the reviewer packet.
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
    /// Transport completed normally (`finish=stop`) but the reviewer payload
    /// was not a valid verdict.
    ReviewerVerdictParseFailure,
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
