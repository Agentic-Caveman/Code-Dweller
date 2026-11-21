//! Automatic backend mediation for the model-facing semantic rename tool.
//!
//! The language server prepares the exact multi-file transaction. This module
//! checks every returned target through the existing permission broker, then
//! stages and commits the bytes through the ordinary atomic tool-loop
//! transaction. There is no separate operator approval surface or alternate writer.

use crate::paths::CodeDwellerPaths;
use crate::project_lsp_service::ProjectLspService;
use flint_core::FileIdentity;
use flint_symbols::{sha256_hex, SymbolError, SymbolErrorCode, SymbolMutationTransaction};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use tauri::AppHandle;

fn symbol_error(error: SymbolError) -> String {
    format!("{:?}: {}", error.code, error.message)
}

fn denied(message: impl Into<String>) -> String {
    format!("{:?}: {}", SymbolErrorCode::RenameDenied, message.into())
}

fn conflict(message: impl Into<String>) -> String {
    format!("{:?}: {}", SymbolErrorCode::RenameConflict, message.into())
}

fn resolve_rename_target(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    if relative.is_absolute() {
        return Err(denied(format!("rename plan names an absolute path: {}", relative.display())));
    }
    let root_identity = crate::path_safety::resolve_for_containment(root);
    let target = root.join(relative);
    let target_identity = crate::path_safety::resolve_for_containment(&target);
    if !crate::path_safety::is_within(&target_identity, &root_identity) {
        return Err(denied(format!(
            "rename plan path escapes the project root: {}",
            relative.display()
        )));
    }
    Ok(target)
}

fn display_relative(relative: &Path) -> String {
    relative
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string()
}

fn patch_line_ending(identity: Option<&FileIdentity>) -> crate::tool_loop::LineEnding {
    match identity.map(|identity| identity.line_ending) {
        Some(flint_core::LineEnding::Crlf) => crate::tool_loop::LineEnding::Crlf,
        Some(flint_core::LineEnding::Mixed) => crate::tool_loop::LineEnding::Mixed,
        _ => crate::tool_loop::LineEnding::Lf,
    }
}

fn verify_source_identity(
    path: &Path,
    expected: Option<&FileIdentity>,
    actual: &[u8],
) -> Result<(), String> {
    match expected {
        Some(expected) => {
            let expected_sha = expected
                .sha256
                .as_deref()
                .ok_or_else(|| conflict("rename plan has no source digest for an existing file"))?;
            if expected_sha != sha256_hex(actual) || expected.byte_len != actual.len() as u64 {
                return Err(conflict(format!(
                    "rename plan is stale: {} changed since it was prepared",
                    path.display()
                )));
            }
            Ok(())
        }
        None => {
            if path.exists() {
                return Err(conflict(format!(
                    "rename plan would create {}, but it already exists",
                    path.display()
                )));
            }
            Ok(())
        }
    }
}

fn ensure_rename_assignment_writable(
    assignment: &crate::workspace_assignment::ResolvedExecutionAssignment,
    root: &Path,
) -> Result<(), String> {
    if assignment.source_access != crate::workspace_assignment::SourceAccess::ReadWrite {
        return Err(denied("rename requires a writable source assignment"));
    }
    let root_identity = crate::path_safety::resolve_for_containment(root);
    if !assignment.writable_scopes.iter().any(|scope| {
        crate::path_safety::is_within(
            &root_identity,
            &crate::path_safety::resolve_for_containment(Path::new(scope)),
        )
    }) {
        return Err(denied(
            "rename workspace is outside the assignment's writable source scope",
        ));
    }
    Ok(())
}

fn refuse_resource_create(transaction: &SymbolMutationTransaction) -> Result<(), String> {
    for mutation in &transaction.files {
        if mutation.created || mutation.expected_identity.is_none() {
            return Err(format!(
                "{:?}: rename plan would create {}; automatic rename supports existing files only",
                SymbolErrorCode::RenameResourceOperationUnsupported,
                mutation.path.display()
            ));
        }
    }
    Ok(())
}

async fn read_rename_source(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
    relative: &Path,
) -> Result<Vec<u8>, String> {
    let reader = crate::flint_lsp_workspace::CodeDwellerWorkspaceReader::new(
        paths.clone(),
        session_id,
        root.to_path_buf(),
    )
    .map_err(symbol_error)?;
    let file = flint_symbols::SymbolWorkspaceReader::read_versioned(&reader, relative)
        .await
        .map_err(symbol_error)?;
    Ok(file.bytes)
}

fn reviewed_before_identity(
    mutation: &flint_symbols::AtomicFileMutation,
) -> Result<crate::tool_loop::FileBaseIdentity, String> {
    let expected = mutation
        .expected_identity
        .as_ref()
        .ok_or_else(|| conflict(format!("rename plan has no source identity for {}", mutation.path.display())))?;
    Ok(crate::tool_loop::FileBaseIdentity {
        sha256: expected
            .sha256
            .clone()
            .ok_or_else(|| conflict(format!("rename plan has no source digest for {}", mutation.path.display())))?,
        byte_length: expected.byte_len,
        modified_at: None,
    })
}

async fn prepare_rename_patches(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
    transaction: &SymbolMutationTransaction,
    gate: &crate::tool_loop::MutationGateContext<'_>,
) -> Result<Vec<crate::tool_loop::PreparedPatch>, String> {
    refuse_resource_create(transaction)?;
    let mut prepared = Vec::with_capacity(transaction.files.len());
    for mutation in &transaction.files {
        resolve_rename_target(root, &mutation.path)?;
        let absolute = crate::tool_loop::resolve_for_mutation_with(
            root,
            &mutation.path.to_string_lossy(),
            gate,
        )
        .map_err(|error| error.to_string())?;
        let before = read_rename_source(paths, session_id, root, &mutation.path).await?;
        verify_source_identity(&absolute, mutation.expected_identity.as_ref(), &before)?;
        let before_identity = reviewed_before_identity(mutation)?;
        let after_identity = crate::tool_loop::FileBaseIdentity {
            sha256: sha256_hex(&mutation.output),
            byte_length: mutation.output.len() as u64,
            modified_at: None,
        };
        prepared.push(crate::tool_loop::PreparedPatch {
            path: absolute,
            original_bytes: before,
            updated_bytes: mutation.output.clone(),
            result: crate::tool_loop::AppliedFilePatch {
                status: "success".to_string(),
                path: mutation.path.to_string_lossy().to_string(),
                before: before_identity,
                after: after_identity,
                line_ending: patch_line_ending(mutation.expected_identity.as_ref()),
                line_ending_normalized: None,
                hunks_applied: 1,
                lines_added: 0,
                lines_removed: 0,
            },
        });
    }
    if prepared.is_empty() {
        return Err(conflict("rename plan affects no files"));
    }
    Ok(prepared)
}

fn line_counts(before: &[u8], after: &[u8]) -> (u32, u32) {
    let (Ok(before), Ok(after)) = (std::str::from_utf8(before), std::str::from_utf8(after)) else {
        return (0, 0);
    };
    if before == after {
        return (0, 0);
    }
    let old: Vec<_> = before.lines().collect();
    let new: Vec<_> = after.lines().collect();
    let common_prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > common_prefix
        && new_end > common_prefix
        && old[old_end - 1] == new[new_end - 1]
    {
        old_end -= 1;
        new_end -= 1;
    }
    (
        (new_end - common_prefix).min(u32::MAX as usize) as u32,
        (old_end - common_prefix).min(u32::MAX as usize) as u32,
    )
}

/// Apply one retained plan produced by this same `rename_symbol` call.
pub(crate) async fn apply(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    service: &ProjectLspService,
    metadata: &crate::tools::ToolExecutionMetadata,
    session_id: &str,
    plan_id: &str,
    plan_hash: &str,
    agent_intent: Option<&str>,
) -> Result<Value, String> {
    if plan_id.trim().is_empty() || plan_hash.trim().is_empty() {
        return Err(denied("rename response did not contain a plan identity"));
    }

    let result = async {
        let guard = service
            .begin_rename_operation(paths, session_id, plan_id, plan_hash)
            .await
            .map_err(symbol_error)?;
        let export = guard.export().await.map_err(symbol_error)?;
        let plan = &export.plan;
        let transaction = &export.transaction;
        if transaction.plan_id != plan.plan_id
            || transaction.plan_hash != plan.plan_hash
            || transaction.expected_epoch != plan.mutation_epoch
            || transaction.expected_epoch != guard.mutation_epoch()
        {
            return Err(conflict("retained rename plan and transaction disagree"));
        }
        if crate::path_safety::resolve_for_containment(&plan.project.canonical_root)
            != crate::path_safety::resolve_for_containment(&transaction.project.canonical_root)
        {
            return Err(conflict("retained rename transaction names a different project identity"));
        }
        if guard.plan_id() != plan_id || guard.plan_hash() != plan_hash {
            return Err(conflict("retained rename plan identity changed"));
        }
        refuse_resource_create(transaction)?;
        let root = PathBuf::from(guard.served_root());
        let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
            .map_err(|error| denied(format!("resolve rename write assignment: {error:?}")))?;
        ensure_rename_assignment_writable(&assignment, &root)?;

        let mut target_paths = Vec::with_capacity(transaction.files.len());
        let mut seen = HashSet::new();
        for mutation in &transaction.files {
            let target = resolve_rename_target(&root, &mutation.path)?;
            if !seen.insert(target.clone()) {
                return Err(conflict(format!("rename transaction repeats {}", mutation.path.display())));
            }
            target_paths.push(target);
        }
        crate::tools::authorize_rename_targets(
            app,
            paths,
            metadata,
            &target_paths,
            agent_intent,
            &format!(
                "Rename to {}. {}",
                plan.new_name,
                plan.files.iter().map(|file| format!("{}: {} edit(s)", display_relative(&file.path), file.edit_count)).collect::<Vec<_>>().join("; "),
            ),
        )
        .await?;

        let mutation_domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
            paths,
            session_id,
        )
        .map_err(|error| denied(format!("resolve workspace mutation domain: {error}")))?
        .ok_or_else(|| denied("session has no workspace mutation domain"))?;
        let mutation_domain_for_wait = mutation_domain.clone();
        let _mutation_lease = tokio::task::spawn_blocking(move || {
            crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
                &mutation_domain_for_wait,
                None,
            )
        })
        .await
        .map_err(|error| denied(format!("workspace mutation wait failed: {error}")))?
        .map_err(|error| denied(format!("workspace mutation lease refused: {error}")))?;
        guard.validate_source_stamp(paths).map_err(symbol_error)?;
        let fresh_export = guard.export().await.map_err(symbol_error)?;
        if fresh_export.transaction != *transaction {
            return Err(conflict("retained rename transaction changed while permission was pending"));
        }

        let additional_roots = crate::workspace_assignment::effective_additional_writable_scopes_for_session(
            paths,
            session_id,
        );
        let protected_roots = crate::workspace_assignment::effective_protected_roots_for_session(paths, session_id);
        let source_session = session_id.to_string();
        let gate = crate::tool_loop::MutationGateContext {
            tool_name: "rename_symbol",
            source_session: &source_session,
            authorization: None,
            additional_writable_roots: &additional_roots,
            protected_roots: &protected_roots,
        };
        let mut source_epoch = crate::workspace_assignment::begin_source_mutation_epoch_for_owner(
            paths,
            session_id,
        )
        .map_err(|error| denied(format!("workspace source mutation identity unavailable: {error:?}")))?;
        let prepared = prepare_rename_patches(paths, session_id, &root, transaction, &gate).await?;
        let provenance = crate::tools::mediated_write_provenance_context(
            paths,
            "rename_symbol",
            "rename_symbol".to_string(),
            metadata,
        )?;
        let turn_context = crate::turn_edits::context_for_metadata(paths, metadata, &root).ok();
        let mut evidence_records: Vec<(
            PathBuf,
            crate::turn_edits::PreparedEvidenceOperation,
            Vec<u8>,
        )> = Vec::new();
        if let Some(context) = &turn_context {
            for patch in &prepared {
                let (added, removed) = line_counts(&patch.original_bytes, &patch.updated_bytes);
                let evidence = crate::turn_edits::prepare_operation_for_target(
                    paths,
                    context,
                    &root,
                    &patch.path,
                    &additional_roots,
                    &patch.original_bytes,
                    &patch.updated_bytes,
                    true,
                    true,
                    "rename_symbol",
                    added,
                    removed,
                )
                .map_err(|error| {
                    for record in &evidence_records {
                        let _ = crate::turn_edits::abort_operation(
                            paths,
                            &record.1,
                            "rename evidence preparation failed",
                        );
                    }
                    error
                })?;
                evidence_records.push((patch.path.clone(), evidence, patch.updated_bytes.clone()));
            }
        }

        let transaction_store = paths.cache.join("tool-loop").join("transactions");
        let commit = crate::tool_loop::commit_prepared_patches_with_hook(
            &transaction_store,
            prepared,
            |write_evidence| {
                crate::tools::persist_mediated_write_provenance(
                    paths,
                    provenance.as_ref(),
                    write_evidence,
                )?;
                if evidence_records.is_empty() {
                    return Ok(());
                }
                let committed: BTreeMap<_, _> = write_evidence
                    .files
                    .iter()
                    .map(|file| (file.path.clone(), &file.after))
                    .collect();
                let mut finalization = Vec::with_capacity(evidence_records.len());
                for (path, evidence, bytes) in &evidence_records {
                    let Some(after) = committed.get(path) else {
                        return Err(crate::tool_loop::ToolLoopError::new(
                            "turn_edit_evidence_identity_mismatch",
                            Some(path),
                            false,
                        ));
                    };
                    if after.sha256 != sha256_hex(bytes) || after.byte_length != bytes.len() as u64 {
                        return Err(crate::tool_loop::ToolLoopError::new(
                            "turn_edit_evidence_identity_mismatch",
                            Some(path),
                            false,
                        ));
                    }
                    finalization.push((evidence, bytes.as_ref()));
                }
                crate::turn_edits::finalize_operations(paths, &finalization).map_err(|error| {
                    crate::tool_loop::ToolLoopError::new(
                        "turn_edit_evidence_finalize_failed",
                        None,
                        true,
                    )
                    .detail("reason", error)
                })
            },
        );
        let commit = match commit {
            Ok(commit) => commit,
            Err(error) => {
                if error.code == "partial_rollback" {
                    if let Some(context) = &turn_context {
                        let _ = crate::turn_edits::mark_untracked_mutation(
                            paths,
                            context,
                            "rename transaction rollback was incomplete",
                        );
                    }
                } else {
                    for (_, evidence, _) in &evidence_records {
                        let _ = crate::turn_edits::abort_operation(
                            paths,
                            evidence,
                            "rename transaction did not commit",
                        );
                    }
                }
                return Err(error.to_string());
            }
        };

        guard.publish_commit(
            &commit.transaction_id,
            &commit.files.iter().map(|file| PathBuf::from(&file.path)).collect::<Vec<_>>(),
        );

        let mut coverage_marker_id = None;
        if turn_context.is_none() {
            coverage_marker_id = crate::turn_edits::mark_untracked_turn_by_identifiers(
                paths,
                metadata.session_id.as_deref(),
                metadata.host_message_id.as_deref(),
                "rename_symbol mutation has no canonical turn-edit evidence",
            )
            .ok();
        }
        let mut warnings = Vec::new();
        if let Err(error) = source_epoch.close() {
            warnings.push(format!("workspace source mutation revision could not close: {error:?}"));
        }
        if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(
            paths,
            &root,
            "rename_symbol",
        ) {
            warnings.push(format!("validation invalidation failed: {error}"));
        }
        Ok(json!({
            "status": "success",
            "applied": true,
            "planId": plan.plan_id,
            "planHash": plan.plan_hash,
            "transactionId": commit.transaction_id,
            "evidenceId": evidence_records.first().map(|(_, evidence, _)| evidence.evidence_id.clone()),
            "coverageMarkerId": coverage_marker_id,
            "files": commit
                .files
                .iter()
                .map(|file| display_relative(Path::new(&file.path)))
                .collect::<Vec<_>>(),
            "validationWarning": (!warnings.is_empty()).then(|| warnings.join("; ")),
        }))
    }
    .await;
    service.discard_prepared_rename(plan_id).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(bytes: &[u8]) -> FileIdentity {
        FileIdentity {
            schema_version: 1,
            sha256: Some(sha256_hex(bytes)),
            byte_len: bytes.len() as u64,
            modified_identity: None,
            encoding: flint_core::FileEncoding::Utf8,
            line_ending: flint_core::LineEnding::Lf,
        }
    }

    #[test]
    fn stale_source_identity_is_refused_before_any_write() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("src.rs");
        let before = b"fn old_name() {}\n";
        std::fs::write(&path, before).unwrap();
        let error = verify_source_identity(&path, Some(&identity(b"fn other() {}\n")), before)
            .expect_err("a changed source identity must fail closed");
        assert!(error.contains("stale"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn rename_evidence_counts_same_line_replacements_as_changes() {
        assert_eq!(line_counts(b"fn before() {}\n", b"fn after() {}\n"), (1, 1));
        assert_eq!(line_counts(b"fn same() {}\n", b"fn same() {}\n"), (0, 0));
        assert_eq!(
            line_counts(b"unchanged\nold\nend\n", b"unchanged\nnew\nend\n"),
            (1, 1)
        );
    }

    #[test]
    fn rename_plan_paths_must_stay_inside_the_served_root() {
        let temp = tempfile::tempdir().unwrap();
        assert!(resolve_rename_target(temp.path(), Path::new("src/lib.rs")).is_ok());
        assert!(resolve_rename_target(temp.path(), Path::new("../outside.rs"))
            .unwrap_err()
            .contains("escapes"));
        assert!(resolve_rename_target(temp.path(), Path::new("E:/elsewhere.rs"))
            .unwrap_err()
            .contains("absolute"));
    }

    #[test]
    fn rename_transaction_rolls_back_all_files_when_evidence_fails() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first.rs");
        let second = temp.path().join("second.rs");
        std::fs::write(&first, "fn old_first() {}\n").unwrap();
        std::fs::write(&second, "fn old_second() {}\n").unwrap();
        let first_base = crate::tool_loop::file_identity(&first).unwrap();
        let second_base = crate::tool_loop::file_identity(&second).unwrap();
        let source_session = "rename-transaction-test";
        let gate = crate::tool_loop::MutationGateContext {
            tool_name: "rename_symbol",
            source_session,
            authorization: None,
            additional_writable_roots: &[],
            protected_roots: &[],
        };
        let prepared = crate::tool_loop::prepare_file_patches(
            temp.path(),
            vec![
                crate::tool_loop::FilePatch {
                    path: "first.rs".to_string(),
                    expected_base: Some(first_base),
                    hunks: vec![crate::tool_loop::PatchHunk {
                        old_text: "old_first".to_string(),
                        new_text: "new_first".to_string(),
                        occurrence: None,
                    }],
                },
                crate::tool_loop::FilePatch {
                    path: "second.rs".to_string(),
                    expected_base: Some(second_base),
                    hunks: vec![crate::tool_loop::PatchHunk {
                        old_text: "old_second".to_string(),
                        new_text: "new_second".to_string(),
                        occurrence: None,
                    }],
                },
            ],
            gate,
        )
        .unwrap();
        let result = crate::tool_loop::commit_prepared_patches_with_hook(
            &temp.path().join("transactions"),
            prepared,
            |_| {
                Err(crate::tool_loop::ToolLoopError::new(
                    "test_evidence_failure",
                    None,
                    false,
                ))
            },
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "fn old_first() {}\n");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "fn old_second() {}\n");
    }
}
