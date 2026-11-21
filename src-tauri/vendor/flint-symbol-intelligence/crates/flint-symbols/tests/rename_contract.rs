use async_trait::async_trait;
use flint_core::CanonicalProjectIdentity;
use flint_symbols::{
    CommittedFileIdentity, LanguageKey, PositionEncoding, SemanticContext,
    SemanticDocumentResponse, ServerIdentity, SymbolApprovalRequest, SymbolApprovalRequester,
    SymbolCancellation, SymbolError, SymbolErrorCode, SymbolMutationCommit,
    SymbolMutationTransaction, SymbolSemanticBackend, SymbolTarget, SymbolToolEngine,
    SymbolWorkspaceMutator, VersionedFile,
};
use lsp_types::Position;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct RenameBackend {
    context: SemanticContext,
    files: Arc<Mutex<BTreeMap<PathBuf, VersionedFile>>>,
    prepare: Value,
    rename: Value,
    reject_unready: bool,
}

#[async_trait]
impl SymbolSemanticBackend for RenameBackend {
    fn context(&self) -> SemanticContext {
        self.context.clone()
    }

    async fn ensure_cross_file_ready(&mut self, _path: &Path, _cancellation: &SymbolCancellation) -> Result<(), SymbolError> {
        if self.reject_unready {
            return Err(SymbolError::new(SymbolErrorCode::RequestTimedOut, "project indexing incomplete"));
        }
        Ok(())
    }

    async fn document_symbols(
        &mut self,
        _path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<SemanticDocumentResponse, SymbolError> {
        Err(SymbolError::new(SymbolErrorCode::OperationUnsupported, "not used"))
    }

    async fn workspace_symbols(
        &mut self,
        _query: &str,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        Ok(json!([]))
    }

    async fn references(
        &mut self,
        _path: &Path,
        _position: Position,
        _include_declaration: bool,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        Ok(json!([]))
    }

    async fn read_versioned(
        &mut self,
        path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<VersionedFile, SymbolError> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::SourceUnreadable, "missing rename file"))
    }

    async fn prepare_rename(
        &mut self,
        _path: &Path,
        _position: Position,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        Ok(self.prepare.clone())
    }

    async fn rename(
        &mut self,
        _path: &Path,
        _position: Position,
        _new_name: &str,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        Ok(self.rename.clone())
    }
}

struct Approval {
    approved: bool,
    requests: Mutex<Vec<SymbolApprovalRequest>>,
}

#[async_trait]
impl SymbolApprovalRequester for Approval {
    async fn request_approval(&self, request: SymbolApprovalRequest) -> Result<bool, SymbolError> {
        self.requests.lock().unwrap().push(request);
        Ok(self.approved)
    }
}

struct InMemoryMutator {
    files: Arc<Mutex<BTreeMap<PathBuf, VersionedFile>>>,
    commits: Mutex<Vec<SymbolMutationTransaction>>,
}

#[async_trait]
impl SymbolWorkspaceMutator for InMemoryMutator {
    async fn commit(&self, transaction: SymbolMutationTransaction) -> Result<SymbolMutationCommit, SymbolError> {
        let mut files = self.files.lock().unwrap();
        for change in &transaction.files {
            match (&change.expected_identity, files.get(&change.path)) {
                (Some(expected), Some(current)) if expected == &current.identity => {}
                (None, None) if change.created => {}
                _ => return Err(SymbolError::new(SymbolErrorCode::RenameConflict, "stale base")),
            }
        }
        let mut committed = Vec::new();
        for change in &transaction.files {
            let before = files.get(&change.path).map(|file| file.identity.clone());
            let after = VersionedFile::from_bytes(change.output.clone(), Some("committed".into()));
            committed.push(CommittedFileIdentity {
                path: change.path.clone(),
                before,
                after: after.identity.clone(),
            });
            files.insert(change.path.clone(), after);
        }
        self.commits.lock().unwrap().push(transaction.clone());
        Ok(SymbolMutationCommit {
            transaction_id: transaction.transaction_id,
            mutation_epoch: transaction.expected_epoch + 1,
            files: committed,
        })
    }
}

fn fixture_backend() -> RenameBackend {
    let files = Arc::new(Mutex::new(BTreeMap::from([
        (
            PathBuf::from("src/a.rs"),
            VersionedFile::from_bytes(b"fn old() {\r\n  old();\r\n}\r\n".to_vec(), Some("a1".into())),
        ),
        (
            PathBuf::from("src/b.rs"),
            VersionedFile::from_bytes(b"fn old() {}\r\n".to_vec(), Some("b1".into())),
        ),
    ])));
    RenameBackend {
        context: SemanticContext {
            project: CanonicalProjectIdentity {
                schema_version: 1,
                project_id: "rename-project".into(),
                canonical_root: PathBuf::from("C:/rename-project"),
            },
            language: LanguageKey::Rust,
            generation: 1,
            epoch: 7,
            adapter_version: 1,
            catalog_version: "catalog-v1".into(),
            policy_fingerprint: "policy-v1".into(),
            settings_fingerprint: "settings-v1".into(),
            position_encoding: PositionEncoding::Utf16,
            server: ServerIdentity {
                component_id: "fixture".into(),
                version: "1".into(),
                entrypoint_sha256: "a".repeat(64),
            },
        },
        files,
        prepare: json!({
            "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}},
            "placeholder": "old"
        }),
        rename: json!({"changes": {
            "file:///C:/rename-project/src/a.rs": [
                {"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "new_name"},
                {"range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}}, "newText": "new_name"}
            ],
            "file:///C:/rename-project/src/b.rs": [
                {"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "new_name"}
            ]
        }}),
        reject_unready: false,
    }
}

fn rename_request() -> flint_symbols::RenameSymbolRequest {
    flint_symbols::RenameSymbolRequest {
        target: SymbolTarget::Position {
            path: PathBuf::from("src/a.rs"),
            line: 1,
            column: 4,
        },
        new_name: "new_name".into(),
        preview_only: false,
    }
}

#[tokio::test]
async fn name_path_rename_checks_cross_file_readiness_before_resolving_a_symbol() {
    let mut backend = fixture_backend();
    backend.reject_unready = true;
    let mut request = rename_request();
    request.target = SymbolTarget::NamePath { path: PathBuf::from("src/a.rs"), name_path: "old".into() };
    let error = SymbolToolEngine::new().prepare_rename(&mut backend, request, SymbolCancellation::new()).await.unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::RequestTimedOut);
    assert_eq!(error.message, "project indexing incomplete");
}

#[tokio::test]
async fn multi_file_plan_previews_without_authority_then_commits_once() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    let plan = engine
        .prepare_rename(&mut backend, rename_request(), SymbolCancellation::new())
        .await
        .unwrap();
    assert_eq!(plan.files.len(), 2);
    assert_eq!(plan.edit_count, 3);
    assert!(plan.files.iter().all(|file| file.before_preview.contains("old")));

    let approval = Approval { approved: true, requests: Mutex::new(Vec::new()) };
    let mutator = InMemoryMutator { files: Arc::clone(&backend.files), commits: Mutex::new(Vec::new()) };
    let commit = engine.apply_rename(&plan.plan_id, &approval, &mutator).await.unwrap();
    assert_eq!(commit.files.len(), 2);
    assert_eq!(approval.requests.lock().unwrap()[0].plan_hash, plan.plan_hash);
    assert_eq!(mutator.commits.lock().unwrap().len(), 1);
    let files = backend.files.lock().unwrap();
    assert_eq!(files[Path::new("src/a.rs")].bytes, b"fn new_name() {\r\n  new_name();\r\n}\r\n");
    assert_eq!(files[Path::new("src/b.rs")].bytes, b"fn new_name() {}\r\n");
}

#[tokio::test]
async fn denial_and_stale_base_apply_nothing() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    let plan = engine.prepare_rename(&mut backend, rename_request(), SymbolCancellation::new()).await.unwrap();
    let denied = Approval { approved: false, requests: Mutex::new(Vec::new()) };
    let mutator = InMemoryMutator { files: Arc::clone(&backend.files), commits: Mutex::new(Vec::new()) };
    assert_eq!(engine.apply_rename(&plan.plan_id, &denied, &mutator).await.unwrap_err().code, SymbolErrorCode::RenameDenied);
    assert!(mutator.commits.lock().unwrap().is_empty());

    let plan = engine.prepare_rename(&mut backend, rename_request(), SymbolCancellation::new()).await.unwrap();
    backend.files.lock().unwrap().insert(
        PathBuf::from("src/a.rs"),
        VersionedFile::from_bytes(b"fn changed() {}\r\n".to_vec(), Some("a2".into())),
    );
    let allowed = Approval { approved: true, requests: Mutex::new(Vec::new()) };
    assert_eq!(engine.apply_rename(&plan.plan_id, &allowed, &mutator).await.unwrap_err().code, SymbolErrorCode::RenameConflict);
    assert!(mutator.commits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn overlapping_external_and_resource_operations_are_rejected_before_authority() {
    let mut backend = fixture_backend();
    backend.rename = json!({"changes": {
        "file:///C:/rename-project/src/a.rs": [
            {"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "one"},
            {"range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 7}}, "newText": "two"}
        ]
    }});
    let mut engine = SymbolToolEngine::new();
    assert_eq!(engine.prepare_rename(&mut backend, rename_request(), SymbolCancellation::new()).await.unwrap_err().code, SymbolErrorCode::RenameConflict);

    backend.rename = json!({"changes": {
        "file:///C:/outside.rs": [
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "newText": "x"}
        ]
    }});
    assert_eq!(engine.prepare_rename(&mut backend, rename_request(), SymbolCancellation::new()).await.unwrap_err().code, SymbolErrorCode::PathOutsideProject);

    backend.rename = json!({"documentChanges": [{
        "kind": "rename",
        "oldUri": "file:///C:/rename-project/src/a.rs",
        "newUri": "file:///C:/rename-project/src/c.rs"
    }]});
    assert_eq!(engine.prepare_rename(&mut backend, rename_request(), SymbolCancellation::new()).await.unwrap_err().code, SymbolErrorCode::RenameResourceOperationUnsupported);
}

#[tokio::test]
async fn latin1_and_crlf_are_preserved_and_unrepresentable_output_is_rejected() {
    let mut backend = fixture_backend();
    backend.files.lock().unwrap().insert(
        PathBuf::from("src/a.rs"),
        VersionedFile::from_bytes(b"fn old() { // caf\xe9 }\r\n".to_vec(), Some("latin1".into())),
    );
    backend.rename = json!({"changes": {
        "file:///C:/rename-project/src/a.rs": [{
            "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}},
            "newText": "café"
        }]
    }});
    let mut request = rename_request();
    request.new_name = "café".into();
    let mut engine = SymbolToolEngine::new();
    let plan = engine.prepare_rename(&mut backend, request, SymbolCancellation::new()).await.unwrap();
    let approval = Approval { approved: true, requests: Mutex::new(Vec::new()) };
    let mutator = InMemoryMutator { files: Arc::clone(&backend.files), commits: Mutex::new(Vec::new()) };
    engine.apply_rename(&plan.plan_id, &approval, &mutator).await.unwrap();
    assert_eq!(backend.files.lock().unwrap()[Path::new("src/a.rs")].bytes, b"fn caf\xe9() { // caf\xe9 }\r\n");

    let mut backend = fixture_backend();
    backend.files.lock().unwrap().insert(
        PathBuf::from("src/a.rs"),
        VersionedFile::from_bytes(b"fn old() { // caf\xe9 }\r\n".to_vec(), Some("latin1".into())),
    );
    backend.rename = json!({"changes": {
        "file:///C:/rename-project/src/a.rs": [{
            "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}},
            "newText": "🙂"
        }]
    }});
    let mut request = rename_request();
    request.new_name = "🙂".into();
    let mut engine = SymbolToolEngine::new();
    assert_eq!(
        engine.prepare_rename(&mut backend, request, SymbolCancellation::new()).await.unwrap_err().code,
        SymbolErrorCode::RenameNotValid
    );
}

#[tokio::test]
async fn export_returns_complete_untruncated_outputs_and_stays_inert() {
    let mut backend = fixture_backend();
    // A body larger than the 4 KiB preview window proves the export is not a
    // preview: the plan truncates, the transaction does not.
    let mut large = String::from("fn old() {\r\n");
    while large.len() < 8 * 1024 {
        large.push_str("    // padding line for the export bound\r\n");
    }
    large.push_str("}\r\n");
    backend.files.lock().unwrap().insert(
        PathBuf::from("src/large.rs"),
        VersionedFile::from_bytes(large.clone().into_bytes(), Some("large1".into())),
    );
    backend.rename = json!({"changes": {
        "file:///C:/rename-project/src/large.rs": [
            {"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "new_name"}
        ]
    }});
    let mut engine = SymbolToolEngine::new();
    let plan = engine
        .prepare_rename(&mut backend, rename_request(), SymbolCancellation::new())
        .await
        .unwrap();
    assert_eq!(plan.files.len(), 1);
    assert!(plan.files[0].after_preview.len() <= 4 * 1024);
    assert!(plan.files[0].after_preview.len() < large.len());

    let export = engine.export_prepared_rename(&plan.plan_id, &plan.plan_hash).unwrap();
    assert_eq!(export.schema_version, 1);
    assert_eq!(export.plan, plan);
    assert_eq!(export.transaction.files.len(), 1);
    let mut expected = large.clone();
    expected.replace_range(3..6, "new_name");
    assert_eq!(export.transaction.files[0].output, expected.as_bytes());
    assert!(export.transaction.files[0].output.len() > 4 * 1024);

    // Inert: the workspace is untouched and the plan is still retained.
    assert_eq!(
        backend.files.lock().unwrap()[Path::new("src/large.rs")].bytes,
        large.as_bytes()
    );
    let again = engine.export_prepared_rename(&plan.plan_id, &plan.plan_hash).unwrap();
    assert_eq!(again, export);
}

#[tokio::test]
async fn export_rejects_unknown_plan_and_hash_mismatch_without_consuming() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    let plan = engine
        .prepare_rename(&mut backend, rename_request(), SymbolCancellation::new())
        .await
        .unwrap();

    assert_eq!(
        engine
            .export_prepared_rename("rename_plan_v1_unknown", &plan.plan_hash)
            .unwrap_err()
            .code,
        SymbolErrorCode::AddressStale
    );
    assert_eq!(
        engine
            .export_prepared_rename(&plan.plan_id, &"b".repeat(64))
            .unwrap_err()
            .code,
        SymbolErrorCode::RenameConflict
    );
    // A refused export neither consumes nor rewrites the retained plan.
    let export = engine.export_prepared_rename(&plan.plan_id, &plan.plan_hash).unwrap();
    assert_eq!(export.plan, plan);
}

#[tokio::test]
async fn exported_transaction_carries_freshness_identity_and_stale_base_is_refused() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    let plan = engine
        .prepare_rename(&mut backend, rename_request(), SymbolCancellation::new())
        .await
        .unwrap();
    let export = engine.export_prepared_rename(&plan.plan_id, &plan.plan_hash).unwrap();
    assert_eq!(export.transaction.plan_id, plan.plan_id);
    assert_eq!(export.transaction.plan_hash, plan.plan_hash);
    assert_eq!(export.transaction.expected_epoch, plan.mutation_epoch);
    assert_eq!(export.transaction.project, plan.project);
    assert_eq!(export.transaction.files.len(), plan.files.len());
    for (planned, mutation) in plan.files.iter().zip(export.transaction.files.iter()) {
        assert_eq!(mutation.path, planned.path);
        assert_eq!(mutation.expected_identity, planned.base_identity);
        assert_eq!(mutation.created, planned.created);
    }

    // The exported identity is what a host writer checks: a base that moved
    // after preparation is refused, and nothing is written.
    backend.files.lock().unwrap().insert(
        PathBuf::from("src/a.rs"),
        VersionedFile::from_bytes(b"fn changed() {}\r\n".to_vec(), Some("a2".into())),
    );
    let mutator = InMemoryMutator {
        files: Arc::clone(&backend.files),
        commits: Mutex::new(Vec::new()),
    };
    assert_eq!(
        mutator.commit(export.transaction).await.unwrap_err().code,
        SymbolErrorCode::RenameConflict
    );
    assert!(mutator.commits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn atomic_file_creation_is_planned_and_committed_but_file_rename_is_not() {
    let mut backend = fixture_backend();
    backend.rename = json!({"documentChanges": [
        {"kind": "create", "uri": "file:///C:/rename-project/src/generated.rs"},
        {"textDocument": {"uri": "file:///C:/rename-project/src/generated.rs", "version": null},
         "edits": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                    "newText": "fn generated() {}\n"}]}
    ]});
    let mut engine = SymbolToolEngine::new();
    let plan = engine.prepare_rename(&mut backend, rename_request(), SymbolCancellation::new()).await.unwrap();
    assert!(plan.files[0].created);
    let approval = Approval { approved: true, requests: Mutex::new(Vec::new()) };
    let mutator = InMemoryMutator { files: Arc::clone(&backend.files), commits: Mutex::new(Vec::new()) };
    engine.apply_rename(&plan.plan_id, &approval, &mutator).await.unwrap();
    assert_eq!(backend.files.lock().unwrap()[Path::new("src/generated.rs")].bytes, b"fn generated() {}\n");
}
