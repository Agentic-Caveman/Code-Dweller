//! Stable public schemas for symbol intelligence requests, results, and errors.
//!
//! Shapes follow specification Sections 17, 18, 20, and 21. JSON uses camelCase;
//! codes and enums use snake_case.

use crate::error::{SymbolError, SymbolErrorCode};
use crate::limits::{
    validate_depth, validate_limit, MAX_CONTEXT_LINES, MAX_FIND_LIMIT,
    MAX_OVERVIEW_LIMIT, MAX_QUERIES_READ, MAX_QUERIES_REFERENCES, MAX_REFERENCES_LIMIT,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Stable public symbol kinds; unknown numeric LSP kinds map to [`SymbolKind::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    File,
    Module,
    Namespace,
    Package,
    Class,
    Method,
    Property,
    Field,
    Constructor,
    Enum,
    Interface,
    Function,
    Variable,
    Constant,
    String,
    Number,
    Boolean,
    Array,
    Object,
    Key,
    Null,
    EnumMember,
    Struct,
    Event,
    Operator,
    TypeParameter,
    Unknown,
}

/// Languages with a pinned v1 adapter contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LanguageKey {
    #[serde(rename = "rust")]
    Rust,
    #[serde(rename = "python")]
    Python,
    #[serde(rename = "typescript")]
    TypeScript,
    #[serde(rename = "go")]
    Go,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    Exact,
    Substring,
}

/// One-based Unicode scalar position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SourcePosition {
    pub line: u32,
    pub column: u32,
}

impl SourcePosition {
    pub fn validate(&self) -> Result<(), SymbolError> {
        if self.line < 1 || self.column < 1 {
            return Err(SymbolError::new(
                SymbolErrorCode::PositionInvalid,
                format!(
                    "positions are one-based; got line {}, column {}",
                    self.line, self.column
                ),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SourceRange {
    pub start: SourcePosition,
    pub end: SourcePosition,
}

impl SourceRange {
    pub fn validate(&self) -> Result<(), SymbolError> {
        self.start.validate()?;
        self.end.validate()?;
        if self.end < self.start {
            return Err(SymbolError::new(
                SymbolErrorCode::PositionInvalid,
                "range end precedes start",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedSymbol {
    pub symbol_id: String,
    pub name: String,
    pub name_path: String,
    pub kind: SymbolKind,
    pub language: LanguageKey,
    pub path: PathBuf,
    pub range: SourceRange,
    pub selection_range: SourceRange,
    pub container_name: Option<String>,
    pub children: Vec<NormalizedSymbol>,
    pub body: Option<String>,
    pub external: bool,
}

/// The v1 completeness reason enum from specification Section 18.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncompleteReason {
    ServerReportedIncomplete,
    ResultLimit,
    OutputLimit,
    ScanLimit,
    ExternalLocationsFiltered,
    ProjectToolchainMissing,
    BuildConfigurationSpecific,
    MacroExpansionUnavailable,
    BodyTruncated,
    ServerCapabilityMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Completeness {
    pub complete: bool,
    pub incomplete_reasons: Vec<IncompleteReason>,
}

impl Completeness {
    pub fn complete() -> Self {
        Self {
            complete: true,
            incomplete_reasons: Vec::new(),
        }
    }
}

/// A rename/read target: an opaque address, a uniquely resolving path plus name
/// path, or an exact one-based position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SymbolTarget {
    Position {
        path: PathBuf,
        line: u32,
        column: u32,
    },
    NamePath {
        path: PathBuf,
        #[serde(rename = "namePath")]
        name_path: String,
    },
    SymbolId {
        #[serde(rename = "symbolId")]
        symbol_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverviewQuery {
    pub path: PathBuf,
    pub depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<SymbolKind>>,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl OverviewQuery {
    pub fn validate(&self) -> Result<(), SymbolError> {
        validate_depth(self.depth)?;
        validate_limit(self.limit, MAX_OVERVIEW_LIMIT)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverviewRequest {
    pub queries: Vec<OverviewQuery>,
}

impl OverviewRequest {
    pub fn validate(&self) -> Result<(), SymbolError> {
        require_queries(&self.queries, MAX_QUERIES_READ)?;
        for query in &self.queries {
            query.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindSymbolQuery {
    pub name_path: String,
    pub path: Option<PathBuf>,
    pub match_mode: MatchMode,
    pub depth: u32,
    pub include_body: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<SymbolKind>>,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl FindSymbolQuery {
    pub fn validate(&self) -> Result<(), SymbolError> {
        if self.name_path.is_empty() {
            return Err(SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                "namePath must not be empty",
            ));
        }
        validate_depth(self.depth)?;
        validate_limit(self.limit, MAX_FIND_LIMIT)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindSymbolRequest {
    pub queries: Vec<FindSymbolQuery>,
}

impl FindSymbolRequest {
    pub fn validate(&self) -> Result<(), SymbolError> {
        require_queries(&self.queries, MAX_QUERIES_READ)?;
        for query in &self.queries {
            query.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindReferencesQuery {
    pub target: SymbolTarget,
    pub include_declaration: bool,
    pub scope_path: Option<PathBuf>,
    pub context_lines: u32,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl FindReferencesQuery {
    pub fn validate(&self) -> Result<(), SymbolError> {
        if self.context_lines > MAX_CONTEXT_LINES {
            return Err(SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                format!("contextLines must not exceed {MAX_CONTEXT_LINES}"),
            ));
        }
        validate_limit(self.limit, MAX_REFERENCES_LIMIT)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindReferencesRequest {
    pub queries: Vec<FindReferencesQuery>,
}

impl FindReferencesRequest {
    pub fn validate(&self) -> Result<(), SymbolError> {
        require_queries(&self.queries, MAX_QUERIES_REFERENCES)?;
        for query in &self.queries {
            query.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameSymbolRequest {
    pub target: SymbolTarget,
    pub new_name: String,
    pub preview_only: bool,
}

impl RenameSymbolRequest {
    pub fn validate(&self) -> Result<(), SymbolError> {
        if self.new_name.is_empty() || self.new_name.chars().count() > 512 {
            return Err(SymbolError::new(
                SymbolErrorCode::RenameNotValid,
                "newName must contain between 1 and 512 Unicode scalar values",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheState {
    Hit,
    Miss,
    Stale,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheMetadata {
    pub state: CacheState,
    pub source_evidence_id: Option<String>,
}

fn require_queries<T>(queries: &[T], max: usize) -> Result<(), SymbolError> {
    if queries.is_empty() || queries.len() > max {
        return Err(SymbolError::new(
            SymbolErrorCode::RequestInvalid,
            format!("queries must contain between 1 and {max} entries"),
        ));
    }
    Ok(())
}
