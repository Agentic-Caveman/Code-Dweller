//! Batched semantic read tools, bounded result shaping, and opaque pagination.

use crate::document::{decode_document, source_to_lsp_position, PositionEncoding, VersionedFile};
use crate::cache::{BoundedLru, CacheHitEvidence, CacheStats};
use crate::limits::{BODY_LIMIT_BYTES, RESULT_LIMIT_BYTES};
use crate::name_path::{NameMatchMode, NamePath};
use crate::normalize::{
    normalize_flat, normalize_nested, parse_document_response, remint_symbols, symbol_order,
    AddressRegistry, NormalizeContext,
};
use crate::{
    CacheMetadata, CacheState, Completeness, FindReferencesQuery, FindReferencesRequest,
    FindSymbolQuery, FindSymbolRequest, IncompleteReason, LanguageKey, MatchMode,
    NormalizedSymbol, OverviewQuery, OverviewRequest, SourcePosition, SourceRange,
    SymbolCancellation, SymbolError, SymbolErrorCode, SymbolKind, SymbolTarget,
};
use async_trait::async_trait;
use flint_core::CanonicalProjectIdentity;
use lsp_types::{DocumentSymbolResponse, Location, Position, SymbolInformation};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const CURSOR_MAX_ENTRIES: usize = 64;
const CURSOR_MAX_BYTES: usize = 64 * 1024 * 1024;
const CURSOR_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerIdentity {
    pub component_id: String,
    pub version: String,
    pub entrypoint_sha256: String,
}

#[derive(Debug, Clone)]
pub struct SemanticContext {
    pub project: CanonicalProjectIdentity,
    pub language: LanguageKey,
    pub generation: u64,
    pub epoch: u64,
    pub adapter_version: u32,
    pub catalog_version: String,
    pub policy_fingerprint: String,
    pub settings_fingerprint: String,
    pub position_encoding: PositionEncoding,
    pub server: ServerIdentity,
}

#[derive(Debug, Clone)]
pub struct SemanticDocumentResponse {
    pub response: Value,
    pub file: VersionedFile,
}

#[async_trait]
pub trait SymbolSemanticBackend: Send {
    fn context(&self) -> SemanticContext;

    async fn ensure_ready(&mut self, _cancellation: &SymbolCancellation) -> Result<(), SymbolError> {
        Ok(())
    }

    async fn ensure_cross_file_ready(
        &mut self,
        _path: &Path,
        _cancellation: &SymbolCancellation,
    ) -> Result<(), SymbolError> {
        Ok(())
    }

    async fn document_symbols(
        &mut self,
        path: &Path,
        cancellation: &SymbolCancellation,
    ) -> Result<SemanticDocumentResponse, SymbolError>;

    async fn workspace_symbols(
        &mut self,
        query: &str,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError>;

    async fn references(
        &mut self,
        path: &Path,
        position: Position,
        include_declaration: bool,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError>;

    async fn read_versioned(
        &mut self,
        path: &Path,
        cancellation: &SymbolCancellation,
    ) -> Result<VersionedFile, SymbolError>;

    async fn record_cache_hit(&mut self, _evidence: CacheHitEvidence) -> Result<(), SymbolError> {
        Ok(())
    }

    async fn prepare_rename(
        &mut self,
        _path: &Path,
        _position: Position,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        Err(SymbolError::new(SymbolErrorCode::OperationUnsupported, "prepare rename is unsupported"))
    }

    async fn rename(
        &mut self,
        _path: &Path,
        _position: Position,
        _new_name: &str,
        _cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        Err(SymbolError::new(SymbolErrorCode::OperationUnsupported, "rename is unsupported"))
    }
}

#[async_trait]
impl SymbolSemanticBackend for crate::LanguageSession {
    fn context(&self) -> SemanticContext {
        self.semantic_context()
    }

    async fn ensure_ready(&mut self, cancellation: &SymbolCancellation) -> Result<(), SymbolError> {
        self.ensure_workspace_ready(cancellation).await
    }

    async fn ensure_cross_file_ready(
        &mut self,
        path: &Path,
        cancellation: &SymbolCancellation,
    ) -> Result<(), SymbolError> {
        self.open_document(path).await?;
        self.ensure_workspace_ready(cancellation).await?;
        self.ensure_typescript_project_loaded(cancellation).await
    }

    async fn document_symbols(
        &mut self,
        path: &Path,
        cancellation: &SymbolCancellation,
    ) -> Result<SemanticDocumentResponse, SymbolError> {
        self.open_document(path).await?;
        self.ensure_workspace_ready(cancellation).await?;
        let file = self.read_versioned_file(path).await?;
        let response = self
            .request_read(
                crate::OperationKind::DocumentSymbols,
                "textDocument/documentSymbol",
                json!({"textDocument": {"uri": self.document_uri(path)}}),
                cancellation.clone(),
            )
            .await?;
        Ok(SemanticDocumentResponse { response, file })
    }

    async fn workspace_symbols(
        &mut self,
        query: &str,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.ensure_workspace_ready(cancellation).await?;
        self.request_read(
            crate::OperationKind::WorkspaceSymbols,
            "workspace/symbol",
            json!({"query": query}),
            cancellation.clone(),
        )
        .await
    }

    async fn references(
        &mut self,
        path: &Path,
        position: Position,
        include_declaration: bool,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.open_document(path).await?;
        self.ensure_workspace_ready(cancellation).await?;
        self.request_read(
            crate::OperationKind::References,
            "textDocument/references",
            json!({
                "textDocument": {"uri": self.document_uri(path)},
                "position": position,
                "context": {"includeDeclaration": include_declaration}
            }),
            cancellation.clone(),
        )
        .await
    }

    async fn read_versioned(
        &mut self,
        path: &Path,
        cancellation: &SymbolCancellation,
    ) -> Result<VersionedFile, SymbolError> {
        if cancellation.is_cancelled() {
            return Err(SymbolError::new(SymbolErrorCode::RequestCancelled, "source read cancelled"));
        }
        self.read_versioned_file(path).await
    }

    async fn record_cache_hit(&mut self, evidence: CacheHitEvidence) -> Result<(), SymbolError> {
        crate::LanguageSession::record_cache_hit(self, evidence).await
    }

    async fn prepare_rename(
        &mut self,
        path: &Path,
        position: Position,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.open_document(path).await?;
        self.ensure_workspace_ready(cancellation).await?;
        self.ensure_typescript_project_loaded(cancellation).await?;
        self.request_read(
            crate::OperationKind::PrepareRename,
            "textDocument/prepareRename",
            json!({"textDocument": {"uri": self.document_uri(path)}, "position": position}),
            cancellation.clone(),
        )
        .await
    }

    async fn rename(
        &mut self,
        path: &Path,
        position: Position,
        new_name: &str,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        self.open_document(path).await?;
        self.ensure_workspace_ready(cancellation).await?;
        self.request_read(
            crate::OperationKind::Rename,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": self.document_uri(path)},
                "position": position,
                "newName": new_name
            }),
            cancellation.clone(),
        )
        .await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Success,
    Partial,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadQueryResult<T> {
    pub query_index: usize,
    pub items: Vec<T>,
    pub error: Option<SymbolError>,
    pub evidence_id: String,
    pub server: ServerIdentity,
    pub cache: CacheMetadata,
    pub completeness: Completeness,
    pub total_count: usize,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult<T> {
    pub status: BatchStatus,
    pub results: Vec<ReadQueryResult<T>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceLocation {
    pub path: PathBuf,
    pub range: SourceRange,
    pub external: bool,
    pub context: Vec<String>,
    pub containing_symbol: Option<String>,
}

struct CursorEntry {
    query_hash: String,
    project_id: String,
    language: LanguageKey,
    generation: u64,
    epoch: u64,
    kind: &'static str,
    items: Value,
    offset: usize,
    bytes: usize,
    used: u64,
    expires: Instant,
}

struct PageSpec<'a> {
    index: usize,
    evidence_id: String,
    context: &'a SemanticContext,
    kind: &'static str,
    query_hash: &'a str,
    offset: usize,
    limit: usize,
    cache: CacheMetadata,
}

#[derive(Default)]
struct CursorRegistry {
    entries: HashMap<String, CursorEntry>,
    bytes: usize,
    tick: u64,
}

impl CursorRegistry {
    fn insert<T: Serialize>(
        &mut self,
        kind: &'static str,
        query_hash: &str,
        context: &SemanticContext,
        items: &[T],
        offset: usize,
    ) -> Result<String, SymbolError> {
        let items = serde_json::to_value(items)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        let encoded = serde_json::to_vec(&items)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        if encoded.len() > CURSOR_MAX_BYTES {
            return Err(SymbolError::new(SymbolErrorCode::ResultTooLarge, "cursor result set exceeds 64 MiB"));
        }
        self.tick += 1;
        let handle = format!(
            "cursor_v1_{}",
            crate::sha256_hex(
                format!(
                    "{kind}\0{query_hash}\0{}\0{}\0{}\0{offset}\0{}",
                    context.project.project_id,
                    context.generation,
                    context.epoch,
                    crate::sha256_hex(&encoded)
                )
                .as_bytes()
            )
        );
        let bytes = handle.len() + query_hash.len() + encoded.len();
        if let Some(old) = self.entries.remove(&handle) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.entries.insert(
            handle.clone(),
            CursorEntry {
                query_hash: query_hash.into(),
                project_id: context.project.project_id.clone(),
                language: context.language,
                generation: context.generation,
                epoch: context.epoch,
                kind,
                items,
                offset,
                bytes,
                used: self.tick,
                expires: Instant::now() + CURSOR_TTL,
            },
        );
        self.bytes += bytes;
        while self.entries.len() > CURSOR_MAX_ENTRIES || self.bytes > CURSOR_MAX_BYTES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(handle, entry)| (entry.used, *handle))
                .map(|(handle, _)| handle.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
        Ok(handle)
    }

    fn load<T: DeserializeOwned>(
        &mut self,
        handle: &str,
        kind: &'static str,
        query_hash: &str,
        context: &SemanticContext,
    ) -> Result<(Vec<T>, usize), SymbolError> {
        let Some(entry) = self.entries.get_mut(handle) else {
            return Err(SymbolError::new(SymbolErrorCode::CursorInvalid, "cursor is not active"));
        };
        if entry.kind != kind || entry.query_hash != query_hash {
            return Err(SymbolError::new(SymbolErrorCode::CursorInvalid, "cursor query does not match"));
        }
        if entry.project_id != context.project.project_id
            || entry.language != context.language
            || entry.generation != context.generation
            || entry.epoch != context.epoch
            || Instant::now() >= entry.expires
        {
            return Err(SymbolError::new(SymbolErrorCode::CursorStale, "cursor session is stale"));
        }
        self.tick += 1;
        entry.used = self.tick;
        let items = serde_json::from_value(entry.items.clone())
            .map_err(|error| SymbolError::new(SymbolErrorCode::CursorInvalid, error.to_string()))?;
        Ok((items, entry.offset))
    }
}

pub struct SymbolToolEngine {
    addresses: AddressRegistry,
    cursors: CursorRegistry,
    documents: BoundedLru<String, CachedDocument>,
    operations: BoundedLru<String, CachedOperation>,
    pub(crate) rename_plans: BoundedLru<String, Vec<u8>>,
    evidence_sequence: u64,
}

#[derive(Clone)]
struct CachedDocument {
    path: PathBuf,
    symbols: Vec<NormalizedSymbol>,
    source_evidence_id: String,
}

#[derive(Clone)]
enum CachedOperation {
    Symbols {
        items: Vec<NormalizedSymbol>,
        source_evidence_id: String,
    },
    References {
        items: Vec<ReferenceLocation>,
        source_evidence_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticCacheStats {
    pub documents: CacheStats,
    pub operations: CacheStats,
}

impl Default for SymbolToolEngine {
    fn default() -> Self {
        Self {
            addresses: AddressRegistry::default(),
            cursors: CursorRegistry::default(),
            documents: BoundedLru::new(2_000, 128 * 1024 * 1024),
            operations: BoundedLru::new(512, 128 * 1024 * 1024),
            rename_plans: BoundedLru::new(16, 64 * 1024 * 1024),
            evidence_sequence: 0,
        }
    }
}

impl SymbolToolEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cache_stats(&self) -> SemanticCacheStats {
        SemanticCacheStats {
            documents: self.documents.stats(),
            operations: self.operations.stats(),
        }
    }

    pub fn apply_mutation(&mut self, event: &flint_core::WorkspaceMutationEventV2) {
        self.operations.clear();
        if !event.complete
            || event
                .paths
                .iter()
                .any(|path| path.kind == flint_core::MutationKind::CoverageLost)
        {
            self.documents.clear();
        } else {
            self.documents.remove_where(|_, entry| {
                event.paths.iter().any(|path| path.path == entry.path)
            });
        }
    }

    pub(crate) fn resolve_address(
        &mut self,
        handle: &str,
        context: &SemanticContext,
    ) -> Result<(PathBuf, SourcePosition), SymbolError> {
        let address = self.addresses.resolve(
            handle,
            &context.project.project_id,
            context.generation,
            context.epoch,
        )?;
        Ok((address.path, address.selection_range.start))
    }

    pub async fn overview<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        request: OverviewRequest,
        cancellation: SymbolCancellation,
    ) -> BatchResult<NormalizedSymbol> {
        let context = backend.context();
        if request.queries.is_empty() || request.queries.len() > crate::limits::MAX_QUERIES_READ {
            return self.failed_batch(&context, request.queries.len(), SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                "overview queries must contain between 1 and 64 entries",
            ));
        }
        let mut results = Vec::with_capacity(request.queries.len());
        for (index, query) in request.queries.into_iter().enumerate() {
            let result = self.overview_one(backend, &context, index, query, &cancellation).await;
            results.push(result);
        }
        batch(results)
    }

    async fn overview_one<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        index: usize,
        query: OverviewQuery,
        cancellation: &SymbolCancellation,
    ) -> ReadQueryResult<NormalizedSymbol> {
        let evidence = self.evidence_id("overview");
        if let Err(error) = query.validate().and_then(|_| validate_relative(&query.path)) {
            return failed_query(index, error, evidence, context);
        }
        if let Err(error) = backend.ensure_ready(cancellation).await {
            return failed_query(index, error, evidence, context);
        }
        let query_hash = overview_hash(&query);
        let loaded = if let Some(cursor) = &query.cursor {
            self.cursors
                .load(cursor, "overview", &query_hash, context)
                .map(|(items, offset)| (items, offset, CacheMetadata { state: CacheState::Hit, source_evidence_id: None }))
        } else {
            let cache_key = operation_key("overview", &query_hash, context);
            match self.operations.get(&cache_key).cloned() {
                Some(CachedOperation::Symbols { mut items, source_evidence_id }) => {
                    if let Err(error) = remint_symbols(&mut items, &normalize_context(context), &mut self.addresses) {
                        return failed_query(index, error, evidence, context);
                    }
                    let _ = backend.record_cache_hit(CacheHitEvidence {
                        evidence_id: evidence.clone(),
                        source_evidence_id: source_evidence_id.clone(),
                        cache_key_sha256: cache_key.clone(),
                        no_new_lsp_request: true,
                    }).await;
                    Ok((items, 0, CacheMetadata { state: CacheState::Hit, source_evidence_id: Some(source_evidence_id) }))
                }
                _ => match self.normalized_document(backend, context, &query.path, cancellation, &evidence).await {
                Ok((mut symbols, document_source)) => {
                    trim_depth(&mut symbols, query.depth);
                    if let Some(kinds) = &query.kinds {
                        filter_symbol_tree(&mut symbols, kinds);
                    }
                    symbols.sort_by(symbol_order);
                    let bytes = cache_entry_size(&cache_key, &evidence, &symbols);
                    self.operations.insert(cache_key, CachedOperation::Symbols {
                        items: symbols.clone(),
                        source_evidence_id: evidence.clone(),
                    }, bytes);
                    let cache = document_source.map_or(
                        CacheMetadata { state: CacheState::Miss, source_evidence_id: None },
                        |source| CacheMetadata { state: CacheState::Hit, source_evidence_id: Some(source) },
                    );
                    Ok((symbols, 0, cache))
                }
                Err(error) => Err(error),
            }}
        };
        match loaded {
            Ok((items, offset, cache)) => self.symbol_page(items, PageSpec {
                index, evidence_id: evidence, context, kind: "overview", query_hash: &query_hash,
                offset, limit: query.limit as usize, cache,
            }),
            Err(error) => failed_query(index, error, evidence, context),
        }
    }

    pub async fn find<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        request: FindSymbolRequest,
        cancellation: SymbolCancellation,
    ) -> BatchResult<NormalizedSymbol> {
        let context = backend.context();
        if request.queries.is_empty() || request.queries.len() > crate::limits::MAX_QUERIES_READ {
            return self.failed_batch(&context, request.queries.len(), SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                "find queries must contain between 1 and 64 entries",
            ));
        }
        let mut results = Vec::with_capacity(request.queries.len());
        for (index, query) in request.queries.into_iter().enumerate() {
            let result = self.find_one(backend, &context, index, query, &cancellation).await;
            results.push(result);
        }
        batch(results)
    }

    async fn find_one<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        index: usize,
        query: FindSymbolQuery,
        cancellation: &SymbolCancellation,
    ) -> ReadQueryResult<NormalizedSymbol> {
        let evidence = self.evidence_id("find");
        if let Err(error) = query.validate().and_then(|_| {
            query.path.as_deref().map_or(Ok(()), validate_relative)
        }) {
            return failed_query(index, error, evidence, context);
        }
        if let Err(error) = backend.ensure_ready(cancellation).await {
            return failed_query(index, error, evidence, context);
        }
        let query_hash = find_hash(&query);
        let loaded = if let Some(cursor) = &query.cursor {
            self.cursors
                .load(cursor, "find", &query_hash, context)
                .map(|(items, offset)| (items, offset, CacheMetadata { state: CacheState::Hit, source_evidence_id: None }))
        } else {
            let cache_key = operation_key("find", &query_hash, context);
            match self.operations.get(&cache_key).cloned() {
                Some(CachedOperation::Symbols { mut items, source_evidence_id }) => {
                    if let Err(error) = remint_symbols(&mut items, &normalize_context(context), &mut self.addresses) {
                        return failed_query(index, error, evidence, context);
                    }
                    let _ = backend.record_cache_hit(CacheHitEvidence {
                        evidence_id: evidence.clone(),
                        source_evidence_id: source_evidence_id.clone(),
                        cache_key_sha256: cache_key.clone(),
                        no_new_lsp_request: true,
                    }).await;
                    Ok((items, 0, CacheMetadata { state: CacheState::Hit, source_evidence_id: Some(source_evidence_id) }))
                }
                _ => self.find_items(backend, context, &query, cancellation, &evidence).await.map(|(items, document_source)| {
                    let bytes = cache_entry_size(&cache_key, &evidence, &items);
                    self.operations.insert(cache_key, CachedOperation::Symbols {
                        items: items.clone(), source_evidence_id: evidence.clone(),
                    }, bytes);
                    let cache = document_source.map_or(
                        CacheMetadata { state: CacheState::Miss, source_evidence_id: None },
                        |source| CacheMetadata { state: CacheState::Hit, source_evidence_id: Some(source) },
                    );
                    (items, 0, cache)
                }),
            }
        };
        match loaded {
            Ok((items, offset, cache)) => self.symbol_page(items, PageSpec {
                index, evidence_id: evidence, context, kind: "find", query_hash: &query_hash,
                offset, limit: query.limit as usize, cache,
            }),
            Err(error) => failed_query(index, error, evidence, context),
        }
    }

    async fn find_items<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        query: &FindSymbolQuery,
        cancellation: &SymbolCancellation,
        evidence_id: &str,
    ) -> Result<(Vec<NormalizedSymbol>, Option<String>), SymbolError> {
        let (mut symbols, document_source) = if let Some(path) = query.path.as_deref().filter(|path| path.extension().is_some()) {
            self.normalized_document(backend, context, path, cancellation, evidence_id).await?
        } else {
            (self.normalized_workspace(backend, context, &query.name_path, cancellation).await?, None)
        };
        let mut flat = Vec::new();
        flatten_symbols(&symbols, &mut flat);
        let wanted = NamePath::parse(&query.name_path)?;
        let mode = match query.match_mode {
            MatchMode::Exact => NameMatchMode::Exact,
            MatchMode::Substring => NameMatchMode::Substring,
        };
        let scope = query.path.as_deref();
        let mut matches = flat
            .into_iter()
            .filter(|symbol| {
                scope.is_none_or(|scope| symbol.path.starts_with(scope))
                    && query.kinds.as_ref().is_none_or(|kinds| kinds.contains(&symbol.kind))
                    && NamePath::parse(&symbol.name_path).is_ok_and(|full| wanted.matches(&full, mode))
            })
            .collect::<Vec<_>>();
        if query.include_body {
            for symbol in &mut matches {
                let file = decode_document(backend.read_versioned(&symbol.path, cancellation).await?)?;
                symbol.body = Some(slice_source_range(&file.text, symbol.range, BODY_LIMIT_BYTES));
            }
        }
        trim_depth(&mut matches, query.depth);
        matches.sort_by(symbol_order);
        symbols.clear();
        Ok((matches, document_source))
    }

    pub async fn references<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        request: FindReferencesRequest,
        cancellation: SymbolCancellation,
    ) -> BatchResult<ReferenceLocation> {
        let context = backend.context();
        if request.queries.is_empty() || request.queries.len() > crate::limits::MAX_QUERIES_REFERENCES {
            return self.failed_batch(&context, request.queries.len(), SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                "reference queries must contain between 1 and 32 entries",
            ));
        }
        let mut results = Vec::with_capacity(request.queries.len());
        for (index, query) in request.queries.into_iter().enumerate() {
            let result = self.references_one(backend, &context, index, query, &cancellation).await;
            results.push(result);
        }
        batch(results)
    }

    async fn references_one<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        index: usize,
        query: FindReferencesQuery,
        cancellation: &SymbolCancellation,
    ) -> ReadQueryResult<ReferenceLocation> {
        let evidence = self.evidence_id("references");
        if let Err(error) = query.validate().and_then(|_| {
            query.scope_path.as_deref().map_or(Ok(()), validate_relative)
        }) {
            return failed_query(index, error, evidence, context);
        }
        if let Err(error) = backend.ensure_ready(cancellation).await {
            return failed_query(index, error, evidence, context);
        }
        let query_hash = references_hash(&query);
        let loaded = if let Some(cursor) = &query.cursor {
            self.cursors
                .load(cursor, "references", &query_hash, context)
                .map(|(items, offset)| (items, offset, CacheMetadata { state: CacheState::Hit, source_evidence_id: None }))
        } else {
            let cache_key = operation_key("references", &query_hash, context);
            match self.operations.get(&cache_key).cloned() {
                Some(CachedOperation::References { items, source_evidence_id }) => {
                    let _ = backend.record_cache_hit(CacheHitEvidence {
                        evidence_id: evidence.clone(),
                        source_evidence_id: source_evidence_id.clone(),
                        cache_key_sha256: cache_key.clone(),
                        no_new_lsp_request: true,
                    }).await;
                    Ok((items, 0, CacheMetadata { state: CacheState::Hit, source_evidence_id: Some(source_evidence_id) }))
                }
                _ => self.reference_items(backend, context, &query, cancellation, &evidence).await.map(|items| {
                    let bytes = cache_entry_size(&cache_key, &evidence, &items);
                    self.operations.insert(cache_key, CachedOperation::References {
                        items: items.clone(), source_evidence_id: evidence.clone(),
                    }, bytes);
                    (items, 0, CacheMetadata { state: CacheState::Miss, source_evidence_id: None })
                }),
            }
        };
        match loaded {
            Ok((items, offset, cache)) => self.reference_page(items, PageSpec {
                index, evidence_id: evidence, context, kind: "references", query_hash: &query_hash,
                offset, limit: query.limit as usize, cache,
            }),
            Err(error) => failed_query(index, error, evidence, context),
        }
    }

    async fn reference_items<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        query: &FindReferencesQuery,
        cancellation: &SymbolCancellation,
        evidence_id: &str,
    ) -> Result<Vec<ReferenceLocation>, SymbolError> {
        let (path, source_position) = match &query.target {
            SymbolTarget::SymbolId { symbol_id } => {
                let address = self.addresses.resolve(
                    symbol_id,
                    &context.project.project_id,
                    context.generation,
                    context.epoch,
                )?;
                (address.path, address.selection_range.start)
            }
            SymbolTarget::Position { path, line, column } => {
                validate_relative(path)?;
                let position = SourcePosition { line: *line, column: *column };
                position.validate()?;
                (path.clone(), position)
            }
            SymbolTarget::NamePath { path, name_path } => {
                let (symbols, _) = self.normalized_document(backend, context, path, cancellation, evidence_id).await?;
                let mut flat = Vec::new();
                flatten_symbols(&symbols, &mut flat);
                let wanted = NamePath::parse(name_path)?;
                let candidates = flat
                    .into_iter()
                    .filter(|symbol| NamePath::parse(&symbol.name_path).is_ok_and(|full| wanted.matches(&full, NameMatchMode::Exact)))
                    .collect::<Vec<_>>();
                match candidates.as_slice() {
                    [symbol] => (symbol.path.clone(), symbol.selection_range.start),
                    [] => return Err(SymbolError::new(SymbolErrorCode::NotFound, "symbol target not found")),
                    _ => return Err(SymbolError::new(SymbolErrorCode::Ambiguous, "symbol target is ambiguous")),
                }
            }
        };
        backend.ensure_cross_file_ready(&path, cancellation).await?;
        let file = decode_document(backend.read_versioned(&path, cancellation).await?)?;
        let lsp_position = source_to_lsp_position(&file.text, source_position, context.position_encoding)?;
        let response = backend
            .references(&path, lsp_position, query.include_declaration, cancellation)
            .await?;
        let locations: Vec<Location> = serde_json::from_value(response).map_err(|error| {
            SymbolError::new(SymbolErrorCode::ProtocolViolation, format!("invalid references response: {error}"))
        })?;
        let mut items = Vec::new();
        for location in locations {
            let (location_path, external) = uri_path(&context.project.canonical_root, location.uri.as_str())?;
            if let Some(scope) = &query.scope_path {
                if external || !location_path.starts_with(scope) {
                    continue;
                }
            }
            let location_file = match backend.read_versioned(&location_path, cancellation).await {
                Ok(file) => decode_document(file)?,
                Err(_) if external => continue,
                Err(error) => return Err(error),
            };
            let range = SourceRange {
                start: crate::lsp_to_source_position(&location_file.text, location.range.start, context.position_encoding)?,
                end: crate::lsp_to_source_position(&location_file.text, location.range.end, context.position_encoding)?,
            };
            items.push(ReferenceLocation {
                path: location_path,
                range,
                external,
                context: context_lines(&location_file.text, range.start.line, query.context_lines),
                containing_symbol: None,
            });
        }
        items.sort_by(|left, right| left.path.cmp(&right.path).then(left.range.start.cmp(&right.range.start)));
        Ok(items)
    }

    pub(crate) async fn normalized_document<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        path: &Path,
        cancellation: &SymbolCancellation,
        evidence_id: &str,
    ) -> Result<(Vec<NormalizedSymbol>, Option<String>), SymbolError> {
        validate_relative(path)?;
        let current_file = backend.read_versioned(path, cancellation).await?;
        let cache_key = document_key(path, &current_file.identity, context);
        if let Some(cached) = self.documents.get(&cache_key).cloned() {
            let mut symbols = cached.symbols;
            remint_symbols(&mut symbols, &normalize_context(context), &mut self.addresses)?;
            let _ = backend.record_cache_hit(CacheHitEvidence {
                evidence_id: evidence_id.into(),
                source_evidence_id: cached.source_evidence_id.clone(),
                cache_key_sha256: cache_key,
                no_new_lsp_request: true,
            }).await;
            return Ok((symbols, Some(cached.source_evidence_id)));
        }
        let response = backend.document_symbols(path, cancellation).await?;
        if response.file.identity != current_file.identity {
            return Err(SymbolError::new(SymbolErrorCode::AddressStale, "document changed during semantic response"));
        }
        let after = backend.context();
        if after.generation != context.generation || after.epoch != context.epoch {
            return Err(SymbolError::new(SymbolErrorCode::AddressStale, "semantic response belongs to a stale generation"));
        }
        let file = decode_document(response.file)?;
        let normalize_context = normalize_context(context);
        let symbols = match parse_document_response(response.response)? {
            DocumentSymbolResponse::Nested(symbols) => {
                normalize_nested(symbols, path, &file.text, &normalize_context, &mut self.addresses)
            }
            DocumentSymbolResponse::Flat(symbols) => {
                let mut prepared = Vec::with_capacity(symbols.len());
                for symbol in symbols {
                    let (symbol_path, external) = uri_path(&context.project.canonical_root, symbol.location.uri.as_str())?;
                    let text = if symbol_path == path {
                        file.text.clone()
                    } else {
                        decode_document(backend.read_versioned(&symbol_path, cancellation).await?)?.text
                    };
                    prepared.push((symbol, symbol_path, text, external));
                }
                normalize_flat(prepared, &normalize_context, &mut self.addresses)
            }
        }?;
        let bytes = cache_entry_size(&cache_key, evidence_id, &symbols);
        self.documents.insert(
            cache_key,
            CachedDocument {
                path: path.to_path_buf(),
                symbols: symbols.clone(),
                source_evidence_id: evidence_id.into(),
            },
            bytes,
        );
        Ok((symbols, None))
    }

    async fn normalized_workspace<B: SymbolSemanticBackend>(
        &mut self,
        backend: &mut B,
        context: &SemanticContext,
        query: &str,
        cancellation: &SymbolCancellation,
    ) -> Result<Vec<NormalizedSymbol>, SymbolError> {
        let response = backend.workspace_symbols(query, cancellation).await?;
        let symbols: Vec<SymbolInformation> = serde_json::from_value(response).map_err(|error| {
            SymbolError::new(SymbolErrorCode::ProtocolViolation, format!("invalid workspace-symbol response: {error}"))
        })?;
        let mut prepared = Vec::with_capacity(symbols.len());
        for symbol in symbols {
            let (path, external) = uri_path(&context.project.canonical_root, symbol.location.uri.as_str())?;
            let text = match backend.read_versioned(&path, cancellation).await {
                Ok(file) => decode_document(file)?.text,
                Err(_) if external => continue,
                Err(error) => return Err(error),
            };
            prepared.push((symbol, path, text, external));
        }
        normalize_flat(prepared, &normalize_context(context), &mut self.addresses)
    }

    fn symbol_page(
        &mut self,
        all: Vec<NormalizedSymbol>,
        page: PageSpec<'_>,
    ) -> ReadQueryResult<NormalizedSymbol> {
        let total = all.len();
        let mut items = all.iter().skip(page.offset).take(page.limit).cloned().collect::<Vec<_>>();
        let mut reasons = Vec::new();
        if page.offset + items.len() < total {
            reasons.push(IncompleteReason::ResultLimit);
        }
        if items.iter().any(symbol_body_at_limit) {
            reasons.push(IncompleteReason::BodyTruncated);
        }
        if serde_json::to_vec(&items).map_or(usize::MAX, |bytes| bytes.len()) > RESULT_LIMIT_BYTES {
            clear_bodies(&mut items);
            reasons.push(IncompleteReason::OutputLimit);
        }
        while !items.is_empty()
            && serde_json::to_vec(&items).map_or(usize::MAX, |bytes| bytes.len()) > RESULT_LIMIT_BYTES
        {
            items.pop();
        }
        if items.is_empty() && page.offset < total {
            return failed_query(
                page.index,
                SymbolError::new(SymbolErrorCode::ResultTooLarge, "symbol result cannot fit the output limit"),
                page.evidence_id,
                page.context,
            );
        }
        let next_offset = page.offset + items.len();
        let next_cursor = if next_offset < total {
            match self.cursors.insert(page.kind, page.query_hash, page.context, &all, next_offset) {
                Ok(cursor) => Some(cursor),
                Err(error) => return failed_query(page.index, error, page.evidence_id, page.context),
            }
        } else {
            None
        };
        success_query(items, total, next_cursor, reasons, page)
    }

    fn reference_page(
        &mut self,
        all: Vec<ReferenceLocation>,
        page: PageSpec<'_>,
    ) -> ReadQueryResult<ReferenceLocation> {
        let total = all.len();
        let mut items = all.iter().skip(page.offset).take(page.limit).cloned().collect::<Vec<_>>();
        let mut reasons = Vec::new();
        if page.offset + items.len() < total {
            reasons.push(IncompleteReason::ResultLimit);
        }
        if serde_json::to_vec(&items).map_or(usize::MAX, |bytes| bytes.len()) > RESULT_LIMIT_BYTES {
            for item in &mut items {
                item.context.clear();
            }
            reasons.push(IncompleteReason::OutputLimit);
        }
        while !items.is_empty()
            && serde_json::to_vec(&items).map_or(usize::MAX, |bytes| bytes.len()) > RESULT_LIMIT_BYTES
        {
            items.pop();
        }
        let next_offset = page.offset + items.len();
        let next_cursor = if next_offset < total {
            match self.cursors.insert(page.kind, page.query_hash, page.context, &all, next_offset) {
                Ok(cursor) => Some(cursor),
                Err(error) => return failed_query(page.index, error, page.evidence_id, page.context),
            }
        } else {
            None
        };
        success_query(items, total, next_cursor, reasons, page)
    }

    fn evidence_id(&mut self, operation: &str) -> String {
        self.evidence_sequence += 1;
        format!("evidence_{operation}_{}", self.evidence_sequence)
    }

    fn failed_batch<T>(&mut self, context: &SemanticContext, count: usize, error: SymbolError) -> BatchResult<T> {
        let results = (0..count.max(1))
            .map(|index| failed_query(index, error.clone(), self.evidence_id("invalid"), context))
            .collect();
        BatchResult { status: BatchStatus::Failed, results }
    }
}

fn normalize_context(context: &SemanticContext) -> NormalizeContext<'_> {
    NormalizeContext {
        project_id: &context.project.project_id,
        language: context.language,
        server_component: &context.server.component_id,
        server_version: &context.server.version,
        generation: context.generation,
        epoch: context.epoch,
        position_encoding: context.position_encoding,
    }
}

fn batch<T>(results: Vec<ReadQueryResult<T>>) -> BatchResult<T> {
    let successes = results.iter().filter(|result| result.error.is_none()).count();
    let status = if successes == results.len() {
        BatchStatus::Success
    } else if successes == 0 {
        BatchStatus::Failed
    } else {
        BatchStatus::Partial
    };
    BatchResult { status, results }
}

fn success_query<T>(
    items: Vec<T>,
    total_count: usize,
    next_cursor: Option<String>,
    incomplete_reasons: Vec<IncompleteReason>,
    page: PageSpec<'_>,
) -> ReadQueryResult<T> {
    ReadQueryResult {
        query_index: page.index,
        items,
        error: None,
        evidence_id: page.evidence_id,
        server: page.context.server.clone(),
        cache: page.cache,
        completeness: Completeness {
            complete: incomplete_reasons.is_empty(),
            incomplete_reasons,
        },
        total_count,
        next_cursor,
    }
}

fn failed_query<T>(
    query_index: usize,
    error: SymbolError,
    evidence_id: String,
    context: &SemanticContext,
) -> ReadQueryResult<T> {
    ReadQueryResult {
        query_index,
        items: Vec::new(),
        error: Some(error),
        evidence_id,
        server: context.server.clone(),
        cache: CacheMetadata { state: CacheState::Disabled, source_evidence_id: None },
        completeness: Completeness { complete: false, incomplete_reasons: Vec::new() },
        total_count: 0,
        next_cursor: None,
    }
}

fn flatten_symbols(symbols: &[NormalizedSymbol], output: &mut Vec<NormalizedSymbol>) {
    for symbol in symbols {
        output.push(symbol.clone());
        flatten_symbols(&symbol.children, output);
    }
}

fn trim_depth(symbols: &mut [NormalizedSymbol], depth: u32) {
    for symbol in symbols {
        if depth == 0 {
            symbol.children.clear();
        } else {
            trim_depth(&mut symbol.children, depth - 1);
        }
    }
}

fn filter_symbol_tree(symbols: &mut Vec<NormalizedSymbol>, kinds: &[SymbolKind]) {
    for symbol in symbols.iter_mut() {
        filter_symbol_tree(&mut symbol.children, kinds);
    }
    symbols.retain(|symbol| kinds.contains(&symbol.kind) || !symbol.children.is_empty());
}

fn clear_bodies(symbols: &mut [NormalizedSymbol]) {
    for symbol in symbols {
        symbol.body = None;
        clear_bodies(&mut symbol.children);
    }
}

fn symbol_body_at_limit(symbol: &NormalizedSymbol) -> bool {
    symbol.body.as_ref().is_some_and(|body| body.len() == BODY_LIMIT_BYTES)
        || symbol.children.iter().any(symbol_body_at_limit)
}

pub(crate) fn validate_relative(path: &Path) -> Result<(), SymbolError> {
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(SymbolError::new(SymbolErrorCode::PathOutsideProject, "path must be project-relative"));
    }
    Ok(())
}

fn overview_hash(query: &OverviewQuery) -> String {
    let mut query = query.clone();
    query.cursor = None;
    query_hash(&query)
}

fn find_hash(query: &FindSymbolQuery) -> String {
    let mut query = query.clone();
    query.cursor = None;
    query_hash(&query)
}

fn references_hash(query: &FindReferencesQuery) -> String {
    let mut query = query.clone();
    query.cursor = None;
    query_hash(&query)
}

fn query_hash(query: &impl Serialize) -> String {
    crate::sha256_hex(&serde_json::to_vec(query).unwrap_or_default())
}

fn operation_key(kind: &str, query_hash: &str, context: &SemanticContext) -> String {
    crate::sha256_hex(
        format!(
            "operation\0{kind}\0{query_hash}\0{}\0{:?}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
            context.project.project_id,
            context.language,
            context.generation,
            context.epoch,
            context.adapter_version,
            context.catalog_version,
            context.policy_fingerprint,
            context.settings_fingerprint,
            context.server.version,
            context.server.entrypoint_sha256
        )
        .as_bytes(),
    )
}

fn document_key(path: &Path, identity: &flint_core::FileIdentity, context: &SemanticContext) -> String {
    let identity = serde_json::to_vec(identity).unwrap_or_default();
    crate::sha256_hex(
        [
            b"document\0".as_slice(),
            context.project.project_id.as_bytes(),
            format!("\0{:?}\0{}\0{}\0", context.language, context.generation, context.adapter_version).as_bytes(),
            context.server.entrypoint_sha256.as_bytes(),
            b"\0",
            context.settings_fingerprint.as_bytes(),
            b"\0",
            path.to_string_lossy().as_bytes(),
            b"\0",
            &identity,
        ]
        .concat()
        .as_slice(),
    )
}

fn serialized_size(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

fn cache_entry_size(key: &str, evidence_id: &str, value: &impl Serialize) -> usize {
    key.len()
        .saturating_add(evidence_id.len())
        .saturating_add(serialized_size(value))
        .saturating_add(std::mem::size_of::<usize>() * 3)
}

fn slice_source_range(text: &str, range: SourceRange, limit: usize) -> String {
    let start = source_offset(text, range.start).unwrap_or(0);
    let end = source_offset(text, range.end).unwrap_or(start).max(start);
    let slice = &text[start.min(text.len())..end.min(text.len())];
    if slice.len() <= limit {
        return slice.to_string();
    }
    let mut end = limit;
    while !slice.is_char_boundary(end) {
        end -= 1;
    }
    slice[..end].to_string()
}

fn source_offset(text: &str, position: SourcePosition) -> Option<usize> {
    if position.line == 0 || position.column == 0 {
        return None;
    }
    let mut base = 0usize;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index + 1 == position.line as usize {
            let line = line.strip_suffix('\n').unwrap_or(line).strip_suffix('\r').unwrap_or(line.strip_suffix('\n').unwrap_or(line));
            let byte = line.char_indices().nth((position.column - 1) as usize).map_or(line.len(), |(offset, _)| offset);
            return Some(base + byte);
        }
        base += line.len();
    }
    None
}

fn context_lines(text: &str, line: u32, count: u32) -> Vec<String> {
    let lines = text.lines().collect::<Vec<_>>();
    if lines.is_empty() {
        return Vec::new();
    }
    let center = line.saturating_sub(1) as usize;
    let start = center.saturating_sub(count as usize);
    let end = (center + count as usize + 1).min(lines.len());
    lines[start..end].iter().map(|line| (*line).to_string()).collect()
}

pub(crate) fn uri_path(root: &Path, uri: &str) -> Result<(PathBuf, bool), SymbolError> {
    let raw = uri
        .strip_prefix("file:///")
        .or_else(|| uri.strip_prefix("file://"))
        .ok_or_else(|| SymbolError::new(SymbolErrorCode::ProtocolViolation, "server returned a non-file URI"))?;
    let decoded = percent_decode(raw)?;
    let absolute = if cfg!(windows) || decoded.get(1..3) == Some(":/") {
        PathBuf::from(decoded.replace('/', "\\"))
    } else {
        PathBuf::from(format!("/{decoded}"))
    };
    let root_text = normalized_path_key(root);
    let path_text = normalized_path_key(&absolute);
    if path_text == root_text || path_text.starts_with(&(root_text.clone() + "/")) {
        let relative = PathBuf::from(path_text[root_text.len()..].trim_start_matches('/'));
        validate_relative(&relative)?;
        Ok((relative, false))
    } else {
        Ok((absolute, true))
    }
}

fn normalized_path_key(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    let path = path
        .strip_prefix("//?/UNC/")
        .map(|path| format!("//{path}"))
        .unwrap_or_else(|| path.strip_prefix("//?/").unwrap_or(&path).to_string());
    path.trim_end_matches('/').to_ascii_lowercase()
}

fn percent_decode(value: &str) -> Result<String, SymbolError> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(SymbolError::new(SymbolErrorCode::ProtocolViolation, "invalid URI escape"));
            }
            let pair = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            decoded.push(u8::from_str_radix(pair, 16).map_err(|_| {
                SymbolError::new(SymbolErrorCode::ProtocolViolation, "invalid URI escape")
            })?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| SymbolError::new(SymbolErrorCode::ProtocolViolation, "file URI path is not UTF-8"))
}
