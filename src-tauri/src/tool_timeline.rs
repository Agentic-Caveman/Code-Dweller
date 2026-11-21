// ---------------------------------------------------------------------------
// tool_timeline — concrete, versioned schema for the shared tool-call timeline
//
// This module owns the *types* and the *validation/migration* boundary for the
// mode-neutral tool timeline that attaches to a chat assistant message. It is
// authority-side (Rust): the renderer only ever displays what these types
// describe, and persistence round-trips `ToolTimeline` as a concrete schema —
// never an opaque `serde_json::Value` blob.
//
// Step 1 scope (this pass): schema types, lifecycle status, correlation/host
// metadata, permission detail, sanitized target view, schema versioning, the
// validate/migrate boundary, and the redacting/truncating target-view builder.
// No runtime event wiring, no persistence wiring, no frontend changes.
// ---------------------------------------------------------------------------

#![allow(dead_code)] // Wired up in later steps (events, persistence, rendering).

use crate::sanitize::sanitize_content;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// Current on-disk schema version for a persisted `ToolTimeline`. Bump this when
/// the shape changes and add a migration arm in [`migrate_to_current`].
pub const TOOL_TIMELINE_SCHEMA_VERSION: u32 = 1;

// --- Field length caps for the frontend-facing sanitized target view --------
// Inputs are redacted *and* length-capped here, in Rust, before any value can
// reach a frontend-facing payload. Caps are deliberately small: the target view
// is a glanceable label, not the full argument record.
const MAX_PATH_CHARS: usize = 256;
const MAX_COMMAND_PREVIEW_CHARS: usize = 200;
const MAX_QUERY_CHARS: usize = 160;
const MAX_URL_CHARS: usize = 256;
const MAX_SUMMARY_CHARS: usize = 200;
const MAX_GENERIC_VALUE_CHARS: usize = 120;

// ---------------------------------------------------------------------------
// Lifecycle status — exactly one row per toolCallId transitions through these.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    PermissionRequired,
    Running,
    Success,
    Failed,
    Lost,
    Denied,
    Blocked,
    Repairing,
    Repaired,
    Review,
    Redirect,
    Cancelled,
}

impl ToolCallStatus {
    /// Terminal states never transition further.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            ToolCallStatus::Success
                | ToolCallStatus::Failed
                | ToolCallStatus::Lost
                | ToolCallStatus::Denied
                | ToolCallStatus::Blocked
                | ToolCallStatus::Review
                | ToolCallStatus::Redirect
                | ToolCallStatus::Cancelled
        )
    }
}

// ---------------------------------------------------------------------------
// Correlation + host metadata (backend-owned).
// ---------------------------------------------------------------------------

/// Display-only label for which subsystem produced a timeline. Never drives
/// render branching — the renderer uses one component for all sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolTimelineSource {
    Chat,
    Agentic,
    Code,
}

/// How a timeline (and every event feeding it) is correlated. `tool_call_id` is
/// the row key; the other ids are lookup indexes. `host_message_id` is assigned
/// and owned by the backend — never inferred on the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCorrelation {
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_message_id: Option<String>,
}

/// The assistant message a timeline renders inside, plus its correlation keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTimelineHost {
    pub message_id: String,
    pub source: ToolTimelineSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Sanitized target view — the ONLY input representation that reaches the
// frontend. Raw `call.arguments` is never forwarded.
// ---------------------------------------------------------------------------

/// A redacted, truncated, user-understandable view of a tool's inputs. Every
/// field has already passed through secret-redaction and length-capping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolTargetView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Always present: a one-line human label for the call.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_title: Option<String>,
    /// Model-stated intent for the call (redacted/capped), when it supplied
    /// one. Rendered as a detail row, never in the summary line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_intent: Option<String>,
    /// Backend-owned presentation for a verified host-managed process launch.
    /// It changes only the permission card's display; it carries no authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<PermissionPromptPresentation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionPromptTechnicalDetail {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub pre: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionPromptPresentation {
    pub language_server: String,
    pub purpose: String,
    pub project: String,
    pub operation: String,
    pub permission_scope: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub technical_details: Vec<PermissionPromptTechnicalDetail>,
}

// ---------------------------------------------------------------------------
// Permission detail — backend permission truth as carried on the row.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDetail {
    /// Canonical action class for the audit log (secondary in the UI).
    pub action_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_facing_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_facing_risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Tool output view — typed, NOT a raw Value passthrough. Heterogeneous tool
// output is reduced to named display fields plus a sanitized text fallback.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutputView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_count: Option<u32>,
    /// Sanitized/truncated fallback rendering for output that has no structured
    /// shape — so the timeline never needs a raw `Value`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
}

// ---------------------------------------------------------------------------
// Tool call — exactly one per toolCallId; lifecycle events mutate in place.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_call_id: String,
    pub tool_name: String,
    pub status: ToolCallStatus,
    pub target: ToolTargetView,
    pub correlation: ToolCorrelation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<ToolOutputView>,
    /// Typed per-operation semantic evidence (kind-tagged; file-edit diff view
    /// today, Flint per-command evidence later). Additive optional field —
    /// schema version stays 1; absent on all pre-existing rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantics: Option<crate::tool_semantics::ToolSemanticsView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Frontend retention bound dropped this row's heavy payloads; the full
    /// record remains in the execution logs, re-fetchable by `toolCallId` via
    /// `execution_tool_call_detail`. Additive optional field — schema stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_pruned: Option<bool>,
}

// ---------------------------------------------------------------------------
// Timeline items — prose narration vs. grouped tool calls.
// ---------------------------------------------------------------------------

/// Persisted checkpoint card for the tool timeline. Mirrors the frontend
/// `ToolWorkspaceCheckpoint` (src/lib/toolTimeline.ts) field-for-field in
/// camelCase. Display/session artifact only — never part of model-facing history.
/// All fields are tolerant (default/optional) so partial or older cards still load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolWorkspaceCheckpoint {
    #[serde(default)]
    pub checkpoint_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_checkpoint_id: Option<String>,
    #[serde(default)]
    pub collapsed_pairs: u32,
    #[serde(default)]
    pub retained_pairs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_workspace_tokens_before: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_workspace_tokens_after: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tool_workspace_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_tokens_before: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_tokens_after: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serialization_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_used: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serialization_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_prompt_footprint: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_inferred_usage_contribution: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolTimelineItem {
    /// Model-generated prose only. Tool I/O/permission metadata must NEVER land
    /// here — it belongs inside the keyed tool row.
    Progress { id: String, content: String },
    /// A round's reasoning, kept apart from `Progress` only so the renderer can
    /// tell thinking from narration. Mirrors the frontend `reasoning` item
    /// (src/lib/toolTimeline.ts). Display artifact only.
    Reasoning { id: String, content: String },
    ToolGroup {
        id: String,
        title: String,
        tools: Vec<ToolCall>,
    },
    /// Tool-workspace compaction marker (debug/visibility card). Carries no
    /// model-facing content; it is a display artifact only.
    Checkpoint {
        id: String,
        checkpoint: ToolWorkspaceCheckpoint,
    },
    /// A local turn whose committed baseline is already over the safe input
    /// threshold. Mirrors the frontend `SessionCompactionRequired`
    /// (src/lib/toolTimeline.ts). Display/session artifact only.
    #[serde(rename_all = "camelCase")]
    CompactionRequired {
        id: String,
        compaction: SessionCompactionRequired,
    },
    /// WS8 periodic-synthesis anchor row. Mirrors the frontend `SegmentAnchor`.
    #[serde(rename_all = "camelCase")]
    Anchor { id: String, anchor: SegmentAnchor },
    /// A compact, clickable reference to an artifact rendered elsewhere (the
    /// Viewport → Artifacts tab, or the workflow DAG review surface). Mirrors
    /// the frontend's flat artifactLink item.
    #[serde(rename_all = "camelCase")]
    ArtifactLink {
        id: String,
        artifact_type: ArtifactLinkType,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workflow_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase_count: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_count: Option<u32>,
    },
    /// Inline code-mode diff card with its terminal-state lifecycle fallback.
    #[serde(rename_all = "camelCase")]
    DiffCard {
        id: String,
        path: String,
        added: u32,
        removed: u32,
        lifecycle: DiffCardLifecycle,
        /// Durable turn-edit evidence reference.  Optional so pre-evidence v1
        /// cards continue to deserialize unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence_id: Option<String>,
        /// Coverage marker for mutations that are intentionally not exact-turn
        /// undoable. Legacy cards omit it and remain readable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coverage: Option<String>,
    },
    /// A browser screenshot retained by the native session asset store. The
    /// saved timeline carries a reference, never inline PNG bytes. Replay is
    /// possible after a scheduled run, even with no mounted chat frontend.
    #[serde(rename_all = "camelCase")]
    BrowserCapture {
        id: String,
        session_id: String,
        asset_id: String,
        sha256: String,
        width: u32,
        height: u32,
        captured_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    /// A generated image, from placeholder to result. The card carries
    /// identity and a pointer to the durable file — never image bytes:
    /// `imageBase64` is live display transport only, and a frame that reaches
    /// this boundary is dropped here rather than persisted into a session
    /// file (matching the frontend load normalizer).
    #[serde(rename_all = "camelCase")]
    ImageCard(ImageCard),
}

/// A local turn whose committed baseline is already over the safe input
/// threshold. Transient tool pairs may have been reclaimed once, but the
/// session still needs compaction at the next turn boundary. Field-for-field
/// mirror of the frontend `SessionCompactionRequired`, which itself mirrors
/// the `sessionCompactionRequired` event payload (inference.rs). Field types
/// follow the producing backend (`ToolWorkspacePressureEscalation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionRequired {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub committed_baseline_tokens: u32,
    pub live_workspace_tokens: u32,
    pub projected_tokens: u32,
    pub trigger_threshold: u32,
    pub reclaimed_pairs: u32,
    pub projected_tokens_after_reclaim: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Lifecycle of a WS8 synthesis anchor row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentAnchorStatus {
    #[default]
    Running,
    Recorded,
    Rejected,
}

/// How the anchor's tool calls fold into context: appended to, or replacing
/// the segment's prior tool workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentAnchorToolCallCompaction {
    Append,
    Replace,
}

/// Field-for-field mirror of the frontend `SegmentAnchor`
/// (src/lib/toolTimeline.ts), which mirrors the anchor lifecycle event payload
/// (`tool_segment_anchors.rs::anchor_event_payload`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SegmentAnchor {
    pub segment_index: u32,
    pub status: SegmentAnchorStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    /// Why the gate fired — call count or context pressure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_pressure_at_creation: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_compaction: Option<SegmentAnchorToolCallCompaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_tool_call_count: Option<u32>,
    /// Set only on rejection, so a failed synthesis is legible rather than
    /// silent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_phase: Option<String>,
}

/// Which destination surface an artifactLink opens. Values are the frontend's
/// snake_case strings (`implementation_plan`, `workflow_plan`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactLinkType {
    ImplementationPlan,
    WorkflowPlan,
}

/// Terminal-state fallback lifecycle of an inline diff card, driven by the
/// backend code-mode events (codeModePendingDiff / codeModeDiffApplied /
/// codeModeDiffUndone / codeModeDiffRejected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffCardLifecycle {
    Pending,
    Applied,
    Undone,
    Rejected,
}

/// A generated-image card. Field-for-field mirror of the frontend
/// `ImageCardItem` minus `imageBase64`: the frame is live display transport
/// only and must never persist (see [`ToolTimelineItem::ImageCard`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImageCard {
    pub id: String,
    pub status: ImageCardStatus,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// True while the live card held a progressive frame rather than the
    /// result; persistence always settles it to false/absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageCardStatus {
    #[default]
    Generating,
    Ready,
    Failed,
}

// ---------------------------------------------------------------------------
// Top-level timeline.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTimeline {
    /// Defaults to 0 when absent so a version-less blob is *detected* (and
    /// rejected as `MissingVersion`) rather than silently deserializing.
    #[serde(default)]
    pub schema_version: u32,
    pub host: ToolTimelineHost,
    #[serde(default)]
    pub items: Vec<ToolTimelineItem>,
}

// ---------------------------------------------------------------------------
// Validation / migration boundary.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolTimelineError {
    /// serde could not deserialize the JSON into the typed schema, or a
    /// structural invariant (non-empty ids/titles) was violated.
    Malformed(String),
    /// `schemaVersion` was absent (deserialized to 0).
    MissingVersion,
    /// `schemaVersion` is newer than this binary understands.
    UnsupportedVersion(u32),
}

impl fmt::Display for ToolTimelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolTimelineError::Malformed(detail) => {
                write!(f, "malformed tool timeline: {detail}")
            }
            ToolTimelineError::MissingVersion => {
                write!(f, "tool timeline is missing schemaVersion")
            }
            ToolTimelineError::UnsupportedVersion(version) => {
                write!(
                    f,
                    "tool timeline schemaVersion {version} is newer than supported ({TOOL_TIMELINE_SCHEMA_VERSION})"
                )
            }
        }
    }
}

impl std::error::Error for ToolTimelineError {}

fn normalize_legacy_statuses(value: &mut Value) -> usize {
    let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut migrated = 0;
    for item in items {
        if item.get("kind").and_then(Value::as_str) != Some("toolGroup") {
            continue;
        }
        let Some(tools) = item.get_mut("tools").and_then(Value::as_array_mut) else {
            continue;
        };
        for tool in tools {
            if tool.get("status").and_then(Value::as_str) == Some("execution_failed") {
                if let Some(object) = tool.as_object_mut() {
                    object.insert("status".to_string(), Value::String("failed".to_string()));
                    migrated += 1;
                }
            }
        }
    }
    migrated
}

fn drop_unparseable_items(value: &mut Value) -> usize {
    let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) else {
        return 0;
    };
    let before = items.len();
    items.retain(|item| serde_json::from_value::<ToolTimelineItem>(item.clone()).is_ok());
    before.saturating_sub(items.len())
}

/// Structural + version validation for an already-deserialized timeline.
pub fn validate_timeline(timeline: &ToolTimeline) -> Result<(), ToolTimelineError> {
    match timeline.schema_version {
        0 => return Err(ToolTimelineError::MissingVersion),
        v if v == TOOL_TIMELINE_SCHEMA_VERSION => {}
        v => return Err(ToolTimelineError::UnsupportedVersion(v)),
    }

    if timeline.host.message_id.trim().is_empty() {
        return Err(ToolTimelineError::Malformed(
            "host.messageId must not be empty".to_string(),
        ));
    }

    for (index, item) in timeline.items.iter().enumerate() {
        match item {
            ToolTimelineItem::Progress { id, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (progress) must not be empty"
                    )));
                }
            }
            ToolTimelineItem::Reasoning { id, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (reasoning) must not be empty"
                    )));
                }
            }
            ToolTimelineItem::ToolGroup { id, tools, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (toolGroup) must not be empty"
                    )));
                }
                for tool in tools {
                    if tool.tool_call_id.trim().is_empty() {
                        return Err(ToolTimelineError::Malformed(format!(
                            "items[{index}] tool has empty toolCallId"
                        )));
                    }
                    if tool.correlation.tool_call_id != tool.tool_call_id {
                        return Err(ToolTimelineError::Malformed(format!(
                            "items[{index}] tool '{}' correlation.toolCallId mismatch",
                            tool.tool_call_id
                        )));
                    }
                    if tool.tool_name.trim().is_empty() {
                        return Err(ToolTimelineError::Malformed(format!(
                            "items[{index}] tool '{}' has empty toolName",
                            tool.tool_call_id
                        )));
                    }
                }
            }
            ToolTimelineItem::Checkpoint { id, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (checkpoint) must not be empty"
                    )));
                }
            }
            ToolTimelineItem::CompactionRequired { id, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (compactionRequired) must not be empty"
                    )));
                }
            }
            ToolTimelineItem::Anchor { id, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (anchor) must not be empty"
                    )));
                }
            }
            ToolTimelineItem::ArtifactLink {
                id,
                label,
                artifact_type,
                workflow_id,
                revision_id,
                ..
            } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (artifactLink) must not be empty"
                    )));
                }
                if label.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}] artifactLink must have a label"
                    )));
                }
                // Mirrors the frontend normalize rule: a workflow-plan link is
                // only routable with its workflow and revision ids.
                if *artifact_type == ArtifactLinkType::WorkflowPlan {
                    let missing = |value: &Option<String>| {
                        value.as_deref().map(str::trim).unwrap_or("").is_empty()
                    };
                    if missing(workflow_id) || missing(revision_id) {
                        return Err(ToolTimelineError::Malformed(format!(
                            "items[{index}] workflow_plan artifactLink requires workflowId and revisionId"
                        )));
                    }
                }
            }
            ToolTimelineItem::DiffCard { id, path, .. } => {
                if id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}].id (diffCard) must not be empty"
                    )));
                }
                if path.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}] diffCard must have a path"
                    )));
                }
            }
            ToolTimelineItem::BrowserCapture { id, session_id, asset_id, sha256, .. } => {
                if id.trim().is_empty() || session_id.trim().is_empty()
                    || asset_id.trim().is_empty() || sha256.trim().is_empty()
                {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}] browserCapture requires id, sessionId, assetId, sha256"
                    )));
                }
            }
            ToolTimelineItem::ImageCard(card) => {
                if card.id.trim().is_empty() {
                    return Err(ToolTimelineError::Malformed(format!(
                        "items[{index}] imageCard must have an id"
                    )));
                }
            }
        }
    }

    Ok(())
}

/// Migrate an older but recognized timeline up to the current schema version.
/// Only v1 exists today, so this is the seam where future `v1 -> v2` upgrades
/// slot in. Missing/unknown versions are surfaced as errors, not guessed.
pub fn migrate_to_current(timeline: ToolTimeline) -> Result<ToolTimeline, ToolTimelineError> {
    match timeline.schema_version {
        0 => Err(ToolTimelineError::MissingVersion),
        v if v == TOOL_TIMELINE_SCHEMA_VERSION => Ok(timeline),
        // Example future arm:
        //   1 => { /* upgrade fields */; timeline.schema_version = 2; migrate_to_current(timeline) }
        v => Err(ToolTimelineError::UnsupportedVersion(v)),
    }
}

/// Boundary helper: deserialize JSON into the typed schema, then validate. This
/// is how the persistence layer will turn the on-disk JSON into a concrete
/// `ToolTimeline`. There is no `Value` passthrough — the typed value is the
/// product.
pub fn timeline_from_json(value: &Value) -> Result<ToolTimeline, ToolTimelineError> {
    let mut normalized = value.clone();
    let migrated = normalize_legacy_statuses(&mut normalized);
    if migrated > 0 {
        eprintln!(
            "[tool_timeline] migrated {migrated} legacy execution_failed status value(s) to failed"
        );
    }
    let timeline: ToolTimeline = match serde_json::from_value(normalized.clone()) {
        Ok(timeline) => timeline,
        Err(error) => {
            let dropped = drop_unparseable_items(&mut normalized);
            if dropped == 0 {
                return Err(ToolTimelineError::Malformed(error.to_string()));
            }
            if normalized
                .get("items")
                .and_then(Value::as_array)
                .map_or(true, Vec::is_empty)
            {
                return Err(ToolTimelineError::Malformed(error.to_string()));
            }
            eprintln!("[tool_timeline] dropped {dropped} malformed timeline item(s) on load");
            serde_json::from_value(normalized)
                .map_err(|_| ToolTimelineError::Malformed(error.to_string()))?
        }
    };
    validate_timeline(&timeline)?;
    Ok(timeline)
}

/// Optional-field load boundary: `None`/`null` is a valid absent timeline (no
/// error); anything present must parse and validate.
pub fn timeline_from_optional_json(
    value: Option<&Value>,
) -> Result<Option<ToolTimeline>, ToolTimelineError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(present) => timeline_from_json(present).map(Some),
    }
}

// ---------------------------------------------------------------------------
// Sanitized target-view builder.
// ---------------------------------------------------------------------------

/// Redact secrets, collapse to a single line, and length-cap a string for a
/// frontend-facing label. `single_line` is used for command/query previews
/// where embedded newlines would break the one-line affordance.
fn redact_and_cap(raw: &str, max_chars: usize, single_line: bool) -> String {
    let sanitized = sanitize_content(raw);
    let collapsed = if single_line {
        sanitized.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        sanitized.trim().to_string()
    };
    cap_chars(&collapsed, max_chars)
}

/// Truncate to at most `max_chars` characters (not bytes), appending an
/// ellipsis when content was removed.
fn cap_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn str_arg(args: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
}

fn first_str_arg(args: &BTreeMap<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| str_arg(args, key))
}

fn filename_of(path: &str) -> &str {
    path.rsplit(|c| c == '/' || c == '\\')
        .find(|segment| !segment.is_empty())
        .unwrap_or(path)
}

/// Build the sanitized, truncated, redacted target view for a tool call. This
/// is the single place where raw inputs are turned into the frontend-facing
/// representation; callers must never forward `args` directly.
pub fn build_target_view(tool_name: &str, args: &BTreeMap<String, Value>) -> ToolTargetView {
    let mut view = build_target_view_inner(tool_name, args);
    // The model's stated intent is detail-row material, never headline
    // material: it belongs with the other expanded details, not
    // crammed into the one-line summary.
    let mcp_agent_intent = tool_name
        .starts_with(crate::mcp::MCP_TOOL_PREFIX)
        .then(|| crate::mcp::agent_intent_field_name(tool_name))
        .flatten()
        .and_then(|key| str_arg(args, &key));
    view.agent_intent = mcp_agent_intent
        .or_else(|| first_str_arg(args, &["agentIntent", "agent_intent", "__agentIntent"]))
        .map(|value| redact_and_cap(&value, MAX_GENERIC_VALUE_CHARS, true))
        .filter(|value| !value.trim().is_empty());
    view
}

fn build_target_view_inner(tool_name: &str, args: &BTreeMap<String, Value>) -> ToolTargetView {
    match tool_name {
        "validate_project" => {
            let command_preview = args
                .get("validationCommandPreview")
                .and_then(|value| serde_json::to_string(value).ok())
                .or_else(|| {
                    args.get("validationConfigurationError")
                        .and_then(|value| serde_json::to_string(value).ok())
                })
                .map(|value| redact_and_cap(&value, MAX_COMMAND_PREVIEW_CHARS, true));
            ToolTargetView {
                command_preview,
                summary: "Validate project with manifest commands".to_string(),
                ..Default::default()
            }
        }
        "read_file"
        | "read_file_range"
        | "read_around_match"
        | "read_json"
        | "search_large_file"
        | "read_large_file_range" => {
            let path = first_str_arg(args, &["path", "file"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match &path {
                Some(p) => format!("Read {}", filename_of(p)),
                None => "Read file".to_string(),
            };
            ToolTargetView {
                path,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "list_directory" => {
            let path = first_str_arg(args, &["path", "dir", "directory"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match &path {
                Some(p) => format!("List {p}"),
                None => "List directory".to_string(),
            };
            ToolTargetView {
                path,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "knowledge_search" => {
            let query = first_str_arg(args, &["query"])
                .map(|value| redact_and_cap(&value, MAX_COMMAND_PREVIEW_CHARS, true));
            let summary = match &query {
                Some(q) => format!("Search memory for {q}"),
                None => "Search memory".to_string(),
            };
            ToolTargetView {
                query,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "knowledge_query" => {
            let query = first_str_arg(args, &["context", "type"])
                .map(|value| redact_and_cap(&value, MAX_COMMAND_PREVIEW_CHARS, true));
            let summary = match &query {
                Some(q) => format!("Query memory for {q}"),
                None => "Query memory".to_string(),
            };
            ToolTargetView {
                query,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "knowledge_write" => {
            let node_id = first_str_arg(args, &["nodeId"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let title = first_str_arg(args, &["title"])
                .map(|value| redact_and_cap(&value, MAX_SUMMARY_CHARS, true));
            let summary = match (&node_id, &title) {
                (Some(id), Some(title)) => format!("Write memory {id} ({title})"),
                (Some(id), None) => format!("Write memory {id}"),
                (None, Some(title)) => format!("Write memory {title}"),
                (None, None) => "Write memory node".to_string(),
            };
            ToolTargetView {
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "write_file" | "write_file_chunked" => {
            let path = first_str_arg(args, &["path", "file"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match &path {
                Some(p) => format!("Write {}", filename_of(p)),
                None => "Write file".to_string(),
            };
            ToolTargetView {
                path,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        // Dedicated arm: the generic fallback would preview old_string/new_string
        // bodies into the summary — edit content does not belong in a label.
        "edit_file" => {
            let path = first_str_arg(args, &["path", "file"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match &path {
                Some(p) => format!("Edit {}", filename_of(p)),
                None => "Edit file".to_string(),
            };
            ToolTargetView {
                path,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "run_command" => {
            let command_preview = first_str_arg(args, &["command", "cmd"])
                .map(|value| redact_and_cap(&value, MAX_COMMAND_PREVIEW_CHARS, true));
            let cwd = first_str_arg(args, &["cwd", "workingDirectory", "working_directory"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match &command_preview {
                Some(c) => format!("Ran {c}"),
                None => "Ran command".to_string(),
            };
            ToolTargetView {
                command_preview,
                cwd,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "search_files" | "search" | "grep_search" | "search_large_file_query" => {
            let query = first_str_arg(args, &["keyword", "query", "pattern", "q"])
                .map(|value| redact_and_cap(&value, MAX_QUERY_CHARS, true));
            let path = first_str_arg(args, &["path", "dir", "directory"])
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match (&query, &path) {
                (Some(q), Some(p)) => format!("Searched \"{q}\" in {p}"),
                (Some(q), None) => format!("Searched \"{q}\""),
                (None, Some(p)) => format!("Searched {p}"),
                (None, None) => "Searched files".to_string(),
            };
            ToolTargetView {
                query,
                path,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        // `context_search` carries its work inside a `queries` array, so the
        // unknown-tool fallback (string args only) renders a bare "Used
        // context_search" with no pattern and no path — the row cannot be read
        // back as evidence of what was searched. Summarize the batch instead.
        "context_search" => {
            let queries = args.get("queries").and_then(Value::as_array);
            let entries: Vec<&serde_json::Map<String, Value>> = queries
                .map(|list| list.iter().filter_map(Value::as_object).collect())
                .unwrap_or_default();
            let first_str = |object: &serde_json::Map<String, Value>, key: &str| {
                object.get(key).and_then(Value::as_str).map(str::to_string)
            };
            // A query without an explicit path searches the working root; the
            // tool defaults it to "." and the label must say so, not go blank.
            let query = entries
                .first()
                .and_then(|object| first_str(object, "pattern"))
                .map(|value| redact_and_cap(&value, MAX_QUERY_CHARS, true));
            let path = entries
                .first()
                .and_then(|object| first_str(object, "path"))
                .or_else(|| entries.first().map(|_| ".".to_string()))
                .map(|value| redact_and_cap(&value, MAX_PATH_CHARS, true));
            let summary = match (&query, &path, entries.len()) {
                (Some(q), Some(p), 1) => format!("Searched \"{q}\" in {p}"),
                (Some(q), None, 1) => format!("Searched \"{q}\""),
                (Some(q), Some(p), n) => format!("Searched \"{q}\" in {p} (+{} more)", n - 1),
                (Some(q), None, n) => format!("Searched \"{q}\" (+{} more)", n - 1),
                (None, _, 0) => "Context search".to_string(),
                (None, _, n) => format!("Context search ({n} patterns)"),
            };
            ToolTargetView {
                query,
                path,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "http_request" | "fetch" | "web_request" => {
            let url = first_str_arg(args, &["url", "uri", "endpoint"])
                .map(|value| redact_and_cap(&value, MAX_URL_CHARS, true));
            let method = first_str_arg(args, &["method"]).map(|m| m.to_uppercase());
            let summary = match (&method, &url) {
                (Some(m), Some(u)) => format!("{m} {u}"),
                (None, Some(u)) => format!("Request {u}"),
                _ => "HTTP request".to_string(),
            };
            ToolTargetView {
                url,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "browser_navigate" => {
            let url = first_str_arg(args, &["url"])
                .map(|value| redact_and_cap(&value, MAX_URL_CHARS, true));
            let summary = match &url {
                Some(url) => format!("Open {url}"),
                None => "Open page".to_string(),
            };
            ToolTargetView {
                url,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "browser_search" => {
            let query = first_str_arg(args, &["query"])
                .map(|value| redact_and_cap(&value, MAX_QUERY_CHARS, true));
            let summary = match &query {
                Some(query) => format!("Search the web for {query}"),
                None => "Search the web".to_string(),
            };
            ToolTargetView {
                query,
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
        "browser_scrape" => simple_target("Read page content"),
        "browser_screenshot" => simple_target("Take browser screenshot"),
        "browser_snapshot" => simple_target("Inspect page controls"),
        "browser_eval" => simple_target("Evaluate page JavaScript"),
        "browser_click" => simple_target("Click page element"),
        "browser_fill" => simple_target("Fill page field"),
        "browser_select" => simple_target("Select page option"),
        "browser_scroll" => simple_target("Scroll page"),
        "browser_press_key" => {
            let key = first_str_arg(args, &["key"])
                .map(|value| redact_and_cap(&value, MAX_GENERIC_VALUE_CHARS, true));
            let summary = key
                .map(|key| format!("Press {key}"))
                .unwrap_or_else(|| "Press browser key".to_string());
            simple_target(&summary)
        }
        "browser_wait_for" => simple_target("Wait for page"),
        "browser_tabs" => simple_target("List or select browser tabs"),
        "browser_set_viewport" => simple_target("Resize background browser viewport"),
        "debug_attach" => simple_target("Attach browser debugger"),
        "debug_dom" => simple_target("Inspect browser DOM"),
        "debug_console" => simple_target("Read browser console"),
        "debug_network" => simple_target("Read browser network activity"),
        "debug_screenshot" => simple_target("Take debug screenshot"),
        "debug_eval" => simple_target("Evaluate page state"),
        "debug_drive" => simple_target("Interact with debug target"),
        "debug_detach" => simple_target("Detach browser debugger"),
        _ => {
            // Unknown tool: never forward raw args. Surface a redacted, capped,
            // compact key=value preview of string args so the user can still see
            // roughly what was asked, with secrets stripped.
            let preview = compact_arg_preview(tool_name, args);
            let summary = if preview.is_empty() {
                format!("Used {tool_name}")
            } else {
                format!("Used {tool_name} ({preview})")
            };
            ToolTargetView {
                summary: cap_chars(&summary, MAX_SUMMARY_CHARS),
                ..Default::default()
            }
        }
    }
}

pub(crate) fn sanitize_activity_title(raw: &str) -> Option<String> {
    let title = redact_and_cap(raw.trim(), 100, true);
    (!title.trim().is_empty()).then_some(title)
}

fn simple_target(summary: &str) -> ToolTargetView {
    ToolTargetView {
        summary: cap_chars(summary, MAX_SUMMARY_CHARS),
        ..Default::default()
    }
}

/// Present-tense action label for a *pending* permission prompt.
///
/// `build_target_view` writes summaries for the timeline, where the call has
/// already happened ("Ran cargo test"). A permission prompt asks about a call
/// that has not run yet, so the same summary has to read in the present tense
/// ("Run cargo test"). Only two verbs in the summary vocabulary are past tense;
/// every other summary is already present tense or a noun phrase, so this
/// normalizes tense rather than introducing a second label vocabulary.
pub fn permission_action_label(target: &ToolTargetView) -> String {
    const PAST_TO_PRESENT: &[(&str, &str)] = &[("Ran ", "Run "), ("Searched ", "Search ")];
    let summary = target.summary.trim();
    for (past, present) in PAST_TO_PRESENT {
        if let Some(rest) = summary.strip_prefix(past) {
            return format!("{present}{rest}");
        }
    }
    summary.to_string()
}

/// Redacted, capped `key=value` preview of an unknown tool's string args.
/// `agentIntent` is excluded — it has its own structured field and detail row.
fn compact_arg_preview(tool_name: &str, args: &BTreeMap<String, Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mcp_agent_intent = tool_name
        .starts_with(crate::mcp::MCP_TOOL_PREFIX)
        .then(|| crate::mcp::agent_intent_field_name(tool_name))
        .flatten();
    for (key, value) in args {
        if key == "agentIntent"
            || key == "agent_intent"
            || key == "__agentIntent"
            || mcp_agent_intent.as_deref() == Some(key.as_str())
        {
            continue;
        }
        if let Some(text) = value.as_str() {
            let redacted = redact_and_cap(text, MAX_GENERIC_VALUE_CHARS, true);
            if !redacted.trim().is_empty() {
                parts.push(format!("{key}={redacted}"));
            }
        }
        if parts.len() >= 3 {
            break;
        }
    }
    cap_chars(&parts.join(", "), MAX_SUMMARY_CHARS)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn permission_action_label_reads_a_pending_call_in_the_present_tense() {
        let ran = build_target_view("run_command", &args(&[("command", json!("cargo test"))]));
        assert_eq!(ran.summary, "Ran cargo test");
        assert_eq!(permission_action_label(&ran), "Run cargo test");

        let searched = build_target_view(
            "search_files",
            &args(&[("query", json!("todo")), ("path", json!("E:/project"))]),
        );
        assert_eq!(searched.summary, "Searched \"todo\" in E:/project");
        assert_eq!(permission_action_label(&searched), "Search \"todo\" in E:/project");

        let bare = build_target_view("run_command", &BTreeMap::new());
        assert_eq!(permission_action_label(&bare), "Run command");
    }

    #[test]
    fn permission_action_label_leaves_present_tense_summaries_alone() {
        for (tool, call_args, expected) in [
            (
                "read_file",
                args(&[("path", json!("C:/Users/alice/.codex/AGENTS.md"))]),
                "Read AGENTS.md",
            ),
            ("write_file", args(&[("path", json!("E:/project/notes.md"))]), "Write notes.md"),
            ("edit_file", args(&[("path", json!("E:/project/notes.md"))]), "Edit notes.md"),
            ("list_directory", args(&[("path", json!("E:/project"))]), "List E:/project"),
            ("browser_scrape", BTreeMap::new(), "Read page content"),
        ] {
            let target = build_target_view(tool, &call_args);
            assert_eq!(permission_action_label(&target), expected, "tool {tool}");
        }
    }

    fn valid_timeline() -> ToolTimeline {
        ToolTimeline {
            schema_version: TOOL_TIMELINE_SCHEMA_VERSION,
            host: ToolTimelineHost {
                message_id: "assistant-1".to_string(),
                source: ToolTimelineSource::Chat,
                request_id: Some("chat-req-1".to_string()),
            },
            items: vec![
                ToolTimelineItem::Progress {
                    id: "progress-1".to_string(),
                    content: "Looking at the IPC graph.".to_string(),
                },
                ToolTimelineItem::ToolGroup {
                    id: "group-1".to_string(),
                    title: "Read 1 file".to_string(),
                    tools: vec![ToolCall {
                        tool_call_id: "call-1".to_string(),
                        tool_name: "read_file".to_string(),
                        status: ToolCallStatus::Success,
                        target: build_target_view(
                            "read_file",
                            &args(&[("path", json!("E:\\code_dweller_dev\\electron\\main.ts"))]),
                        ),
                        correlation: ToolCorrelation {
                            tool_call_id: "call-1".to_string(),
                            request_id: Some("chat-req-1".to_string()),
                            host_message_id: Some("assistant-1".to_string()),
                        },
                        runtime: None,
                        output: Some(ToolOutputView {
                            text: Some("import ...".to_string()),
                            ..Default::default()
                        }),
                        semantics: None,
                        error: None,
                        permission: Some(PermissionDetail {
                            action_class: "action:read-file".to_string(),
                            decision: Some("allow".to_string()),
                            scope: Some("once".to_string()),
                            user_facing_title: Some("Local read/inspect".to_string()),
                            user_facing_risk: Some("Normal read-only access.".to_string()),
                            reason: Some("read-only tool".to_string()),
                        }),
                        started_at: Some("2026-06-09T10:00:00Z".to_string()),
                        updated_at: Some("2026-06-09T10:00:01Z".to_string()),
                        detail_pruned: None,
                    }],
                },
            ],
        }
    }

    // --- Validation -------------------------------------------------------

    #[test]
    fn valid_timeline_round_trips_and_validates() {
        let timeline = valid_timeline();
        assert!(validate_timeline(&timeline).is_ok());

        // Round-trip through JSON and back into the typed schema.
        let as_json = serde_json::to_value(&timeline).unwrap();
        let parsed = timeline_from_json(&as_json).expect("valid timeline parses");
        assert_eq!(parsed, timeline);
    }

    #[test]
    fn missing_version_is_rejected() {
        let mut as_json = serde_json::to_value(valid_timeline()).unwrap();
        as_json.as_object_mut().unwrap().remove("schemaVersion");
        let err = timeline_from_json(&as_json).unwrap_err();
        assert_eq!(err, ToolTimelineError::MissingVersion);
    }

    #[test]
    fn unknown_future_version_is_rejected() {
        let mut as_json = serde_json::to_value(valid_timeline()).unwrap();
        as_json.as_object_mut().unwrap().insert(
            "schemaVersion".to_string(),
            json!(TOOL_TIMELINE_SCHEMA_VERSION + 99),
        );
        let err = timeline_from_json(&as_json).unwrap_err();
        assert_eq!(
            err,
            ToolTimelineError::UnsupportedVersion(TOOL_TIMELINE_SCHEMA_VERSION + 99)
        );
    }

    #[test]
    fn malformed_serde_shape_is_rejected() {
        // `status` is not a valid ToolCallStatus -> serde fails -> Malformed.
        let bad = json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": [{
                "kind": "toolGroup",
                "id": "g1",
                "title": "x",
                "tools": [{
                    "toolCallId": "c1",
                    "toolName": "read_file",
                    "status": "not_a_real_status",
                    "target": { "summary": "Read file" },
                    "correlation": { "toolCallId": "c1" }
                }]
            }]
        });
        let err = timeline_from_json(&bad).unwrap_err();
        assert!(matches!(err, ToolTimelineError::Malformed(_)));
    }

    #[test]
    fn legacy_execution_failed_status_migrates_to_failed() {
        let parsed = timeline_from_json(&timeline_with_status("execution_failed"))
            .expect("legacy execution_failed must migrate");
        let status = match &parsed.items[0] {
            ToolTimelineItem::ToolGroup { tools, .. } => tools[0].status,
            _ => panic!("expected toolGroup"),
        };
        assert_eq!(status, ToolCallStatus::Failed);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["items"][0]["tools"][0]["status"],
            json!("failed")
        );
    }

    #[test]
    fn malformed_item_is_dropped_without_losing_valid_timeline_items() {
        let mixed = json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": [
                { "kind": "progress", "id": "p1", "content": "Started." },
                {
                    "kind": "toolGroup",
                    "id": "bad",
                    "title": "bad",
                    "tools": [{
                        "toolCallId": "bad-call",
                        "toolName": "read_file",
                        "status": "not_a_real_status",
                        "target": { "summary": "Read file" },
                        "correlation": { "toolCallId": "bad-call" }
                    }]
                },
                {
                    "kind": "toolGroup",
                    "id": "good",
                    "title": "good",
                    "tools": [{
                        "toolCallId": "good-call",
                        "toolName": "read_file",
                        "status": "success",
                        "target": { "summary": "Read file" },
                        "correlation": { "toolCallId": "good-call" }
                    }]
                }
            ]
        });
        let parsed = timeline_from_json(&mixed).expect("valid items should be preserved");
        assert_eq!(parsed.items.len(), 2);
        assert!(matches!(parsed.items[0], ToolTimelineItem::Progress { .. }));
        match &parsed.items[1] {
            ToolTimelineItem::ToolGroup { id, tools, .. } => {
                assert_eq!(id, "good");
                assert_eq!(tools[0].status, ToolCallStatus::Success);
            }
            other => panic!("expected preserved toolGroup, got {other:?}"),
        }
    }

    #[test]
    fn structural_invariant_violation_is_malformed() {
        // Well-typed JSON, but an empty toolCallId violates the row-key invariant.
        let bad = json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": [{
                "kind": "toolGroup",
                "id": "g1",
                "title": "x",
                "tools": [{
                    "toolCallId": "",
                    "toolName": "read_file",
                    "status": "success",
                    "target": { "summary": "Read file" },
                    "correlation": { "toolCallId": "" }
                }]
            }]
        });
        let err = timeline_from_json(&bad).unwrap_err();
        assert!(matches!(err, ToolTimelineError::Malformed(_)));
    }

    #[test]
    fn correlation_key_mismatch_is_malformed() {
        let mut timeline = valid_timeline();
        if let Some(ToolTimelineItem::ToolGroup { tools, .. }) = timeline.items.last_mut() {
            tools[0].correlation.tool_call_id = "different".to_string();
        }
        let err = validate_timeline(&timeline).unwrap_err();
        assert!(matches!(err, ToolTimelineError::Malformed(_)));
    }

    #[test]
    fn absent_timeline_is_ok_none() {
        assert_eq!(timeline_from_optional_json(None), Ok(None));
        assert_eq!(timeline_from_optional_json(Some(&Value::Null)), Ok(None));
    }

    // --- B7: checkpoint timeline variant loads instead of quarantining --------

    fn checkpoint_timeline_json() -> Value {
        json!({
            "schemaVersion": 1,
            "host": { "messageId": "assistant-1", "source": "chat" },
            "items": [
                { "kind": "progress", "id": "progress-1", "content": "Auditing." },
                {
                    "kind": "checkpoint",
                    "id": "checkpoint-1",
                    "checkpoint": {
                        "checkpointId": "twc-1-abc",
                        "collapsedPairs": 2,
                        "retainedPairs": 1,
                        "toolWorkspaceTokensBefore": 4048,
                        "toolWorkspaceTokensAfter": 1842,
                        "serializationChannel": "user-envelope",
                        "fallbackUsed": true,
                        "checkpointReason": "checkpoint_threshold",
                        "checkpointTrigger": "context_pressure",
                        "compactedPromptFootprint": 1842,
                        "internal": true
                    }
                }
            ]
        })
    }

    #[test]
    fn checkpoint_item_round_trips_and_validates() {
        // This is exactly the shape that previously failed on load with
        // "unknown variant checkpoint, expected progress or toolGroup".
        let parsed = timeline_from_json(&checkpoint_timeline_json())
            .expect("checkpoint timeline parses and validates");
        assert_eq!(parsed.items.len(), 2);
        match &parsed.items[1] {
            ToolTimelineItem::Checkpoint { id, checkpoint } => {
                assert_eq!(id, "checkpoint-1");
                assert_eq!(checkpoint.collapsed_pairs, 2);
                assert_eq!(checkpoint.retained_pairs, 1);
                assert_eq!(
                    checkpoint.serialization_channel.as_deref(),
                    Some("user-envelope")
                );
                assert_eq!(checkpoint.compacted_prompt_footprint, Some(1842));
                assert_eq!(checkpoint.internal, Some(true));
            }
            other => panic!("expected checkpoint item, got {other:?}"),
        }

        // Round-trips back to JSON and reparses identically (no field loss).
        let reserialized = serde_json::to_value(&parsed).unwrap();
        let reparsed = timeline_from_json(&reserialized).expect("re-parse");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn optional_checkpoint_timeline_loads_without_quarantine() {
        // Mirrors the session loader entry point (sessions.rs deserialize_tool_timeline).
        let parsed = timeline_from_optional_json(Some(&checkpoint_timeline_json()))
            .expect("checkpoint timeline must load, not quarantine");
        assert!(parsed.is_some());
    }

    // --- Schema contract: every frontend-persistable item kind roundtrips ----
    // The frontend union (src/lib/toolTimeline.ts) also persists reasoning /
    // compactionRequired / anchor / artifactLink / diffCard / imageCard rows.
    // These tests use the exact JSON shapes the frontend save path emits
    // (serializeSessionMessages -> save_session -> deserialize_tool_timeline).

    fn timeline_with_items(items: Value) -> Value {
        json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": items,
        })
    }

    #[test]
    fn progress_item_round_trips() {
        let parsed = timeline_from_json(&timeline_with_items(json!([
            { "kind": "progress", "id": "p1", "content": "Reading the graph." }
        ])))
        .expect("progress parses");
        assert_eq!(parsed.items.len(), 1);
        match &parsed.items[0] {
            ToolTimelineItem::Progress { id, content } => {
                assert_eq!(id, "p1");
                assert_eq!(content, "Reading the graph.");
            }
            other => panic!("expected progress, got {other:?}"),
        }
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn reasoning_item_round_trips() {
        let parsed = timeline_from_json(&timeline_with_items(json!([
            { "kind": "reasoning", "id": "reasoning-m1-1", "content": "Check the index first." },
            { "kind": "progress", "id": "p1", "content": "Reading the graph." }
        ])))
        .expect("reasoning parses");
        assert_eq!(parsed.items.len(), 2);
        match &parsed.items[0] {
            ToolTimelineItem::Reasoning { id, content } => {
                assert_eq!(id, "reasoning-m1-1");
                assert_eq!(content, "Check the index first.");
            }
            other => panic!("expected reasoning, got {other:?}"),
        }
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn reasoning_only_timeline_loads_without_quarantine() {
        // A round that has thought but not yet narrated or called a tool. Before
        // the variant existed, dropping its only row left nothing to keep and
        // the whole timeline was quarantined.
        let parsed = timeline_from_optional_json(Some(&timeline_with_items(json!([
            { "kind": "reasoning", "id": "reasoning-m1-1", "content": "Check the index first." }
        ]))))
        .expect("reasoning-only timeline must load, not quarantine");
        assert_eq!(parsed.map(|timeline| timeline.items.len()), Some(1));
    }

    #[test]
    fn reasoning_item_with_empty_id_is_malformed() {
        let err = timeline_from_json(&timeline_with_items(json!([
            { "kind": "reasoning", "id": " ", "content": "Check the index first." }
        ])))
        .unwrap_err();
        assert!(matches!(err, ToolTimelineError::Malformed(_)));
    }

    #[test]
    fn tool_group_item_round_trips() {
        let parsed = timeline_from_json(&timeline_with_items(json!([
            {
                "kind": "toolGroup",
                "id": "g1",
                "title": "Read 1 file",
                "tools": [{
                    "toolCallId": "c1",
                    "toolName": "read_file",
                    "status": "success",
                    "target": { "summary": "Read main.rs" },
                    "correlation": { "toolCallId": "c1" }
                }]
            }
        ])))
        .expect("toolGroup parses");
        match &parsed.items[0] {
            ToolTimelineItem::ToolGroup { id, title, tools } => {
                assert_eq!(id, "g1");
                assert_eq!(title, "Read 1 file");
                assert_eq!(tools[0].tool_call_id, "c1");
            }
            other => panic!("expected toolGroup, got {other:?}"),
        }
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn compaction_required_item_round_trips() {
        // Exactly the payload emit_session_compaction_required broadcasts and
        // the frontend persists inside the timeline row.
        let parsed = timeline_from_json(&timeline_with_items(json!([
            {
                "kind": "compactionRequired",
                "id": "session-compaction-required-1",
                "compaction": {
                    "sessionId": "sess-child-1",
                    "requestId": "req-1",
                    "committedBaselineTokens": 210000,
                    "liveWorkspaceTokens": 40200,
                    "projectedTokens": 244000,
                    "triggerThreshold": 200000,
                    "reclaimedPairs": 3,
                    "projectedTokensAfterReclaim": 221000,
                    "message": "This session baseline is over its safe context threshold."
                }
            }
        ])))
        .expect("compactionRequired parses");
        match &parsed.items[0] {
            ToolTimelineItem::CompactionRequired { id, compaction } => {
                assert_eq!(id, "session-compaction-required-1");
                assert_eq!(compaction.committed_baseline_tokens, 210000);
                assert_eq!(compaction.live_workspace_tokens, 40200);
                assert_eq!(compaction.projected_tokens, 244000);
                assert_eq!(compaction.trigger_threshold, 200000);
                assert_eq!(compaction.reclaimed_pairs, 3);
                assert_eq!(compaction.projected_tokens_after_reclaim, 221000);
                assert_eq!(compaction.session_id.as_deref(), Some("sess-child-1"));
                assert_eq!(compaction.request_id.as_deref(), Some("req-1"));
                assert!(compaction.message.as_deref().unwrap().contains("threshold"));
            }
            other => panic!("expected compactionRequired, got {other:?}"),
        }
        // Round-trips back to JSON and reparses identically (no field loss).
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn anchor_item_round_trips() {
        // Exactly the WS8 anchor row shape the frontend assembler builds from
        // the synthesisGateFired / segmentAnchorCreated lifecycle.
        let parsed = timeline_from_json(&timeline_with_items(json!([
            {
                "kind": "anchor",
                "id": "anchor-abc",
                "anchor": {
                    "segmentIndex": 2,
                    "status": "recorded",
                    "anchorId": "anchor-abc",
                    "triggerReason": "context_pressure",
                    "toolCallCount": 9,
                    "evidenceRefCount": 4,
                    "validationStatus": "validated",
                    "contextPressureAtCreation": 80,
                    "toolCallCompaction": "replace",
                    "replacedToolCallCount": 9
                }
            }
        ])))
        .expect("anchor parses");
        match &parsed.items[0] {
            ToolTimelineItem::Anchor { id, anchor } => {
                assert_eq!(id, "anchor-abc");
                assert_eq!(anchor.segment_index, 2);
                assert_eq!(anchor.status, SegmentAnchorStatus::Recorded);
                assert_eq!(anchor.anchor_id.as_deref(), Some("anchor-abc"));
                assert_eq!(anchor.trigger_reason.as_deref(), Some("context_pressure"));
                assert_eq!(anchor.tool_call_count, Some(9));
                assert_eq!(anchor.evidence_ref_count, Some(4));
                assert_eq!(anchor.validation_status.as_deref(), Some("validated"));
                assert_eq!(anchor.context_pressure_at_creation, Some(80));
                assert_eq!(
                    anchor.tool_call_compaction,
                    Some(SegmentAnchorToolCallCompaction::Replace)
                );
                assert_eq!(anchor.replaced_tool_call_count, Some(9));
            }
            other => panic!("expected anchor, got {other:?}"),
        }
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn artifact_link_items_round_trip() {
        let parsed = timeline_from_json(&timeline_with_items(json!([
            {
                "kind": "artifactLink",
                "id": "artifact-link-1",
                "artifactType": "implementation_plan",
                "label": "Implement paste modal",
                "planId": "plan-1"
            },
            {
                "kind": "artifactLink",
                "id": "artifact-link-2",
                "artifactType": "workflow_plan",
                "label": "Ship the workflow",
                "workflowId": "wf-1",
                "revisionId": "rev-2",
                "status": "implementing",
                "phaseCount": 4,
                "taskCount": 11
            }
        ])))
        .expect("artifactLink parses");
        match &parsed.items[0] {
            ToolTimelineItem::ArtifactLink {
                id,
                artifact_type,
                label,
                plan_id,
                workflow_id,
                revision_id,
                ..
            } => {
                assert_eq!(id, "artifact-link-1");
                assert_eq!(*artifact_type, ArtifactLinkType::ImplementationPlan);
                assert_eq!(label, "Implement paste modal");
                assert_eq!(plan_id.as_deref(), Some("plan-1"));
                assert!(workflow_id.is_none());
                assert!(revision_id.is_none());
            }
            other => panic!("expected artifactLink, got {other:?}"),
        }
        match &parsed.items[1] {
            ToolTimelineItem::ArtifactLink {
                artifact_type,
                workflow_id,
                revision_id,
                status,
                phase_count,
                task_count,
                ..
            } => {
                assert_eq!(*artifact_type, ArtifactLinkType::WorkflowPlan);
                assert_eq!(workflow_id.as_deref(), Some("wf-1"));
                assert_eq!(revision_id.as_deref(), Some("rev-2"));
                assert_eq!(status.as_deref(), Some("implementing"));
                assert_eq!(*phase_count, Some(4));
                assert_eq!(*task_count, Some(11));
            }
            other => panic!("expected artifactLink, got {other:?}"),
        }
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn diff_card_item_round_trips() {
        let parsed = timeline_from_json(&timeline_with_items(json!([
            {
                "kind": "diffCard",
                "id": "diff-1",
                "path": "src/main.rs",
                "added": 12,
                "removed": 3,
                "lifecycle": "applied"
            }
        ])))
        .expect("diffCard parses");
        match &parsed.items[0] {
            ToolTimelineItem::DiffCard {
                id,
                path,
                added,
                removed,
                lifecycle,
                evidence_id,
                coverage: _,
            } => {
                assert_eq!(id, "diff-1");
                assert_eq!(path, "src/main.rs");
                assert_eq!(*added, 12);
                assert_eq!(*removed, 3);
                assert_eq!(*lifecycle, DiffCardLifecycle::Applied);
                assert_eq!(evidence_id.as_deref(), None);
            }
            other => panic!("expected diffCard, got {other:?}"),
        }
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn diff_card_evidence_id_round_trips_additively() {
        let parsed = timeline_from_json(&timeline_with_items(json!([{
            "kind": "diffCard",
            "id": "diff-evidence",
            "path": "src/main.rs",
            "added": 1,
            "removed": 0,
            "lifecycle": "applied",
            "evidenceId": "evidence-1",
            "coverage": "tracked"
        }])))
        .expect("evidence diffCard parses");
        assert!(matches!(
            &parsed.items[0],
            ToolTimelineItem::DiffCard { evidence_id: Some(value), .. } if value == "evidence-1"
        ));
        assert_eq!(timeline_from_json(&serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
    }

    #[test]
    fn image_card_item_round_trips_without_image_frames() {
        // The persisted card carries identity + path only: the frontend strips
        // imageBase64 before save (stripTimelineImageFrames), and the durable
        // record is the file on disk. A stray frame must never reach the
        // session file through the Rust boundary either.
        let with_frame = timeline_with_items(json!([
            {
                "kind": "imageCard",
                "id": "img-1",
                "status": "ready",
                "providerId": "openai-images",
                "prompt": "a lighthouse",
                "path": "img-1.png",
                "mimeType": "image/png",
                "width": 1024,
                "height": 768,
                "byteLength": 524288,
                "modelId": "gpt-image-1",
                "imageBase64": "c3Vycm90ZWQgZnJhbWU=",
                "partial": false
            }
        ]));
        let parsed = timeline_from_json(&with_frame).expect("imageCard parses");
        match &parsed.items[0] {
            ToolTimelineItem::ImageCard(card) => {
                assert_eq!(card.id, "img-1");
                assert_eq!(card.status, ImageCardStatus::Ready);
                assert_eq!(card.provider_id, "openai-images");
                assert_eq!(card.prompt.as_deref(), Some("a lighthouse"));
                assert_eq!(card.path.as_deref(), Some("img-1.png"));
                assert_eq!(card.mime_type.as_deref(), Some("image/png"));
                assert_eq!(card.width, Some(1024));
                assert_eq!(card.height, Some(768));
                assert_eq!(card.byte_length, Some(524288));
                assert_eq!(card.model_id.as_deref(), Some("gpt-image-1"));
                assert_eq!(card.partial, Some(false));
            }
            other => panic!("expected imageCard, got {other:?}"),
        }
        // The frame never re-serializes: the round-tripped card is identity
        // plus pointer, exactly what a session file may carry.
        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert!(reserialized["items"][0].get("imageBase64").is_none());
        assert_eq!(timeline_from_json(&reserialized).unwrap(), parsed);
    }

    #[test]
    fn every_supported_kind_round_trips_in_one_timeline() {
        let timeline = json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": [
                { "kind": "progress", "id": "p1", "content": "Working." },
                { "kind": "reasoning", "id": "reasoning-m1-1", "content": "Check the index first." },
                {
                    "kind": "toolGroup",
                    "id": "g1",
                    "title": "Tool work",
                    "tools": [{
                        "toolCallId": "c1",
                        "toolName": "read_file",
                        "status": "success",
                        "target": { "summary": "Read main.rs" },
                        "correlation": { "toolCallId": "c1" }
                    }]
                },
                {
                    "kind": "checkpoint",
                    "id": "checkpoint-1",
                    "checkpoint": { "checkpointId": "twc-1", "collapsedPairs": 2, "retainedPairs": 1 }
                },
                {
                    "kind": "compactionRequired",
                    "id": "compaction-1",
                    "compaction": {
                        "committedBaselineTokens": 210000,
                        "liveWorkspaceTokens": 40200,
                        "projectedTokens": 244000,
                        "triggerThreshold": 200000,
                        "reclaimedPairs": 3,
                        "projectedTokensAfterReclaim": 221000
                    }
                },
                {
                    "kind": "anchor",
                    "id": "anchor-1",
                    "anchor": { "segmentIndex": 1, "status": "running" }
                },
                {
                    "kind": "artifactLink",
                    "id": "artifact-link-1",
                    "artifactType": "implementation_plan",
                    "label": "Plan",
                    "planId": "plan-1"
                },
                {
                    "kind": "diffCard",
                    "id": "diff-1",
                    "path": "src/lib.rs",
                    "added": 1,
                    "removed": 0,
                    "lifecycle": "pending"
                },
                {
                    "kind": "imageCard",
                    "id": "img-1",
                    "status": "generating",
                    "providerId": "openai-images"
                }
            ]
        });
        let parsed = timeline_from_json(&timeline).expect("all nine kinds parse");
        assert_eq!(parsed.items.len(), 9);
        // Every kind survives the Rust persistence boundary intact.
        let reserialized = serde_json::to_value(&parsed).unwrap();
        let reparsed = timeline_from_json(&reserialized).expect("re-parse");
        assert_eq!(parsed, reparsed);
        let kinds: Vec<String> = reparsed
            .items
            .iter()
            .map(|item| serde_json::to_value(item).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "progress",
                "reasoning",
                "toolGroup",
                "checkpoint",
                "compactionRequired",
                "anchor",
                "artifactLink",
                "diffCard",
                "imageCard",
            ]
        );
    }

    // --- New variants keep validation: malformed stays malformed -------------

    #[test]
    fn compaction_required_with_empty_id_is_malformed() {
        let bad = timeline_with_items(json!([
            { "kind": "compactionRequired", "id": "", "compaction": {
                "committedBaselineTokens": 1, "liveWorkspaceTokens": 1,
                "projectedTokens": 1, "triggerThreshold": 1,
                "reclaimedPairs": 0, "projectedTokensAfterReclaim": 1 } }
        ]));
        assert!(matches!(
            timeline_from_json(&bad).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
    }

    #[test]
    fn artifact_link_missing_label_is_malformed() {
        // Mirrors the frontend normalize rule: a label is required.
        let bad = timeline_with_items(json!([
            { "kind": "artifactLink", "id": "a1", "artifactType": "implementation_plan" }
        ]));
        assert!(matches!(
            timeline_from_json(&bad).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
    }

    #[test]
    fn workflow_plan_artifact_link_requires_workflow_and_revision() {
        let bad = timeline_with_items(json!([
            {
                "kind": "artifactLink",
                "id": "a1",
                "artifactType": "workflow_plan",
                "label": "Ship it"
            }
        ]));
        assert!(matches!(
            timeline_from_json(&bad).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
    }

    #[test]
    fn diff_card_with_empty_path_is_malformed() {
        let bad = timeline_with_items(json!([
            { "kind": "diffCard", "id": "d1", "path": "", "added": 1, "removed": 0, "lifecycle": "applied" }
        ]));
        assert!(matches!(
            timeline_from_json(&bad).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
    }

    #[test]
    fn invalid_lifecycle_and_anchor_status_values_are_rejected() {
        let bad_lifecycle = timeline_with_items(json!([
            { "kind": "diffCard", "id": "d1", "path": "a.rs", "added": 1, "removed": 0, "lifecycle": "exploded" }
        ]));
        assert!(matches!(
            timeline_from_json(&bad_lifecycle).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
        let bad_status = timeline_with_items(json!([
            { "kind": "anchor", "id": "a1", "anchor": { "segmentIndex": 1, "status": "replayed" } }
        ]));
        assert!(matches!(
            timeline_from_json(&bad_status).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
    }

    #[test]
    fn unknown_kind_is_still_quarantined_as_malformed() {
        // Validation must keep rejecting genuinely malformed kinds — the fix
        // widens the contract to the real frontend schema, not to anything.
        let bad = timeline_with_items(json!([
            { "kind": "hologram", "id": "h1" }
        ]));
        assert!(matches!(
            timeline_from_json(&bad).unwrap_err(),
            ToolTimelineError::Malformed(_)
        ));
    }

    #[test]
    fn checkpoint_item_with_empty_id_is_malformed() {
        let bad = json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": [{ "kind": "checkpoint", "id": "", "checkpoint": { "checkpointId": "x" } }]
        });
        let err = timeline_from_json(&bad).unwrap_err();
        assert!(matches!(err, ToolTimelineError::Malformed(_)));
    }

    #[test]
    fn present_optional_timeline_parses() {
        let as_json = serde_json::to_value(valid_timeline()).unwrap();
        let parsed = timeline_from_optional_json(Some(&as_json)).unwrap();
        assert!(parsed.is_some());
    }

    // --- ToolCallStatus: blocked / review / redirect round-trip ---------------

    fn timeline_with_status(status: &str) -> Value {
        json!({
            "schemaVersion": 1,
            "host": { "messageId": "m1", "source": "chat" },
            "items": [{
                "kind": "toolGroup",
                "id": "g1",
                "title": "x",
                "tools": [{
                    "toolCallId": "c1",
                    "toolName": "run_command",
                    "status": status,
                    "target": { "summary": "Ran command" },
                    "correlation": { "toolCallId": "c1" }
                }]
            }]
        })
    }

    #[test]
    fn lost_status_deserializes_and_is_terminal() {
        let timeline = timeline_from_json(&timeline_with_status("lost")).unwrap();
        let ToolTimelineItem::ToolGroup { tools, .. } = &timeline.items[0] else { panic!("tool row") };
        assert_eq!(tools[0].status, ToolCallStatus::Lost);
        assert!(tools[0].status.is_terminal());
        assert_eq!(serde_json::to_value(tools[0].status).unwrap(), json!("lost"));
    }

    #[test]
    fn blocked_status_deserializes_and_is_terminal() {
        let parsed = timeline_from_json(&timeline_with_status("blocked"))
            .expect("blocked status must parse");
        let status = match &parsed.items[0] {
            ToolTimelineItem::ToolGroup { tools, .. } => tools[0].status,
            _ => panic!("expected toolGroup"),
        };
        assert_eq!(status, ToolCallStatus::Blocked);
        assert!(status.is_terminal());
    }

    #[test]
    fn review_status_deserializes_and_is_terminal() {
        let parsed =
            timeline_from_json(&timeline_with_status("review")).expect("review status must parse");
        let status = match &parsed.items[0] {
            ToolTimelineItem::ToolGroup { tools, .. } => tools[0].status,
            _ => panic!("expected toolGroup"),
        };
        assert_eq!(status, ToolCallStatus::Review);
        assert!(status.is_terminal());
    }

    #[test]
    fn redirect_status_deserializes_and_is_terminal() {
        let parsed = timeline_from_json(&timeline_with_status("redirect"))
            .expect("redirect status must parse");
        let status = match &parsed.items[0] {
            ToolTimelineItem::ToolGroup { tools, .. } => tools[0].status,
            _ => panic!("expected toolGroup"),
        };
        assert_eq!(status, ToolCallStatus::Redirect);
        assert!(status.is_terminal());
    }

    #[test]
    fn new_statuses_serialize_back_to_expected_strings() {
        assert_eq!(
            serde_json::to_value(ToolCallStatus::Blocked).unwrap(),
            json!("blocked")
        );
        assert_eq!(
            serde_json::to_value(ToolCallStatus::Review).unwrap(),
            json!("review")
        );
        assert_eq!(
            serde_json::to_value(ToolCallStatus::Redirect).unwrap(),
            json!("redirect")
        );
    }

    #[test]
    fn timeline_with_new_statuses_survives_serde_round_trip() {
        for status_str in ["blocked", "review", "redirect"] {
            let parsed = timeline_from_json(&timeline_with_status(status_str))
                .unwrap_or_else(|_| panic!("status {status_str} must parse"));
            let reserialized = serde_json::to_value(&parsed).unwrap();
            let reparsed = timeline_from_json(&reserialized)
                .unwrap_or_else(|_| panic!("status {status_str} must re-parse after round-trip"));
            assert_eq!(parsed, reparsed);
        }
    }

    #[test]
    fn migrate_current_is_identity_and_rejects_bad_versions() {
        let timeline = valid_timeline();
        assert_eq!(migrate_to_current(timeline.clone()), Ok(timeline));

        let mut missing = valid_timeline();
        missing.schema_version = 0;
        assert_eq!(
            migrate_to_current(missing),
            Err(ToolTimelineError::MissingVersion)
        );

        let mut future = valid_timeline();
        future.schema_version = 999;
        assert_eq!(
            migrate_to_current(future),
            Err(ToolTimelineError::UnsupportedVersion(999))
        );
    }

    // --- Target-view builder ---------------------------------------------

    #[test]
    fn read_file_target_view() {
        let view = build_target_view(
            "read_file",
            &args(&[("path", json!("E:\\code_dweller_dev\\electron\\main.ts"))]),
        );
        assert_eq!(
            view.path.as_deref(),
            Some("E:\\code_dweller_dev\\electron\\main.ts")
        );
        assert_eq!(view.summary, "Read main.ts");
        assert!(view.command_preview.is_none());
        assert!(view.query.is_none());
    }

    #[test]
    fn context_search_target_view_names_the_pattern_and_the_default_root() {
        // Regression: the unknown-tool fallback previews string args only, so a
        // `queries` array rendered as a bare "Used context_search" — the row could
        // not be read back as evidence of what was searched.
        let view = build_target_view(
            "context_search",
            &args(&[
                ("agentIntent", json!("find the paste modal")),
                (
                    "queries",
                    json!([
                        {"pattern": "PasteModal", "contextLines": 5},
                        {"pattern": "smartPaste", "path": "src"},
                    ]),
                ),
            ]),
        );
        // No explicit path on the first query: the tool defaults it to the
        // working root, and the label must say so rather than go blank.
        assert_eq!(view.path.as_deref(), Some("."));
        assert_eq!(view.query.as_deref(), Some("PasteModal"));
        assert_eq!(view.summary, "Searched \"PasteModal\" in . (+1 more)");
        // Intent stays a detail row, never the headline.
        assert_eq!(view.agent_intent.as_deref(), Some("find the paste modal"));
    }

    #[test]
    fn context_search_single_query_reads_like_a_file_search() {
        let view = build_target_view(
            "context_search",
            &args(&[(
                "queries",
                json!([{"pattern": "SMART_PASTE_THRESHOLD", "path": "src/stores"}]),
            )]),
        );
        assert_eq!(
            view.summary,
            "Searched \"SMART_PASTE_THRESHOLD\" in src/stores"
        );
    }

    #[test]
    fn list_directory_target_view() {
        let view = build_target_view("list_directory", &args(&[("path", json!("E:\\src"))]));
        assert_eq!(view.path.as_deref(), Some("E:\\src"));
        assert_eq!(view.summary, "List E:\\src");
    }

    #[test]
    fn run_command_target_view() {
        let view = build_target_view(
            "run_command",
            &args(&[("command", json!("where lms")), ("cwd", json!("E:\\repo"))]),
        );
        assert_eq!(view.command_preview.as_deref(), Some("where lms"));
        assert_eq!(view.cwd.as_deref(), Some("E:\\repo"));
        assert_eq!(view.summary, "Ran where lms");
    }

    #[test]
    fn search_files_target_view() {
        let view = build_target_view(
            "search_files",
            &args(&[
                ("keyword", json!("ipcMain.handle")),
                ("path", json!("E:\\electron")),
            ]),
        );
        assert_eq!(view.query.as_deref(), Some("ipcMain.handle"));
        assert_eq!(view.path.as_deref(), Some("E:\\electron"));
        assert_eq!(view.summary, "Searched \"ipcMain.handle\" in E:\\electron");
    }

    #[test]
    fn edit_file_target_view_never_previews_edit_bodies() {
        let view = build_target_view(
            "edit_file",
            &args(&[
                ("path", json!("E:\\repo\\src\\main.rs")),
                ("old_string", json!("let secret_body = 1;")),
                ("new_string", json!("let secret_body = 2;")),
            ]),
        );
        assert_eq!(view.path.as_deref(), Some("E:\\repo\\src\\main.rs"));
        assert_eq!(view.summary, "Edit main.rs");
        assert!(!view.summary.contains("secret_body"));
    }

    #[test]
    fn knowledge_write_target_view_uses_node_identity_not_file_fallback() {
        let view = build_target_view(
            "knowledge_write",
            &args(&[
                ("nodeId", json!("fact_security-audit-guidance")),
                ("title", json!("Security audit guidance")),
            ]),
        );
        assert!(view.path.is_none());
        assert!(view.summary.contains("fact_security-audit-guidance"));
        assert!(view.summary.contains("Security audit guidance"));
        assert!(!view.summary.contains("Write file"));
    }

    #[test]
    fn knowledge_search_target_view_uses_memory_search_language() {
        let view = build_target_view(
            "knowledge_search",
            &args(&[("query", json!("security audit guidance"))]),
        );
        assert_eq!(view.query.as_deref(), Some("security audit guidance"));
        assert_eq!(view.summary, "Search memory for security audit guidance");
    }

    #[test]
    fn unknown_tool_target_view() {
        let view = build_target_view(
            "tavily_search",
            &args(&[("value", json!("ok")), ("count", json!(3))]),
        );
        // Non-string args (count) are omitted; string args are previewed.
        assert!(view.summary.starts_with("Used tavily_search"));
        assert!(view.summary.contains("value=ok"));
        assert!(view.path.is_none());
        assert!(view.command_preview.is_none());
    }

    #[test]
    fn agent_intent_is_detail_only_and_omitted_when_absent() {
        let view = build_target_view(
            "browser_screenshot",
            &args(&[("agentIntent", json!("Verify the settings screen"))]),
        );
        assert_eq!(view.summary, "Take browser screenshot");
        assert_eq!(
            view.agent_intent.as_deref(),
            Some("Verify the settings screen")
        );
        assert!(!view.summary.contains("agentIntent"));
        assert!(!view.summary.contains("Verify the settings screen"));

        let without_intent = build_target_view("browser_screenshot", &BTreeMap::new());
        assert!(without_intent.agent_intent.is_none());
    }

    #[test]
    fn browser_tools_use_clean_action_summaries() {
        let snapshot = build_target_view("browser_snapshot", &BTreeMap::new());
        assert_eq!(snapshot.summary, "Inspect page controls");
        assert!(!snapshot.summary.contains("Used browser_"));

        let eval = build_target_view(
            "browser_eval",
            &args(&[("expression", json!("document.title"))]),
        );
        assert_eq!(eval.summary, "Evaluate page JavaScript");
        assert!(!eval.summary.contains("document.title"));
    }

    // --- Redaction / truncation BEFORE any frontend-facing payload --------

    #[test]
    fn command_secret_is_redacted_in_target_view() {
        let view = build_target_view(
            "run_command",
            &args(&[("command", json!("export API_KEY=supersecretvalue && run"))]),
        );
        let preview = view.command_preview.unwrap();
        assert!(
            preview.contains("[REDACTED_SECRET]"),
            "expected redaction, got: {preview}"
        );
        assert!(!preview.contains("supersecretvalue"));
    }

    #[test]
    fn unknown_tool_arg_secret_is_redacted() {
        let view = build_target_view(
            "mystery_tool",
            &args(&[("auth_key", json!("auth_key=topsecret123"))]),
        );
        assert!(view.summary.contains("[REDACTED_SECRET]"));
        assert!(!view.summary.contains("topsecret123"));
    }

    #[test]
    fn oversized_path_is_truncated_with_ellipsis() {
        let long = format!("E:\\{}", "a".repeat(500));
        let view = build_target_view("read_file", &args(&[("path", json!(long))]));
        let path = view.path.unwrap();
        assert!(
            path.chars().count() <= MAX_PATH_CHARS + 1,
            "len {}",
            path.chars().count()
        );
        assert!(path.ends_with('…'));
    }

    #[test]
    fn oversized_command_preview_is_truncated() {
        let long = "echo ".to_string() + &"x".repeat(1000);
        let view = build_target_view("run_command", &args(&[("command", json!(long))]));
        let preview = view.command_preview.unwrap();
        assert!(preview.chars().count() <= MAX_COMMAND_PREVIEW_CHARS + 1);
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn command_preview_is_single_line() {
        let view = build_target_view(
            "run_command",
            &args(&[("command", json!("line1\n  line2\tline3"))]),
        );
        let preview = view.command_preview.unwrap();
        assert!(!preview.contains('\n'));
        assert_eq!(preview, "line1 line2 line3");
    }
}
