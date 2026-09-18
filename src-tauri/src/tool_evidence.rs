use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Version of the additive evidence-view wire contract.
pub const EVIDENCE_VIEW_SCHEMA_VERSION: u8 = 1;

/// The representation a model received, independent of the exact durable
/// record retained by the execution log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceViewKind {
    Exact,
    Range,
    Summary,
    Index,
    Omitted,
    Error,
}

/// Where the evidence originated. This is provenance metadata, not source
/// content and must never be concatenated into `EvidenceView::content`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceSourceKind {
    ToolOutput,
    Repository,
    GeneratedArtifact,
    Continuity,
    Inference,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceOmissionReason {
    ContextBudget,
    ResultBudget,
    UserRequested,
    Redacted,
    Unavailable,
    NotApplicable,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceErrorKind {
    UnknownReference,
    /// Deliberately unconstructed, and not a gap — read this before "fixing" it.
    ///
    /// Reporting `Expired` asserts that a record definitely existed and has
    /// since aged out. The durable backend is append-only daily execution logs
    /// with no retention index (see `ToolCallLookup` in `execution_stream.rs`),
    /// so a lookup that finds nothing cannot tell "aged out" from "never
    /// recorded" — and nothing prunes those logs today, so there is no expiry
    /// event to report in the first place. Claiming expiry would be inventing a
    /// fact the store cannot supply, which is the failure the whole spec
    /// (`docs/specs/tool-evidence-provenance-and-continuity.md` §6.2) exists to
    /// prevent. `UnknownReference` with honest wording is the correct answer.
    ///
    /// The variant stays because a future retention index, or a backend that
    /// prunes, could answer the question truthfully. Construct it only from a
    /// store that actually knows.
    Expired,
    Incomplete,
    OutOfRange,
    InvalidRequest,
    ReadFailed,
    ParseFailed,
    BudgetExceeded,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSourceIdentity {
    pub sha256: String,
    pub byte_length: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
}

/// Stable address for exact durable evidence. `tool_call_id` remains the
/// citation and retrieval unit; the other fields qualify its origin when a
/// task, attempt, session, or artifact boundary matters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceReference {
    pub tool_call_id: String,
    pub source_kind: EvidenceSourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
}

impl EvidenceReference {
    pub fn new(tool_call_id: impl Into<String>, source_kind: EvidenceSourceKind) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            source_kind,
            session_id: None,
            source_path: None,
            artifact_id: None,
        }
    }

    pub fn tool_output(tool_call_id: impl Into<String>) -> Self {
        Self::new(tool_call_id, EvidenceSourceKind::ToolOutput)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceTruncation {
    pub original_bytes: Option<u64>,
    pub returned_bytes: Option<u64>,
    pub omitted_bytes: Option<u64>,
    pub original_lines: Option<u64>,
    pub returned_lines: Option<u64>,
    pub omitted_lines: Option<u64>,
    pub original_tokens: Option<u64>,
    pub returned_tokens: Option<u64>,
    pub omitted_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<EvidenceOmissionReason>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCoverage {
    /// True only when the returned source content covers the complete source.
    pub source_complete: bool,
    /// True when the explicitly requested selection is complete, even if the
    /// source document/file as a whole was not returned.
    pub selection_complete: bool,
    pub source_bytes: Option<u64>,
    pub returned_bytes: Option<u64>,
    pub start_byte: Option<u64>,
    pub end_byte_exclusive: Option<u64>,
    pub total_lines: Option<u64>,
    pub start_line: Option<u64>,
    pub end_line: Option<u64>,
    pub total_tokens: Option<u64>,
    pub start_token: Option<u64>,
    pub end_token_exclusive: Option<u64>,
    pub query: Option<String>,
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<EvidenceTruncation>,
}

impl EvidenceCoverage {
    pub fn complete(
        source_bytes: Option<u64>,
        total_lines: Option<u64>,
        total_tokens: Option<u64>,
    ) -> Self {
        Self {
            source_complete: true,
            selection_complete: true,
            source_bytes,
            returned_bytes: source_bytes,
            start_byte: Some(0),
            end_byte_exclusive: source_bytes,
            total_lines,
            start_line: total_lines.map(|_| 1),
            end_line: total_lines,
            total_tokens,
            start_token: total_tokens.map(|_| 0),
            end_token_exclusive: total_tokens,
            ..Self::default()
        }
    }

    pub fn byte_range(
        source_bytes: Option<u64>,
        returned_bytes: Option<u64>,
        start_byte: u64,
        end_byte_exclusive: u64,
    ) -> Self {
        Self {
            source_complete: false,
            selection_complete: true,
            source_bytes,
            returned_bytes,
            start_byte: Some(start_byte),
            end_byte_exclusive: Some(end_byte_exclusive),
            ..Self::default()
        }
    }

    pub fn selected(query: impl Into<String>, returned_bytes: Option<u64>) -> Self {
        Self {
            source_complete: false,
            selection_complete: true,
            returned_bytes,
            query: Some(query.into()),
            ..Self::default()
        }
    }

    pub fn with_next_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.next_cursor = Some(cursor.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceError {
    pub kind: EvidenceErrorKind,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceNextRequest {
    pub tool_name: String,
    pub arguments: Value,
}

/// Build the machine-readable continuation payload shared by all bounded
/// retrieval tools. Arguments are data, never an instruction or shell command.
pub fn bounded_next_request(tool_name: impl Into<String>, arguments: Value) -> Value {
    json!(EvidenceNextRequest {
        tool_name: tool_name.into(),
        arguments,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceView {
    pub schema_version: u8,
    pub view_kind: EvidenceViewKind,
    pub tool_call_id: String,
    pub tool_name: String,
    /// Human-readable source identity/path. It is metadata, not source body.
    pub source: String,
    pub source_kind: EvidenceSourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_identity: Option<EvidenceSourceIdentity>,
    pub reference: EvidenceReference,
    pub coverage: EvidenceCoverage,
    /// Source-derived content only. Summaries, annotations, and omission notes
    /// live in sibling fields.
    pub content: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_request: Option<Value>,
    pub annotations: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omission_reason: Option<EvidenceOmissionReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<EvidenceError>,
}

impl EvidenceView {
    fn base(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        view_kind: EvidenceViewKind,
        coverage: EvidenceCoverage,
        content: Option<Value>,
        summary: Option<String>,
        next_request: Option<Value>,
    ) -> Self {
        let tool_call_id = reference.tool_call_id.clone();
        let source_kind = reference.source_kind.clone();
        // A view that carries no source content cannot cover the source. Every
        // caller sets this correctly today; normalizing here makes the
        // invariant structural instead of a convention, and does it by
        // correcting the claim rather than rejecting the view — a rejected view
        // is dropped silently by `attach_evidence_view`, which would turn a
        // mislabelled coverage flag into a tool result with no provenance
        // envelope at all. Correcting is strictly safer than dropping.
        let mut coverage = coverage;
        if matches!(
            view_kind,
            EvidenceViewKind::Summary
                | EvidenceViewKind::Index
                | EvidenceViewKind::Omitted
                | EvidenceViewKind::Error
        ) {
            coverage.source_complete = false;
        }
        Self {
            schema_version: EVIDENCE_VIEW_SCHEMA_VERSION,
            view_kind,
            tool_call_id,
            tool_name: tool_name.into(),
            source: source.into(),
            source_kind,
            source_path: reference.source_path.clone(),
            content_type: None,
            sha256: None,
            source_identity: None,
            reference,
            coverage,
            content,
            summary,
            next_request,
            annotations: Vec::new(),
            omission_reason: None,
            error: None,
        }
    }

    pub fn exact(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        content: Value,
        coverage: EvidenceCoverage,
    ) -> Self {
        Self::base(
            reference,
            tool_name,
            source,
            EvidenceViewKind::Exact,
            coverage,
            Some(content),
            None,
            None,
        )
    }

    pub fn range(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        content: Value,
        coverage: EvidenceCoverage,
        next_request: Option<Value>,
    ) -> Self {
        Self::base(
            reference,
            tool_name,
            source,
            EvidenceViewKind::Range,
            coverage,
            Some(content),
            None,
            next_request,
        )
    }

    pub fn summary(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        summary: impl Into<String>,
        coverage: EvidenceCoverage,
        next_request: Option<Value>,
    ) -> Self {
        Self::base(
            reference,
            tool_name,
            source,
            EvidenceViewKind::Summary,
            coverage,
            None,
            Some(summary.into()),
            next_request,
        )
    }

    pub fn index(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        summary: impl Into<String>,
        coverage: EvidenceCoverage,
        next_request: Option<Value>,
    ) -> Self {
        Self::base(
            reference,
            tool_name,
            source,
            EvidenceViewKind::Index,
            coverage,
            None,
            Some(summary.into()),
            next_request,
        )
    }

    pub fn omitted(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        reason: EvidenceOmissionReason,
        coverage: EvidenceCoverage,
        next_request: Option<Value>,
    ) -> Self {
        let mut view = Self::base(
            reference,
            tool_name,
            source,
            EvidenceViewKind::Omitted,
            coverage,
            None,
            None,
            next_request,
        );
        view.omission_reason = Some(reason);
        view
    }

    pub fn error(
        reference: EvidenceReference,
        tool_name: impl Into<String>,
        source: impl Into<String>,
        kind: EvidenceErrorKind,
        message: impl Into<String>,
    ) -> Self {
        let mut view = Self::base(
            reference,
            tool_name,
            source,
            EvidenceViewKind::Error,
            EvidenceCoverage::default(),
            None,
            None,
            None,
        );
        view.error = Some(EvidenceError {
            kind,
            message: message.into(),
        });
        view
    }

    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub fn with_source_identity(mut self, identity: EvidenceSourceIdentity) -> Self {
        self.sha256 = Some(identity.sha256.clone());
        self.source_identity = Some(identity);
        self
    }

    pub fn with_annotation(mut self, annotation: Value) -> Self {
        self.annotations.push(annotation);
        self
    }

    /// Validate the invariants that prevent a generated summary or annotation
    /// from being mistaken for source content.
    pub fn validate(&self) -> Result<(), &'static str> {
        if matches!(
            self.view_kind,
            EvidenceViewKind::Summary
                | EvidenceViewKind::Index
                | EvidenceViewKind::Omitted
                | EvidenceViewKind::Error
        ) && self.content.is_some()
        {
            return Err("non-source view must not contain source content");
        }
        if self.view_kind == EvidenceViewKind::Exact
            && !self.coverage.source_complete
            && !self.coverage.selection_complete
        {
            return Err("exact view must declare complete source or selection coverage");
        }
        if self.view_kind == EvidenceViewKind::Range && self.coverage.source_complete {
            return Err("range view cannot claim complete source coverage");
        }
        if self.tool_call_id != self.reference.tool_call_id {
            return Err("view and reference toolCallId must agree");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> EvidenceReference {
        let mut reference = EvidenceReference::tool_output("call-evidence-1");
        reference.source_path = Some("src/example.json".to_string());
        reference
    }

    #[test]
    fn exact_view_keeps_source_content_separate_from_metadata() {
        let view = EvidenceView::exact(
            reference(),
            "read_file",
            "repository file",
            json!("literal [truncated] source"),
            EvidenceCoverage::complete(Some(25), Some(1), Some(7)),
        )
        .with_source_identity(EvidenceSourceIdentity {
            sha256: "abc".to_string(),
            byte_length: 25,
            modified_at: None,
        })
        .with_annotation(json!({"kind":"stagedEdit"}));

        assert!(view.validate().is_ok());
        assert_eq!(view.content, Some(json!("literal [truncated] source")));
        assert_eq!(view.annotations, vec![json!({"kind":"stagedEdit"})]);
        assert_eq!(view.sha256.as_deref(), Some("abc"));
        assert_eq!(view.reference.source_path.as_deref(), Some("src/example.json"));
    }

    /// The staged-edit note reaches a tool result by deserializing the emitted
    /// envelope, annotating it, and re-serializing. That round trip must not
    /// disturb source content, and the note must stay outside it — a file whose
    /// own text mentions a staged edit is still source, not a Code Dweller note.
    #[test]
    fn annotating_a_serialized_view_leaves_source_content_untouched() {
        let source = "disk text mentioning a staged newer version";
        let original = EvidenceView::exact(
            reference(),
            "read_file",
            "src/example.txt",
            json!(source),
            EvidenceCoverage::complete(Some(43), Some(1), Some(1)),
        );
        let emitted = serde_json::to_value(&original).unwrap();

        let round_tripped: EvidenceView = serde_json::from_value(emitted).unwrap();
        let annotated = round_tripped.with_annotation(json!({
            "kind": "stagedEdit",
            "message": "A staged newer version exists; disk content is older."
        }));

        assert!(annotated.validate().is_ok());
        assert_eq!(annotated.content, Some(json!(source)));
        assert_eq!(annotated.annotations.len(), 1);
        assert_eq!(annotated.annotations[0]["kind"], "stagedEdit");
        // The note never becomes part of the content the model may quote.
        assert!(!annotated
            .content
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("staged newer version exists"));
    }

    #[test]
    fn range_view_declares_partial_source_coverage_and_continuation() {
        let coverage = EvidenceCoverage::byte_range(Some(1_000), Some(100), 200, 300)
            .with_next_cursor("cursor-2");
        let view = EvidenceView::range(
            reference(),
            "read_file_range",
            "repository file",
            json!("selected bytes"),
            coverage,
            Some(bounded_next_request(
                "read_file_range",
                json!({"startLine": 10, "endLine": 20}),
            )),
        );

        assert!(view.validate().is_ok());
        assert!(!view.coverage.source_complete);
        assert!(view.coverage.selection_complete);
        assert_eq!(view.view_kind, EvidenceViewKind::Range);
        assert_eq!(view.next_request.as_ref().unwrap()["toolName"], "read_file_range");
    }

    #[test]
    fn generated_views_never_place_summary_text_in_content() {
        for view in [
            EvidenceView::summary(
                reference(),
                "read_json",
                "repository JSON",
                "generated summary",
                EvidenceCoverage::default(),
                None,
            ),
            EvidenceView::index(
                reference(),
                "git_diff",
                "working tree",
                "generated index",
                EvidenceCoverage::default(),
                None,
            ),
            EvidenceView::omitted(
                reference(),
                "read_tool_output",
                "durable output",
                EvidenceOmissionReason::ContextBudget,
                EvidenceCoverage::default(),
                None,
            ),
        ] {
            assert!(view.validate().is_ok());
            assert!(view.content.is_none());
        }
    }

    /// A view carrying no source content must never claim to cover the source,
    /// however its caller filled in coverage. Corrected at construction rather
    /// than rejected: a rejected view is dropped by `attach_evidence_view`, and
    /// losing the whole envelope is worse than fixing one flag.
    #[test]
    fn a_contentless_view_cannot_claim_complete_source_coverage() {
        let claiming_complete = || EvidenceCoverage::complete(Some(10_000), Some(400), Some(2_500));

        for view in [
            EvidenceView::summary(
                reference(),
                "read_json",
                "repository JSON",
                "generated summary",
                claiming_complete(),
                None,
            ),
            EvidenceView::index(
                reference(),
                "git_diff",
                "working tree",
                "generated index",
                claiming_complete(),
                None,
            ),
            EvidenceView::omitted(
                reference(),
                "read_tool_output",
                "durable output",
                EvidenceOmissionReason::ContextBudget,
                claiming_complete(),
                None,
            ),
        ] {
            assert!(
                !view.coverage.source_complete,
                "{:?} claimed complete source coverage while carrying no content",
                view.view_kind
            );
            // The view still ships — correcting the claim must not cost the
            // envelope, and the rest of the coverage detail is preserved.
            assert!(view.validate().is_ok());
            assert_eq!(view.coverage.source_bytes, Some(10_000));
        }
    }

    /// An `Exact` or `Range` view is untouched by that normalization — a real
    /// complete read must still be able to say so.
    #[test]
    fn a_complete_exact_view_still_reports_complete_coverage() {
        let view = EvidenceView::exact(
            reference(),
            "read_file",
            "src/example.json",
            json!("whole file"),
            EvidenceCoverage::complete(Some(10), Some(1), Some(3)),
        );
        assert!(view.coverage.source_complete);
        assert!(view.validate().is_ok());
    }

    #[test]
    fn error_kinds_remain_distinguishable_on_the_wire() {
        let error = EvidenceView::error(
            reference(),
            "read_tool_output",
            "durable output",
            EvidenceErrorKind::OutOfRange,
            "requested range is outside the retained record",
        );
        let encoded = serde_json::to_value(&error).unwrap();
        assert_eq!(encoded["viewKind"], "error");
        assert_eq!(encoded["error"]["kind"], "outOfRange");
        assert!(error.validate().is_ok());
    }

    #[test]
    fn serialization_uses_the_additive_camel_case_contract() {
        let view = EvidenceView::exact(
            reference(),
            "read_file",
            "src/example.json",
            json!({"ok":true}),
            EvidenceCoverage::complete(Some(11), Some(1), None),
        );
        let encoded = serde_json::to_value(view).unwrap();
        assert_eq!(encoded["schemaVersion"], 1);
        assert_eq!(encoded["toolCallId"], "call-evidence-1");
        assert_eq!(encoded["coverage"]["sourceComplete"], true);
        assert_eq!(encoded["reference"]["sourcePath"], "src/example.json");
    }
}
