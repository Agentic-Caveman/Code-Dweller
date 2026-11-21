//! Typed session events and terminal operation evidence.

use crate::{LanguageKey, LanguageSessionState, SymbolErrorCode};
use flint_core::CanonicalProjectIdentity;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolRuntimeEvent {
    pub schema_version: u32,
    pub project: CanonicalProjectIdentity,
    pub language: LanguageKey,
    pub generation: u64,
    pub sequence: u64,
    pub previous_state: LanguageSessionState,
    pub state: LanguageSessionState,
    pub reason: String,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolOperationEvidence {
    pub schema_version: u32,
    pub evidence_id: String,
    pub operation_id: String,
    pub project: CanonicalProjectIdentity,
    pub mutation_epoch: u64,
    pub language: LanguageKey,
    pub generation: u64,
    pub lsp_methods: Vec<String>,
    pub cache_source_evidence_id: Option<String>,
    pub cache_key_sha256: Option<String>,
    pub no_new_lsp_request: bool,
    pub outcome: String,
    pub error_code: Option<SymbolErrorCode>,
    pub gaps: Vec<String>,
}
