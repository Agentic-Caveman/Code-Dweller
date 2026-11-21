use async_trait::async_trait;
use flint_core::CanonicalProjectIdentity;
use flint_symbols::{
    BatchStatus, FindReferencesQuery, FindReferencesRequest, FindSymbolQuery, FindSymbolRequest,
    LanguageKey, MatchMode, OverviewQuery, OverviewRequest, PositionEncoding,
    SemanticContext, SemanticDocumentResponse, ServerIdentity, SymbolCancellation,
    SymbolError, SymbolErrorCode, SymbolKind, SymbolSemanticBackend, SymbolTarget,
    SymbolToolEngine, VersionedFile,
};
use flint_symbols::cache::CacheHitEvidence;
use lsp_types::Position;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct FakeBackend {
    context: SemanticContext,
    files: BTreeMap<PathBuf, VersionedFile>,
    documents: BTreeMap<PathBuf, Value>,
    workspace: Value,
    references: Value,
    document_calls: usize,
    workspace_calls: usize,
    reference_calls: usize,
    reject_unready: bool,
    cache_hits: Vec<CacheHitEvidence>,
    advance_generation_on_document: bool,
}

#[async_trait]
impl SymbolSemanticBackend for FakeBackend {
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
        path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<SemanticDocumentResponse, SymbolError> {
        self.document_calls += 1;
        if self.advance_generation_on_document {
            self.context.generation += 1;
        }
        Ok(SemanticDocumentResponse {
            response: self
                .documents
                .get(path)
                .cloned()
                .ok_or_else(|| SymbolError::new(SymbolErrorCode::SourceUnreadable, "missing fixture"))?,
            file: self.read_versioned(path, &SymbolCancellation::new()).await?,
        })
    }

    async fn workspace_symbols(
        &mut self,
        _query: &str,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.workspace_calls += 1;
        Ok(self.workspace.clone())
    }

    async fn references(
        &mut self,
        _path: &Path,
        _position: Position,
        _include_declaration: bool,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.reference_calls += 1;
        Ok(self.references.clone())
    }

    async fn read_versioned(
        &mut self,
        path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<VersionedFile, SymbolError> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::SourceUnreadable, "missing fixture"))
    }

    async fn record_cache_hit(&mut self, evidence: CacheHitEvidence) -> Result<(), SymbolError> {
        self.cache_hits.push(evidence);
        Ok(())
    }
}

fn backend() -> FakeBackend {
    let source = "struct Service {}\nimpl Service {\n  fn handle(&self) {}\n  fn handle(&self, value: i32) {}\n  fn slash/name(&self) {}\n}\nfn other() { let _ = \"🙂\"; }\n";
    let path = PathBuf::from("src/service.rs");
    let document = json!([
        {
            "name": "Service", "kind": 23,
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 5, "character": 1}},
            "selectionRange": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 14}},
            "children": [
                {"name": "handle", "kind": 6,
                 "range": {"start": {"line": 2, "character": 2}, "end": {"line": 2, "character": 21}},
                 "selectionRange": {"start": {"line": 2, "character": 5}, "end": {"line": 2, "character": 11}}},
                {"name": "handle", "kind": 6,
                 "range": {"start": {"line": 3, "character": 2}, "end": {"line": 3, "character": 33}},
                 "selectionRange": {"start": {"line": 3, "character": 5}, "end": {"line": 3, "character": 11}}},
                {"name": "slash/name", "kind": 6,
                 "range": {"start": {"line": 4, "character": 2}, "end": {"line": 4, "character": 25}},
                 "selectionRange": {"start": {"line": 4, "character": 5}, "end": {"line": 4, "character": 15}}}
            ]
        },
        {"name": "other", "kind": 12,
         "range": {"start": {"line": 6, "character": 0}, "end": {"line": 6, "character": 28}},
         "selectionRange": {"start": {"line": 6, "character": 3}, "end": {"line": 6, "character": 8}}}
    ]);
    FakeBackend {
        context: SemanticContext {
            project: CanonicalProjectIdentity {
                schema_version: 1,
                project_id: "read-project".into(),
                canonical_root: PathBuf::from("C:/read-project"),
            },
            language: LanguageKey::Rust,
            generation: 4,
            epoch: 9,
            adapter_version: 1,
            catalog_version: "catalog-v1".into(),
            policy_fingerprint: "policy-v1".into(),
            settings_fingerprint: "settings-v1".into(),
            position_encoding: PositionEncoding::Utf16,
            server: ServerIdentity {
                component_id: "fixture-lsp".into(),
                version: "1.0.0".into(),
                entrypoint_sha256: "a".repeat(64),
            },
        },
        files: BTreeMap::from([(path.clone(), VersionedFile::from_bytes(source.as_bytes().to_vec(), Some("v1".into())))]),
        documents: BTreeMap::from([(path, document)]),
        workspace: json!([]),
        references: json!([
            {"uri": "file:///C:/read-project/src/service.rs", "range": {
                "start": {"line": 6, "character": 3}, "end": {"line": 6, "character": 8}
            }},
            {"uri": "file:///C:/external/dependency.rs", "range": {
                "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}
            }}
        ]),
        document_calls: 0,
        workspace_calls: 0,
        reference_calls: 0,
        reject_unready: false,
        cache_hits: Vec::new(),
        advance_generation_on_document: false,
    }
}

#[tokio::test]
async fn references_require_project_index_before_querying_server() {
    let mut backend = backend();
    backend.reject_unready = true;
    let response = SymbolToolEngine::new().references(
        &mut backend,
        FindReferencesRequest { queries: vec![FindReferencesQuery {
            target: SymbolTarget::Position { path: PathBuf::from("src/service.rs"), line: 1, column: 8 },
            include_declaration: true, scope_path: None, context_lines: 0, limit: 100, cursor: None,
        }] },
        SymbolCancellation::new(),
    ).await;
    assert_eq!(response.status, BatchStatus::Failed);
    assert_eq!(response.results[0].error.as_ref().unwrap().code, SymbolErrorCode::RequestTimedOut);
    assert_eq!(backend.reference_calls, 0);
}

#[tokio::test]
async fn hierarchical_normalization_disambiguates_overloads_and_escapes_segments() {
    let mut backend = backend();
    let mut engine = SymbolToolEngine::new();
    let response = engine
        .overview(
            &mut backend,
            OverviewRequest {
                queries: vec![OverviewQuery {
                    path: PathBuf::from("src/service.rs"),
                    depth: 2,
                    kinds: None,
                    limit: 100,
                    cursor: None,
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(response.status, BatchStatus::Success);
    let service = &response.results[0].items[0];
    assert_eq!(service.kind, SymbolKind::Struct);
    assert_eq!(service.children[0].name_path, "Service/handle[0]");
    assert_eq!(service.children[1].name_path, "Service/handle[1]");
    assert_eq!(service.children[2].name_path, "Service/slash~1name");
    assert_ne!(service.children[0].symbol_id, service.children[1].symbol_id);
}

#[tokio::test]
async fn batched_find_is_independent_deterministic_and_body_bounded() {
    let mut backend = backend();
    let mut engine = SymbolToolEngine::new();
    let response = engine
        .find(
            &mut backend,
            FindSymbolRequest {
                queries: vec![
                    FindSymbolQuery {
                        name_path: "Service/handle[1]".into(),
                        path: Some(PathBuf::from("src/service.rs")),
                        match_mode: MatchMode::Exact,
                        depth: 0,
                        include_body: true,
                        kinds: None,
                        limit: 50,
                        cursor: None,
                    },
                    FindSymbolQuery {
                        name_path: String::new(),
                        path: None,
                        match_mode: MatchMode::Exact,
                        depth: 0,
                        include_body: false,
                        kinds: None,
                        limit: 50,
                        cursor: None,
                    },
                ],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(response.status, BatchStatus::Partial);
    assert_eq!(response.results[0].items.len(), 1);
    assert!(response.results[0].items[0].body.as_deref().unwrap().contains("fn handle"));
    assert_eq!(response.results[1].error.as_ref().unwrap().code, SymbolErrorCode::RequestInvalid);
}

#[tokio::test]
async fn flat_workspace_symbols_get_stable_overload_paths_and_final_segment_substring_matching() {
    let mut backend = backend();
    backend.workspace = json!([
        {"name": "handle", "kind": 6, "containerName": "Service", "location": {
            "uri": "file:///C:/read-project/src/service.rs",
            "range": {"start": {"line": 3, "character": 5}, "end": {"line": 3, "character": 11}}
        }},
        {"name": "handle", "kind": 6, "containerName": "Service", "location": {
            "uri": "file:///C:/read-project/src/service.rs",
            "range": {"start": {"line": 2, "character": 5}, "end": {"line": 2, "character": 11}}
        }}
    ]);
    let mut engine = SymbolToolEngine::new();
    let response = engine
        .find(
            &mut backend,
            FindSymbolRequest {
                queries: vec![
                    FindSymbolQuery {
                        name_path: "Service/handle[1]".into(),
                        path: None,
                        match_mode: MatchMode::Exact,
                        depth: 0,
                        include_body: false,
                        kinds: None,
                        limit: 50,
                        cursor: None,
                    },
                    FindSymbolQuery {
                        name_path: "Service/hand".into(),
                        path: None,
                        match_mode: MatchMode::Substring,
                        depth: 0,
                        include_body: false,
                        kinds: None,
                        limit: 50,
                        cursor: None,
                    },
                ],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(response.status, BatchStatus::Success);
    assert_eq!(response.results[0].items[0].range.start.line, 4);
    assert_eq!(response.results[1].items.len(), 2);
}

#[tokio::test]
async fn included_bodies_are_capped_and_reported_incomplete() {
    let mut backend = backend();
    let path = PathBuf::from("src/huge.rs");
    let source = format!("fn huge() {{ /*{}*/ }}", "x".repeat(40_000));
    backend.files.insert(
        path.clone(),
        VersionedFile::from_bytes(source.as_bytes().to_vec(), Some("huge-v1".into())),
    );
    backend.documents.insert(
        path.clone(),
        json!([{
            "name": "huge", "kind": 12,
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": source.len()}},
            "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}}
        }]),
    );
    let mut engine = SymbolToolEngine::new();
    let response = engine
        .find(
            &mut backend,
            FindSymbolRequest {
                queries: vec![FindSymbolQuery {
                    name_path: "huge".into(),
                    path: Some(path),
                    match_mode: MatchMode::Exact,
                    depth: 0,
                    include_body: true,
                    kinds: None,
                    limit: 50,
                    cursor: None,
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(response.results[0].items[0].body.as_ref().unwrap().len(), 32 * 1024);
    assert!(response.results[0]
        .completeness
        .incomplete_reasons
        .contains(&flint_symbols::IncompleteReason::BodyTruncated));
}

#[tokio::test]
async fn model_output_over_256k_drops_bodies_before_results() {
    let mut backend = backend();
    let path = PathBuf::from("src/many.rs");
    let mut source = String::new();
    let mut symbols = Vec::new();
    for index in 0..10u32 {
        let line = format!("fn huge{index}() {{ /*{}*/ }}", "x".repeat(40_000));
        symbols.push(json!({
            "name": format!("huge{index}"), "kind": 12,
            "range": {"start": {"line": index, "character": 0}, "end": {"line": index, "character": line.len()}},
            "selectionRange": {"start": {"line": index, "character": 3}, "end": {"line": index, "character": 8 + index.to_string().len()}}
        }));
        source.push_str(&line);
        source.push('\n');
    }
    backend.files.insert(
        path.clone(),
        VersionedFile::from_bytes(source.into_bytes(), Some("many-v1".into())),
    );
    backend.documents.insert(path.clone(), Value::Array(symbols));
    let mut engine = SymbolToolEngine::new();
    let response = engine
        .find(
            &mut backend,
            FindSymbolRequest {
                queries: vec![FindSymbolQuery {
                    name_path: "huge".into(),
                    path: Some(path),
                    match_mode: MatchMode::Substring,
                    depth: 0,
                    include_body: true,
                    kinds: None,
                    limit: 50,
                    cursor: None,
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert!(response.results[0].items.iter().all(|symbol| symbol.body.is_none()));
    assert!(response.results[0]
        .completeness
        .incomplete_reasons
        .contains(&flint_symbols::IncompleteReason::OutputLimit));
    assert!(serde_json::to_vec(&response).unwrap().len() <= 256 * 1024);
}

#[tokio::test]
async fn references_resolve_opaque_addresses_and_stale_after_epoch_change() {
    let mut backend = backend();
    let mut engine = SymbolToolEngine::new();
    let found = engine
        .find(
            &mut backend,
            FindSymbolRequest {
                queries: vec![FindSymbolQuery {
                    name_path: "other".into(),
                    path: Some(PathBuf::from("src/service.rs")),
                    match_mode: MatchMode::Exact,
                    depth: 0,
                    include_body: false,
                    kinds: None,
                    limit: 50,
                    cursor: None,
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    let symbol_id = found.results[0].items[0].symbol_id.clone();
    let references = engine
        .references(
            &mut backend,
            FindReferencesRequest {
                queries: vec![FindReferencesQuery {
                    target: SymbolTarget::SymbolId { symbol_id: symbol_id.clone() },
                    include_declaration: false,
                    scope_path: Some(PathBuf::from("src")),
                    context_lines: 0,
                    limit: 100,
                    cursor: None,
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(references.status, BatchStatus::Success);
    assert_eq!(references.results[0].items.len(), 1);
    assert!(!references.results[0].items[0].external);

    backend.context.epoch += 1;
    let stale = engine
        .references(
            &mut backend,
            FindReferencesRequest {
                queries: vec![FindReferencesQuery {
                    target: SymbolTarget::SymbolId { symbol_id },
                    include_declaration: false,
                    scope_path: None,
                    context_lines: 0,
                    limit: 100,
                    cursor: None,
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(stale.results[0].error.as_ref().unwrap().code, SymbolErrorCode::AddressStale);
}

#[tokio::test]
async fn cursors_page_deterministically_and_reject_changed_queries() {
    let mut backend = backend();
    let mut engine = SymbolToolEngine::new();
    let request = OverviewRequest {
        queries: vec![OverviewQuery {
            path: PathBuf::from("src/service.rs"),
            depth: 0,
            kinds: None,
            limit: 1,
            cursor: None,
        }],
    };
    let first = engine.overview(&mut backend, request.clone(), SymbolCancellation::new()).await;
    let cursor = first.results[0].next_cursor.clone().unwrap();
    let mut continued = request;
    continued.queries[0].cursor = Some(cursor.clone());
    let second = engine.overview(&mut backend, continued, SymbolCancellation::new()).await;
    assert_ne!(first.results[0].items[0].name, second.results[0].items[0].name);

    let changed = engine
        .overview(
            &mut backend,
            OverviewRequest {
                queries: vec![OverviewQuery {
                    path: PathBuf::from("src/service.rs"),
                    depth: 1,
                    kinds: None,
                    limit: 1,
                    cursor: Some(cursor),
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(changed.results[0].error.as_ref().unwrap().code, SymbolErrorCode::CursorInvalid);

    backend.context.epoch += 1;
    let stale = engine
        .overview(
            &mut backend,
            OverviewRequest {
                queries: vec![OverviewQuery {
                    path: PathBuf::from("src/service.rs"),
                    depth: 0,
                    kinds: None,
                    limit: 1,
                    cursor: Some(first.results[0].next_cursor.clone().unwrap()),
                }],
            },
            SymbolCancellation::new(),
        )
        .await;
    assert_eq!(stale.results[0].error.as_ref().unwrap().code, SymbolErrorCode::CursorStale);
}
