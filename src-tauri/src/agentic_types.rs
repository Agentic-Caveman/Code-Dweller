use serde::{Deserialize, Serialize};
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

#[derive(Debug, Clone, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTaskInputs {
    #[serde(default)]
    pub source_inputs: Vec<ResolvedSourceInput>,
    pub output_root: ResolvedOutputRoot,
    #[serde(default)]
    pub dependency_inputs: Vec<ResolvedDependencyInput>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_state: Option<AgentLaneRecord>,
    #[serde(default)]
    pub scoped_tools: Vec<String>,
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
            lane_state: None,
            scoped_tools: Vec::new(),
        }
    }
}
