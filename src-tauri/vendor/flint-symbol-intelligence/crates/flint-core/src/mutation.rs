//! Versioned workspace mutation records shared by commands and symbols.

use crate::project::{CanonicalProjectIdentity, FileIdentity};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationKind {
    Created,
    Modified,
    Removed,
    Renamed,
    CoverageLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationSourceClass {
    Command,
    SemanticRename,
    Watcher,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationPath {
    pub path: PathBuf,
    pub kind: MutationKind,
    pub before: Option<FileIdentity>,
    pub after: Option<FileIdentity>,
    pub renamed_from: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMutationEventV2 {
    pub schema_version: u32,
    pub project: CanonicalProjectIdentity,
    pub epoch: u64,
    pub operation_id: String,
    pub source_class: MutationSourceClass,
    pub paths: Vec<MutationPath>,
    pub transaction_id: Option<String>,
    pub complete: bool,
}
