//! Semantic rename preparation and governed mutation handoff.

use crate::document::{
    decode_document, encode_document, source_position_to_byte_offset, source_to_lsp_position,
};
use crate::tools::{uri_path, SemanticContext, ServerIdentity, SymbolSemanticBackend};
use crate::{
    FindSymbolQuery, FindSymbolRequest, MatchMode, SourcePosition, SourceRange,
    SymbolApprovalRequester, SymbolCancellation, SymbolError, SymbolErrorCode,
    SymbolSteerKind, SymbolTarget, SymbolToolEngine, SymbolWorkspaceMutator,
};
use flint_core::{CanonicalProjectIdentity, FileIdentity, LineEnding};
use lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, ResourceOp, TextDocumentEdit, TextEdit,
    WorkspaceEdit, PrepareRenameResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const MAX_RENAME_FILES: usize = 500;
const MAX_RENAME_EDITS: usize = 20_000;
const MAX_INSERTED_BYTES: usize = 16 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;
const PREVIEW_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedTextEdit {
    pub range: SourceRange,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedFileChange {
    pub path: PathBuf,
    pub base_identity: Option<FileIdentity>,
    pub edit_count: usize,
    pub inserted_bytes: usize,
    pub before_preview: String,
    pub after_preview: String,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEditPlan {
    pub schema_version: u32,
    pub plan_id: String,
    pub plan_hash: String,
    pub project: CanonicalProjectIdentity,
    pub mutation_epoch: u64,
    pub target: SymbolTarget,
    pub new_name: String,
    pub server: ServerIdentity,
    pub files: Vec<PlannedFileChange>,
    pub edit_count: usize,
    pub inserted_bytes: usize,
    pub source_bytes: usize,
    pub assurance_gaps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtomicFileMutation {
    pub path: PathBuf,
    pub expected_identity: Option<FileIdentity>,
    pub output: Vec<u8>,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolMutationTransaction {
    pub transaction_id: String,
    pub plan_id: String,
    pub plan_hash: String,
    pub project: CanonicalProjectIdentity,
    pub expected_epoch: u64,
    pub files: Vec<AtomicFileMutation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommittedFileIdentity {
    pub path: PathBuf,
    pub before: Option<FileIdentity>,
    pub after: FileIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolMutationCommit {
    pub transaction_id: String,
    pub mutation_epoch: u64,
    pub files: Vec<CommittedFileIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolApprovalRequest {
    pub approval_id: String,
    pub project: CanonicalProjectIdentity,
    pub plan_id: String,
    pub plan_hash: String,
    pub files: Vec<PathBuf>,
    pub edit_count: usize,
    pub inserted_bytes: usize,
    pub server: ServerIdentity,
    pub target: SymbolTarget,
    pub new_name: String,
    pub assurance_gaps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreparedRename {
    plan: WorkspaceEditPlan,
    transaction: SymbolMutationTransaction,
}

/// A host-facing, read-only export of one retained rename plan.
///
/// It carries the complete, untruncated file outputs together with the
/// freshness identity the plan was prepared against (`expected_epoch` and each
/// file's `expected_identity`), so a host's own transactional writer can
/// re-verify the workspace immediately before writing. Exporting neither
/// requests approval nor mutates anything: the retained plan stays inert and
/// the workspace is untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedRenameExport {
    pub schema_version: u32,
    pub plan: WorkspaceEditPlan,
    pub transaction: SymbolMutationTransaction,
}

#[derive(Clone)]
struct CandidateEdit {
    range: lsp_types::Range,
    new_text: String,
}

impl SymbolToolEngine {
    pub async fn prepare_rename<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        request: crate::RenameSymbolRequest,
        cancellation: SymbolCancellation,
    ) -> Result<WorkspaceEditPlan, SymbolError> {
        request.validate()?;
        let context = backend.context();
        if let SymbolTarget::NamePath { path, .. } | SymbolTarget::Position { path, .. } = &request.target {
            backend.ensure_cross_file_ready(path, &cancellation).await?;
        }
        let (path, position) = self
            .resolve_rename_target(backend, &context, &request.target, &cancellation)
            .await?;
        backend.ensure_cross_file_ready(&path, &cancellation).await?;
        crate::tools::validate_relative(&path)?;
        let target_file = decode_document(backend.read_versioned(&path, &cancellation).await?)?;
        let lsp_position = source_to_lsp_position(&target_file.text, position, context.position_encoding)?;
        let prepared = backend.prepare_rename(&path, lsp_position, &cancellation).await?;
        if prepared.is_null() {
            return Err(SymbolError::new(SymbolErrorCode::RenameNotValid, "server rejected prepareRename"));
        }
        let prepared: PrepareRenameResponse = serde_json::from_value(prepared).map_err(|error| {
            SymbolError::new(SymbolErrorCode::ProtocolViolation, format!("invalid prepareRename response: {error}"))
        })?;
        match prepared {
            PrepareRenameResponse::Range(range)
            | PrepareRenameResponse::RangeWithPlaceholder { range, .. } => {
                let normalized = SourceRange {
                    start: crate::lsp_to_source_position(&target_file.text, range.start, context.position_encoding)?,
                    end: crate::lsp_to_source_position(&target_file.text, range.end, context.position_encoding)?,
                };
                if position < normalized.start || position > normalized.end {
                    return Err(SymbolError::new(SymbolErrorCode::RenameNotValid, "prepareRename range does not contain the target"));
                }
            }
            PrepareRenameResponse::DefaultBehavior { default_behavior: true } => {}
            PrepareRenameResponse::DefaultBehavior { default_behavior: false } => {
                return Err(SymbolError::new(SymbolErrorCode::RenameNotValid, "server disabled default rename behavior"));
            }
        }
        let response = backend
            .rename(&path, lsp_position, &request.new_name, &cancellation)
            .await?;
        let workspace_edit: WorkspaceEdit = serde_json::from_value(response).map_err(|error| {
            SymbolError::new(SymbolErrorCode::ProtocolViolation, format!("invalid rename response: {error}"))
        })?;
        let prepared = self
            .normalize_workspace_edit(backend, &context, &request, workspace_edit, &cancellation)
            .await?;
        let encoded = serde_json::to_vec(&prepared)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        if !self.rename_plans.insert(prepared.plan.plan_id.clone(), encoded.clone(), encoded.len()) {
            return Err(SymbolError::new(SymbolErrorCode::RenamePlanTooLarge, "prepared rename exceeds retained-plan limits"));
        }
        Ok(prepared.plan)
    }

    /// Export the retained transaction for `plan_id` without approving or
    /// applying it.
    ///
    /// `plan_hash` must match the retained plan exactly; a mismatch is refused
    /// rather than repaired. The export is a read: the plan stays retained (and
    /// therefore still inert) and the workspace is never touched, so a host can
    /// inspect the complete outputs and then write them through its own
    /// transactional writer after operator acceptance.
    ///
    /// The payload is bounded by the retained-plan store, which admits at most
    /// 16 plans and 64 MiB of encoded plans, and by the per-plan limits
    /// enforced while normalizing the workspace edit (500 files, 20,000 edits,
    /// 16 MiB inserted, 32 MiB of source read).
    pub fn export_prepared_rename(
        &mut self,
        plan_id: &str,
        plan_hash: &str,
    ) -> Result<PreparedRenameExport, SymbolError> {
        let bytes = self
            .rename_plans
            .get(&plan_id.to_string())
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::AddressStale, "rename plan is not active"))?;
        let prepared: PreparedRename = serde_json::from_slice(bytes)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        if prepared.plan.plan_id != plan_id
            || prepared.plan.plan_hash != plan_hash
            || prepared.transaction.plan_id != plan_id
            || prepared.transaction.plan_hash != plan_hash
        {
            return Err(SymbolError::new(
                SymbolErrorCode::RenameConflict,
                "rename plan hash does not match the retained plan",
            ));
        }
        Ok(PreparedRenameExport {
            schema_version: 1,
            plan: prepared.plan,
            transaction: prepared.transaction,
        })
    }

    pub async fn apply_rename<A: SymbolApprovalRequester + ?Sized, M: SymbolWorkspaceMutator + ?Sized>(
        &mut self,
        plan_id: &str,
        approvals: &A,
        mutator: &M,
    ) -> Result<SymbolMutationCommit, SymbolError> {
        let bytes = self
            .rename_plans
            .remove(&plan_id.to_string())
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::AddressStale, "rename plan is not active"))?;
        let prepared: PreparedRename = serde_json::from_slice(&bytes)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        let approval = SymbolApprovalRequest {
            approval_id: format!("approval_{}", prepared.plan.plan_hash),
            project: prepared.plan.project.clone(),
            plan_id: prepared.plan.plan_id.clone(),
            plan_hash: prepared.plan.plan_hash.clone(),
            files: prepared.plan.files.iter().map(|file| file.path.clone()).collect(),
            edit_count: prepared.plan.edit_count,
            inserted_bytes: prepared.plan.inserted_bytes,
            server: prepared.plan.server.clone(),
            target: prepared.plan.target.clone(),
            new_name: prepared.plan.new_name.clone(),
            assurance_gaps: prepared.plan.assurance_gaps.clone(),
        };
        if !approvals.request_approval(approval).await? {
            return Err(SymbolError::new(SymbolErrorCode::RenameDenied, "rename approval denied")
                .with_steer(SymbolSteerKind::AskOperator));
        }
        mutator.commit(prepared.transaction).await
    }

    async fn resolve_rename_target<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        target: &SymbolTarget,
        cancellation: &SymbolCancellation,
    ) -> Result<(PathBuf, SourcePosition), SymbolError> {
        match target {
            SymbolTarget::SymbolId { symbol_id } => self.resolve_address(symbol_id, context),
            SymbolTarget::Position { path, line, column } => {
                let position = SourcePosition { line: *line, column: *column };
                position.validate()?;
                Ok((path.clone(), position))
            }
            SymbolTarget::NamePath { path, name_path } => {
                let result = self
                    .find(
                        backend,
                        FindSymbolRequest {
                            queries: vec![FindSymbolQuery {
                                name_path: name_path.clone(),
                                path: Some(path.clone()),
                                match_mode: MatchMode::Exact,
                                depth: 0,
                                include_body: false,
                                kinds: None,
                                limit: 2,
                                cursor: None,
                            }],
                        },
                        cancellation.clone(),
                    )
                    .await;
                let query = &result.results[0];
                if let Some(error) = &query.error {
                    return Err(error.clone());
                }
                match query.items.as_slice() {
                    [symbol] => Ok((symbol.path.clone(), symbol.selection_range.start)),
                    [] => Err(SymbolError::new(SymbolErrorCode::NotFound, "rename target not found")),
                    _ => Err(SymbolError::new(SymbolErrorCode::Ambiguous, "rename target is ambiguous")),
                }
            }
        }
    }

    async fn normalize_workspace_edit<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        request: &crate::RenameSymbolRequest,
        workspace_edit: WorkspaceEdit,
        cancellation: &SymbolCancellation,
    ) -> Result<PreparedRename, SymbolError> {
        let mut edits = BTreeMap::<PathBuf, Vec<CandidateEdit>>::new();
        let mut creates = BTreeSet::<PathBuf>::new();
        if let Some(changes) = workspace_edit.changes {
            for (uri, uri_edits) in changes {
                let (path, external) = uri_path(&context.project.canonical_root, uri.as_str())?;
                if external {
                    return Err(SymbolError::new(SymbolErrorCode::PathOutsideProject, "rename edit is outside the project"));
                }
                edits.entry(path).or_default().extend(uri_edits.into_iter().map(candidate));
            }
        }
        if let Some(changes) = workspace_edit.document_changes {
            match changes {
                DocumentChanges::Edits(changes) => {
                    for change in changes {
                        add_document_edit(&context.project.canonical_root, change, &mut edits)?;
                    }
                }
                DocumentChanges::Operations(operations) => {
                    for operation in operations {
                        match operation {
                            DocumentChangeOperation::Edit(change) => {
                                add_document_edit(&context.project.canonical_root, change, &mut edits)?;
                            }
                            DocumentChangeOperation::Op(ResourceOp::Create(create)) => {
                                let (path, external) = uri_path(&context.project.canonical_root, create.uri.as_str())?;
                                if external {
                                    return Err(SymbolError::new(SymbolErrorCode::PathOutsideProject, "created rename file is outside the project"));
                                }
                                creates.insert(path);
                            }
                            DocumentChangeOperation::Op(ResourceOp::Rename(_) | ResourceOp::Delete(_)) => {
                                return Err(SymbolError::new(
                                    SymbolErrorCode::RenameResourceOperationUnsupported,
                                    "rename/delete resource operations are unsupported in v1",
                                ));
                            }
                        }
                    }
                }
            }
        }
        for path in &creates {
            edits.entry(path.clone()).or_default();
        }
        if edits.len() > MAX_RENAME_FILES {
            return Err(plan_too_large("rename affects more than 500 files"));
        }
        let raw_edit_count: usize = edits.values().map(Vec::len).sum();
        if raw_edit_count > MAX_RENAME_EDITS {
            return Err(plan_too_large("rename contains more than 20,000 edits"));
        }

        let mut files = Vec::with_capacity(edits.len());
        let mut public_files = Vec::with_capacity(edits.len());
        let mut inserted_bytes = 0usize;
        let mut source_bytes = 0usize;
        for (path, candidates) in edits {
            let created = creates.contains(&path);
            let (text, identity) = if created {
                (String::new(), None)
            } else {
                let file = backend.read_versioned(&path, cancellation).await?;
                source_bytes = source_bytes.saturating_add(file.bytes.len());
                if source_bytes > MAX_SOURCE_BYTES {
                    return Err(plan_too_large("rename reads more than 32 MiB of source"));
                }
                let decoded = decode_document(file)?;
                (decoded.text, Some(decoded.identity))
            };
            let encoding = identity.as_ref().map_or(flint_core::FileEncoding::Utf8, |identity| identity.encoding);
            let line_ending = identity.as_ref().map_or(LineEnding::Lf, |identity| identity.line_ending);
            let (after, normalized, inserted) = apply_edits(&text, candidates, context.position_encoding, line_ending)?;
            inserted_bytes = inserted_bytes.saturating_add(inserted);
            if inserted_bytes > MAX_INSERTED_BYTES {
                return Err(plan_too_large("rename inserts more than 16 MiB"));
            }
            let output = encode_document(&after, encoding)?;
            public_files.push(PlannedFileChange {
                path: path.clone(),
                base_identity: identity.clone(),
                edit_count: normalized.len(),
                inserted_bytes: inserted,
                before_preview: preview(&text),
                after_preview: preview(&after),
                created,
            });
            files.push(AtomicFileMutation {
                path,
                expected_identity: identity,
                output,
                created,
            });
        }
        public_files.sort_by(|left, right| left.path.cmp(&right.path));
        files.sort_by(|left, right| left.path.cmp(&right.path));
        let edit_count = public_files.iter().map(|file| file.edit_count).sum();
        let plan_material = serde_json::to_vec(&json!({
            "project": context.project,
            "epoch": context.epoch,
            "target": request.target,
            "newName": request.new_name,
            "files": files,
            "server": context.server,
        }))
        .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        let plan_hash = crate::sha256_hex(&plan_material);
        let plan_id = format!("rename_plan_v1_{plan_hash}");
        let plan = WorkspaceEditPlan {
            schema_version: 1,
            plan_id: plan_id.clone(),
            plan_hash: plan_hash.clone(),
            project: context.project.clone(),
            mutation_epoch: context.epoch,
            target: request.target.clone(),
            new_name: request.new_name.clone(),
            server: context.server.clone(),
            files: public_files,
            edit_count,
            inserted_bytes,
            source_bytes,
            assurance_gaps: Vec::new(),
        };
        Ok(PreparedRename {
            plan,
            transaction: SymbolMutationTransaction {
                transaction_id: format!("rename_tx_v1_{plan_hash}"),
                plan_id,
                plan_hash,
                project: context.project.clone(),
                expected_epoch: context.epoch,
                files,
            },
        })
    }
}

fn add_document_edit(
    root: &Path,
    edit: TextDocumentEdit,
    edits: &mut BTreeMap<PathBuf, Vec<CandidateEdit>>,
) -> Result<(), SymbolError> {
    let (path, external) = uri_path(root, edit.text_document.uri.as_str())?;
    if external {
        return Err(SymbolError::new(SymbolErrorCode::PathOutsideProject, "rename edit is outside the project"));
    }
    edits.entry(path).or_default().extend(edit.edits.into_iter().map(|edit| match edit {
        OneOf::Left(edit) => candidate(edit),
        OneOf::Right(edit) => candidate(edit.text_edit),
    }));
    Ok(())
}

fn candidate(edit: TextEdit) -> CandidateEdit {
    CandidateEdit {
        range: edit.range,
        new_text: edit.new_text,
    }
}

fn apply_edits(
    text: &str,
    edits: Vec<CandidateEdit>,
    position_encoding: crate::PositionEncoding,
    line_ending: LineEnding,
) -> Result<(String, Vec<NormalizedTextEdit>, usize), SymbolError> {
    let mut converted = Vec::<(usize, usize, NormalizedTextEdit)>::new();
    for edit in edits {
        let range = SourceRange {
            start: crate::lsp_to_source_position(text, edit.range.start, position_encoding)?,
            end: crate::lsp_to_source_position(text, edit.range.end, position_encoding)?,
        };
        let start = source_position_to_byte_offset(text, range.start)?;
        let end = source_position_to_byte_offset(text, range.end)?;
        let new_text = normalize_line_endings(edit.new_text, line_ending);
        converted.push((start, end, NormalizedTextEdit { range, new_text }));
    }
    converted.sort_by(|left, right| {
        left.0.cmp(&right.0).then(left.1.cmp(&right.1)).then(left.2.new_text.cmp(&right.2.new_text))
    });
    converted.dedup_by(|left, right| left.0 == right.0 && left.1 == right.1 && left.2.new_text == right.2.new_text);
    for pair in converted.windows(2) {
        let same_insertion = pair[0].0 == pair[0].1 && pair[1].0 == pair[1].1 && pair[0].0 == pair[1].0;
        if pair[1].0 < pair[0].1 || same_insertion {
            return Err(SymbolError::new(SymbolErrorCode::RenameConflict, "rename edits overlap"));
        }
    }
    let inserted = converted.iter().map(|edit| edit.2.new_text.len()).sum();
    let normalized = converted.iter().map(|edit| edit.2.clone()).collect::<Vec<_>>();
    let mut output = text.to_string();
    for (start, end, edit) in converted.into_iter().rev() {
        output.replace_range(start..end, &edit.new_text);
    }
    Ok((output, normalized, inserted))
}

fn normalize_line_endings(text: String, line_ending: LineEnding) -> String {
    if line_ending != LineEnding::Crlf {
        return text;
    }
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn preview(text: &str) -> String {
    if text.len() <= PREVIEW_BYTES {
        return text.into();
    }
    let mut end = PREVIEW_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn plan_too_large(message: &str) -> SymbolError {
    SymbolError::new(SymbolErrorCode::RenamePlanTooLarge, message)
}
