use flint_symbols::cache::BoundedLru;
use async_trait::async_trait;
use flint_core::{
    CanonicalProjectIdentity, MutationKind, MutationPath, MutationSourceClass,
    WorkspaceMutationEventV2,
};
use flint_symbols::{
    CacheState, FindReferencesQuery, FindReferencesRequest, FindSymbolQuery, FindSymbolRequest,
    LanguageKey, MatchMode, OverviewQuery, OverviewRequest, PositionEncoding, SemanticContext,
    SemanticDocumentResponse, ServerIdentity, SymbolCancellation, SymbolError, SymbolErrorCode,
    SymbolSemanticBackend, SymbolTarget, SymbolToolEngine, VersionedFile,
};
use flint_symbols::cache::CacheHitEvidence;
use lsp_types::Position;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[test]
fn deterministic_lru_enforces_entry_and_byte_bounds() {
    let mut cache = BoundedLru::new(2, 10);
    assert!(cache.insert("a", "one", 3));
    assert!(cache.insert("b", "two", 3));
    assert_eq!(cache.get(&"a"), Some(&"one"));
    assert!(cache.insert("c", "three", 5));
    assert!(cache.get(&"b").is_none());
    assert_eq!(cache.get(&"a"), Some(&"one"));
    assert_eq!(cache.get(&"c"), Some(&"three"));
    assert_eq!(cache.stats().entries, 2);
    assert_eq!(cache.stats().bytes, 8);

    assert!(!cache.insert("oversized", "value", 11));
    assert_eq!(cache.stats().entries, 2);
}

#[test]
fn invalidation_removes_only_matching_entries_or_everything_on_coverage_loss() {
    let mut cache = BoundedLru::new(8, 100);
    cache.insert("src/a.rs", 1, 1);
    cache.insert("src/b.rs", 2, 1);
    cache.remove_where(|key, _| key.ends_with("a.rs"));
    assert!(cache.get(&"src/a.rs").is_none());
    assert_eq!(cache.get(&"src/b.rs"), Some(&2));
    cache.clear();
    assert_eq!(cache.stats().entries, 0);
}

struct CountingBackend {
    context: SemanticContext,
    files: BTreeMap<PathBuf, VersionedFile>,
    response: Value,
    document_calls: usize,
    reference_calls: usize,
    cache_hits: Vec<CacheHitEvidence>,
    advance_generation: bool,
}

#[async_trait]
impl SymbolSemanticBackend for CountingBackend {
    fn context(&self) -> SemanticContext {
        self.context.clone()
    }

    async fn document_symbols(
        &mut self,
        path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<SemanticDocumentResponse, SymbolError> {
        self.document_calls += 1;
        if self.advance_generation {
            self.context.generation += 1;
        }
        Ok(SemanticDocumentResponse {
            response: self.response.clone(),
            file: self.files.get(path).unwrap().clone(),
        })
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
        self.reference_calls += 1;
        Ok(json!([]))
    }

    async fn read_versioned(
        &mut self,
        path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<VersionedFile, SymbolError> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::SourceUnreadable, "missing"))
    }

    async fn record_cache_hit(&mut self, evidence: CacheHitEvidence) -> Result<(), SymbolError> {
        self.cache_hits.push(evidence);
        Ok(())
    }
}

fn fixture_backend() -> CountingBackend {
    CountingBackend {
        context: SemanticContext {
            project: CanonicalProjectIdentity {
                schema_version: 1,
                project_id: "cache-project".into(),
                canonical_root: PathBuf::from("C:/cache-project"),
            },
            language: LanguageKey::Rust,
            generation: 1,
            epoch: 1,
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
        files: BTreeMap::from([(
            PathBuf::from("src/lib.rs"),
            VersionedFile::from_bytes(b"fn cached() {}\n".to_vec(), Some("v1".into())),
        )]),
        response: json!([{
            "name": "cached", "kind": 12,
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 14}},
            "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}}
        }]),
        document_calls: 0,
        reference_calls: 0,
        cache_hits: Vec::new(),
        advance_generation: false,
    }
}

#[tokio::test]
async fn repeated_references_hit_cache_without_a_second_lsp_request_then_invalidate_on_mutation() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    let request = || FindReferencesRequest {
        queries: vec![FindReferencesQuery {
            target: SymbolTarget::Position { path: PathBuf::from("src/lib.rs"), line: 1, column: 4 },
            include_declaration: true,
            scope_path: None,
            context_lines: 0,
            limit: 100,
            cursor: None,
        }],
    };
    let first = engine.references(&mut backend, request(), SymbolCancellation::new()).await;
    let second = engine.references(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(first.results[0].cache.state, CacheState::Miss);
    assert_eq!(second.results[0].cache.state, CacheState::Hit);
    assert_eq!(backend.reference_calls, 1);
    assert!(backend.cache_hits.last().unwrap().no_new_lsp_request);

    backend.context.epoch += 1;
    engine.apply_mutation(&WorkspaceMutationEventV2 {
        schema_version: 2,
        project: backend.context.project.clone(),
        epoch: backend.context.epoch,
        operation_id: "external-change".into(),
        source_class: MutationSourceClass::Watcher,
        paths: vec![MutationPath {
            path: PathBuf::from("src/lib.rs"), kind: MutationKind::Modified,
            before: None, after: None, renamed_from: None,
        }],
        transaction_id: None,
        complete: true,
    });
    let third = engine.references(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(third.results[0].cache.state, CacheState::Miss);
    assert_eq!(backend.reference_calls, 2);
}

fn request() -> OverviewRequest {
    OverviewRequest {
        queries: vec![OverviewQuery {
            path: PathBuf::from("src/lib.rs"),
            depth: 0,
            kinds: None,
            limit: 100,
            cursor: None,
        }],
    }
}

#[tokio::test]
async fn same_query_hits_without_lsp_and_mutation_invalidates_both_layers() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    let first = engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    let second = engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(backend.document_calls, 1);
    assert_eq!(second.results[0].cache.state, CacheState::Hit);
    assert_eq!(second.results[0].cache.source_evidence_id.as_deref(), Some(first.results[0].evidence_id.as_str()));
    assert!(backend.cache_hits.last().unwrap().no_new_lsp_request);

    let find = engine
        .find(
            &mut backend,
            FindSymbolRequest {
                queries: vec![FindSymbolQuery {
                    name_path: "cached".into(),
                    path: Some(PathBuf::from("src/lib.rs")),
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
    assert_eq!(backend.document_calls, 1, "document-symbol cache must skip a second LSP call");
    assert_eq!(find.results[0].cache.state, CacheState::Hit);

    // Same-length replacement receives a new content identity and a broker event.
    backend.files.insert(
        PathBuf::from("src/lib.rs"),
        VersionedFile::from_bytes(b"fn change() {}\n".to_vec(), Some("v2".into())),
    );
    backend.context.epoch = 2;
    engine.apply_mutation(&WorkspaceMutationEventV2 {
        schema_version: 2,
        project: backend.context.project.clone(),
        epoch: 2,
        operation_id: "watch-2".into(),
        source_class: MutationSourceClass::Watcher,
        paths: vec![MutationPath {
            path: PathBuf::from("src/lib.rs"),
            kind: MutationKind::Modified,
            before: None,
            after: None,
            renamed_from: None,
        }],
        transaction_id: None,
        complete: true,
    });
    let third = engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(third.results[0].cache.state, CacheState::Miss);
    assert_eq!(backend.document_calls, 2);
}

#[tokio::test]
async fn valid_empty_results_cache_and_stale_generation_responses_do_not() {
    let mut backend = fixture_backend();
    backend.response = json!([]);
    let mut engine = SymbolToolEngine::new();
    engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    let hit = engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert!(hit.results[0].items.is_empty());
    assert_eq!(hit.results[0].cache.state, CacheState::Hit);
    assert_eq!(backend.document_calls, 1);

    let mut stale_backend = fixture_backend();
    stale_backend.advance_generation = true;
    let mut stale_engine = SymbolToolEngine::new();
    let stale = stale_engine
        .overview(&mut stale_backend, request(), SymbolCancellation::new())
        .await;
    assert_eq!(stale.results[0].error.as_ref().unwrap().code, SymbolErrorCode::AddressStale);
    assert_eq!(stale_engine.cache_stats().documents.entries, 0);
    assert_eq!(stale_engine.cache_stats().operations.entries, 0);
}

#[tokio::test]
async fn policy_catalog_adapter_settings_and_generation_change_the_right_keys() {
    let mut backend = fixture_backend();
    let mut engine = SymbolToolEngine::new();
    engine.overview(&mut backend, request(), SymbolCancellation::new()).await;

    backend.context.policy_fingerprint = "policy-v2".into();
    let policy = engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(backend.document_calls, 1, "policy changes may reuse exact document symbols");
    assert_eq!(policy.results[0].cache.state, CacheState::Hit);

    backend.context.catalog_version = "catalog-v2".into();
    engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(backend.document_calls, 1, "catalog-only operation keys must not fabricate a new LSP call");

    backend.context.settings_fingerprint = "settings-v2".into();
    engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(backend.document_calls, 2);

    backend.context.adapter_version += 1;
    engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(backend.document_calls, 3);

    backend.context.generation += 1;
    engine.overview(&mut backend, request(), SymbolCancellation::new()).await;
    assert_eq!(backend.document_calls, 4);
}
