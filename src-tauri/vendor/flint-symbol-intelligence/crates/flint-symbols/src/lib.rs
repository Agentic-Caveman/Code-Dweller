//! Host-neutral semantic symbol intelligence for Flint.

pub mod catalog;
pub mod cache;
pub mod adapters;
pub mod client;
pub mod config;
pub mod detection;
pub mod document;
pub mod evidence;
pub mod error;
pub mod framing;
pub mod host;
pub mod install;
pub mod limits;
pub mod manifest;
mod normalize;
pub mod session;
pub mod selection;
pub mod tools;
pub mod rename;
pub mod project;
pub mod mutation;
pub mod watcher;
mod name_path;
mod types;

pub use catalog::{
    parse_catalog, ArtifactSource, Catalog, CatalogRecord, ALLOWLISTED_COMPONENTS, CATALOG_SCHEMA_VERSION, CatalogLanguage,
};
pub use client::{ClientHooks, LspClient, OperationKind, SymbolCancellation};
pub use config::{
    parse_settings, EffectiveSymbols, LanguageSelection, SymbolSettingsRequest,
    SETTINGS_SCHEMA_VERSION,
};
pub use detection::{detect, CoverageReason, DetectedLanguage, DetectionResult};
pub use document::{
    decode_document, encode_document, lsp_to_source_position, source_position_to_byte_offset,
    source_to_lsp_position, DecodedDocument, PositionEncoding, VersionedFile,
};
pub use evidence::{SymbolOperationEvidence, SymbolRuntimeEvent};
pub use error::{SymbolError, SymbolErrorCode, SymbolSteer, SymbolSteerKind};
pub use install::{
    decode_base64, verify_component, verify_installed_against_marker, verify_unpacked_file,
    ComponentArtifactProvider, InstalledMarker, MARKER_SCHEMA_VERSION,
};
pub use manifest::{
    is_windows_device_name, parse_manifest, sha256_hex, validate_against_catalog,
    ArchiveFormat, ComponentManifest, EmbeddedFile, FileEntry, MANIFEST_SCHEMA_VERSION,
};
pub use host::{
    SymbolApprovalControl, SymbolApprovalRequester, SymbolCapabilityResolver, SymbolClock,
    SpawnedSymbolProcess, SymbolEventSink, SymbolEvidenceSink, SymbolInstaller,
    SymbolProcessControl, SymbolProcessSpec, SymbolProcessSupervisor,
    SymbolWorkspaceMutationSource, SymbolWorkspaceMutator, SymbolWorkspaceReader,
    SymbolWorkspaceTreeReader,
};
pub use name_path::{disambiguate_overloads, NameMatchMode, NamePath, OverloadCandidate};
pub use session::{
    ExpectedNotification, LanguageSession, LanguageSessionConfig, LanguageSessionState, RestartBudget,
    ServerCapability, SessionServices, SessionStateMachine, SessionTimeouts,
};
pub use tools::{
    BatchResult, BatchStatus, ReadQueryResult, ReferenceLocation, SemanticContext,
    SemanticCacheStats, SemanticDocumentResponse, ServerIdentity, SymbolSemanticBackend,
    SymbolToolEngine,
};
pub use rename::{
    AtomicFileMutation, CommittedFileIdentity, NormalizedTextEdit, PlannedFileChange,
    SymbolApprovalRequest, SymbolMutationCommit, SymbolMutationTransaction, WorkspaceEditPlan,
};
pub use types::{
    CacheMetadata, CacheState, Completeness, FindReferencesQuery, FindReferencesRequest,
    FindSymbolQuery, FindSymbolRequest, IncompleteReason, LanguageKey, MatchMode, NormalizedSymbol,
    OverviewQuery, OverviewRequest, RenameSymbolRequest, SourcePosition, SourceRange, SymbolKind,
    SymbolTarget,
};
