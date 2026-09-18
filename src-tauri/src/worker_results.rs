use crate::path_safety;
use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

const WORKER_RESULTS_DIR: &str = "worker-results";
const PENDING_DIR: &str = "pending";
const META_FILE: &str = "pending-artifacts.json";
const META_VERSION: u32 = 1;
const REFERENCE_PREFIX: &str = "pending-artifact-";
const RESULTS_DIR: &str = "results";
const RESULT_FILE: &str = "result.json";
const RETAINED_DIR: &str = "retained";
const DISPOSITION_FILE: &str = "disposition.json";
const MEDIATED_WRITES_DIR: &str = "mediated-writes";
const MEDIATED_WRITE_SCHEMA_VERSION: u32 = 1;
pub(crate) const WORKER_RESULT_SCHEMA_VERSION: u32 = 1;
pub(crate) const WORKER_RESULT_DISPOSITION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug)]
pub(crate) enum PendingArtifactError {
    InvalidRunId(String),
    InvalidLogicalPath(String),
    EscapesPendingRoot(PathBuf),
    ReparsePoint(PathBuf),
    InvalidMetadata(String),
    Io(io::Error),
}

impl fmt::Display for PendingArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRunId(run_id) => write!(f, "invalid pending-artifact run id: {run_id:?}"),
            Self::InvalidLogicalPath(path) => {
                write!(f, "invalid cave-relative artifact path: {path:?}")
            }
            Self::EscapesPendingRoot(path) => write!(
                f,
                "pending artifact path escapes the backend-owned pending root: {}",
                path.display()
            ),
            Self::ReparsePoint(path) => write!(
                f,
                "pending artifact path crosses a symlink or reparse point: {}",
                path.display()
            ),
            Self::InvalidMetadata(reason) => {
                write!(f, "invalid pending-artifact metadata: {reason}")
            }
            Self::Io(error) => write!(f, "pending-artifact storage I/O failed: {error}"),
        }
    }
}

impl std::error::Error for PendingArtifactError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for PendingArtifactError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub(crate) type PendingArtifactResult<T> = Result<T, PendingArtifactError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PendingArtifactMeta {
    version: u32,
    run_id: String,
    reference: String,
}

/// Backend-owned pending storage for one delegated run.
///
/// The physical root always lives under app data. Callers supply only the
/// trusted run identity and logical paths relative to the eventual `the_cave`
/// destination; no renderer/model-provided filesystem root participates in
/// storage resolution.
#[derive(Debug, Clone)]
pub(crate) struct PendingArtifactStore {
    reference: String,
    pending_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingArtifactPath {
    logical_cave_relative: PathBuf,
    pending_path: PathBuf,
}

impl PendingArtifactPath {
    #[cfg(test)]
    pub(crate) fn logical_cave_relative(&self) -> &Path {
        &self.logical_cave_relative
    }

    pub(crate) fn pending_path(&self) -> &Path {
        &self.pending_path
    }
}

impl PendingArtifactStore {
    /// Create the private pending store for `run_id`. Repeated creation is
    /// idempotent and reopens the same backend-owned stable reference.
    pub(crate) fn create(paths: &CodeDwellerPaths, run_id: &str) -> PendingArtifactResult<Self> {
        validate_run_id(run_id)?;

        let results_root = paths.data_root.join(WORKER_RESULTS_DIR);
        let run_root = results_root.join(run_id);
        let pending_root = run_root.join(PENDING_DIR);
        let meta_path = run_root.join(META_FILE);

        ensure_storage_directory(&paths.data_root, &results_root)?;
        ensure_storage_directory(&results_root, &run_root)?;
        ensure_storage_directory(&run_root, &pending_root)?;
        ensure_storage_tree_is_not_reparse(
            &paths.data_root,
            &results_root,
            &run_root,
            &pending_root,
        )?;
        ensure_not_reparse_if_exists(&meta_path)?;

        if meta_path.exists() {
            return Self::open(paths, run_id);
        }

        let meta = PendingArtifactMeta {
            version: META_VERSION,
            run_id: run_id.to_string(),
            reference: format!("{REFERENCE_PREFIX}{}", Uuid::new_v4()),
        };
        let encoded = serde_json::to_vec_pretty(&meta).map_err(|error| {
            PendingArtifactError::InvalidMetadata(format!("could not encode metadata: {error}"))
        })?;

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&meta_path)
        {
            Ok(mut file) => {
                file.write_all(&encoded)?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Self::open(paths, run_id);
            }
            Err(error) => return Err(error.into()),
        }

        Self::from_meta(paths, meta)
    }

    /// Open an existing pending store using the trusted run identity.
    pub(crate) fn open(paths: &CodeDwellerPaths, run_id: &str) -> PendingArtifactResult<Self> {
        validate_run_id(run_id)?;
        let results_root = paths.data_root.join(WORKER_RESULTS_DIR);
        let run_root = results_root.join(run_id);
        let pending_root = run_root.join(PENDING_DIR);
        let meta_path = run_root.join(META_FILE);

        ensure_storage_tree_is_not_reparse(
            &paths.data_root,
            &results_root,
            &run_root,
            &pending_root,
        )?;
        ensure_not_reparse_if_exists(&meta_path)?;
        let bytes = fs::read(&meta_path)?;
        let meta: PendingArtifactMeta = serde_json::from_slice(&bytes).map_err(|error| {
            PendingArtifactError::InvalidMetadata(format!("could not decode metadata: {error}"))
        })?;
        if meta.run_id != run_id {
            return Err(PendingArtifactError::InvalidMetadata(format!(
                "metadata run id {:?} does not match requested run {run_id:?}",
                meta.run_id
            )));
        }
        Self::from_meta(paths, meta)
    }

    /// Opaque backend-owned reference suitable for later persistence in a run
    /// capability lease. It is not a filesystem path and cannot redirect the
    /// store to another root.
    pub(crate) fn reference(&self) -> &str {
        &self.reference
    }

    pub(crate) fn pending_root(&self) -> &Path {
        &self.pending_root
    }

    /// Freeze candidates for every regular file currently staged in this
    /// run's private artifact store. Physical source paths remain private;
    /// publication copies their bytes into the immutable result revision.
    pub(crate) fn retained_inputs(&self) -> PendingArtifactResult<Vec<WorkerResultRetainedInput>> {
        fn collect(
            root: &Path,
            current: &Path,
            retained: &mut Vec<WorkerResultRetainedInput>,
        ) -> PendingArtifactResult<()> {
            for entry in fs::read_dir(current)? {
                let entry = entry?;
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.file_type().is_symlink() || metadata_is_reparse(&metadata) {
                    return Err(PendingArtifactError::ReparsePoint(path));
                }
                if metadata.is_dir() {
                    collect(root, &path, retained)?;
                    continue;
                }
                if !metadata.is_file() {
                    return Err(PendingArtifactError::InvalidLogicalPath(
                        path.to_string_lossy().to_string(),
                    ));
                }
                let relative = path.strip_prefix(root).map_err(|_| {
                    PendingArtifactError::EscapesPendingRoot(path.clone())
                })?;
                let logical = relative.to_string_lossy().replace('\\', "/");
                validate_logical_path(Path::new(&logical))?;
                retained.push(WorkerResultRetainedInput {
                    logical_destination: logical,
                    source_path: path,
                    provenance: WorkerResultRetainedProvenance::ManagedArtifact,
                    conflict_policy: WorkerResultConflictPolicy::RefuseOverwrite,
                });
            }
            Ok(())
        }

        ensure_existing_path_components_are_not_reparse(&self.pending_root, &self.pending_root)?;
        let mut retained = Vec::new();
        collect(&self.pending_root, &self.pending_root, &mut retained)?;
        retained.sort_by(|left, right| left.logical_destination.cmp(&right.logical_destination));
        Ok(retained)
    }

    /// Resolve a logical destination relative to `the_cave` into this run's
    /// private pending storage. The logical destination is retained separately
    /// from the physical app-data path for later P6.6 result publication.
    pub(crate) fn resolve_cave_relative(
        &self,
        logical_cave_relative: impl AsRef<Path>,
    ) -> PendingArtifactResult<PendingArtifactPath> {
        let logical_cave_relative = validate_logical_path(logical_cave_relative.as_ref())?;
        let pending_path = self.pending_root.join(&logical_cave_relative);

        ensure_existing_path_components_are_not_reparse(&self.pending_root, &pending_path)?;
        if !path_safety::contains(&self.pending_root, &pending_path) {
            return Err(PendingArtifactError::EscapesPendingRoot(pending_path));
        }

        Ok(PendingArtifactPath {
            logical_cave_relative,
            pending_path,
        })
    }

    fn from_meta(
        paths: &CodeDwellerPaths,
        meta: PendingArtifactMeta,
    ) -> PendingArtifactResult<Self> {
        if meta.version != META_VERSION {
            return Err(PendingArtifactError::InvalidMetadata(format!(
                "unsupported metadata version {}",
                meta.version
            )));
        }
        validate_run_id(&meta.run_id)?;
        validate_reference(&meta.reference)?;

        let results_root = paths.data_root.join(WORKER_RESULTS_DIR);
        let run_root = results_root.join(&meta.run_id);
        let pending_root = run_root.join(PENDING_DIR);
        ensure_storage_tree_is_not_reparse(
            &paths.data_root,
            &results_root,
            &run_root,
            &pending_root,
        )?;

        if !pending_root.is_dir() {
            return Err(PendingArtifactError::InvalidMetadata(format!(
                "pending root does not exist for run {:?}",
                meta.run_id
            )));
        }

        Ok(Self {
            reference: meta.reference,
            pending_root,
        })
    }
}


/// Backend-owned pending artifact storage for one run, when it exists. Resource
/// accounting intentionally stops at the mutable pending directory: immutable
/// published Worker Result revisions belong to later retention/disposition
/// policy, not the live F3 execution budget.
pub(crate) fn pending_artifact_root_for_resource_accounting(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Result<Option<PathBuf>, String> {
    validate_run_id(run_id).map_err(|error| format!("invalid run id for artifact accounting: {error}"))?;
    let pending = paths
        .data_root
        .join(WORKER_RESULTS_DIR)
        .join(run_id)
        .join(PENDING_DIR);
    let metadata = match fs::symlink_metadata(&pending) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("inspect pending artifact storage {}: {error}", pending.display())),
    };
    if metadata_is_reparse(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "pending artifact storage {} is not a real directory",
            pending.display()
        ));
    }
    Ok(Some(pending))
}

pub(crate) fn pending_artifact_roots_for_resource_accounting(
    paths: &CodeDwellerPaths,
) -> Result<Vec<PathBuf>, String> {
    let root = paths.data_root.join(WORKER_RESULTS_DIR);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("read pending artifact accounting root {}: {error}", root.display())),
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("read pending artifact accounting entry: {error}"))?;
        let metadata = fs::symlink_metadata(entry.path())
            .map_err(|error| format!("inspect pending artifact run root {}: {error}", entry.path().display()))?;
        if metadata_is_reparse(&metadata) || !metadata.is_dir() {
            continue;
        }
        let Some(run_id) = entry.file_name().to_str().map(str::to_string) else {
            return Err("pending artifact accounting found a non-Unicode run directory".to_string());
        };
        if let Some(pending) = pending_artifact_root_for_resource_accounting(paths, &run_id)? {
            roots.push(pending);
        }
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

#[derive(Debug)]
pub(crate) enum WorkerResultError {
    InvalidRunId(String),
    InvalidRevision(u32),
    InvalidRecord(String),
    UnsupportedSchema { record: &'static str, version: u32 },
    ResultNotFound { run_id: String, revision: u32 },
    RevisionOutOfSequence { expected: u32, actual: u32 },
    ResultAlreadyPublished { run_id: String, revision: u32 },
    DispositionConflict { expected: u32, actual: u32 },
    InvalidRetainedSource(PathBuf),
    ReparsePoint(PathBuf),
    EscapesResultRoot(PathBuf),
    Io(io::Error),
}

impl fmt::Display for WorkerResultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRunId(run_id) => write!(f, "invalid worker-result run id: {run_id:?}"),
            Self::InvalidRevision(revision) => {
                write!(f, "invalid worker-result revision: {revision}")
            }
            Self::InvalidRecord(reason) => write!(f, "invalid worker-result record: {reason}"),
            Self::UnsupportedSchema { record, version } => {
                write!(f, "unsupported {record} schema version {version}")
            }
            Self::ResultNotFound { run_id, revision } => {
                write!(f, "worker result {run_id:?} revision {revision} is not published")
            }
            Self::RevisionOutOfSequence { expected, actual } => write!(
                f,
                "worker-result revision must be published monotonically: expected {expected}, got {actual}"
            ),
            Self::ResultAlreadyPublished { run_id, revision } => write!(
                f,
                "worker result {run_id:?} revision {revision} is already published and immutable"
            ),
            Self::DispositionConflict { expected, actual } => write!(
                f,
                "worker-result disposition changed concurrently: expected revision {expected}, found {actual}"
            ),
            Self::InvalidRetainedSource(path) => write!(
                f,
                "worker-result retained source is not a regular file: {}",
                path.display()
            ),
            Self::ReparsePoint(path) => write!(
                f,
                "worker-result storage path crosses a symlink or reparse point: {}",
                path.display()
            ),
            Self::EscapesResultRoot(path) => write!(
                f,
                "worker-result storage path escapes the backend-owned result root: {}",
                path.display()
            ),
            Self::Io(error) => write!(f, "worker-result storage I/O failed: {error}"),
        }
    }
}

impl std::error::Error for WorkerResultError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for WorkerResultError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub(crate) type WorkerResultStorageResult<T> = Result<T, WorkerResultError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkerResultTargetIdentity {
    pub(crate) effective_workspace_root: String,
    pub(crate) repository_root: Option<String>,
    pub(crate) selected_relative_scope: Option<String>,
    pub(crate) project_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkerGitSourceDelta {
    pub(crate) baseline_commit_oid: String,
    pub(crate) baseline_tree_oid: String,
    pub(crate) candidate_commit_oid: String,
    pub(crate) candidate_tree_oid: String,
    pub(crate) candidate_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerResultRetainedProvenance {
    ManagedArtifact,
    MediatedWrite,
    ObservedFilesystem,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MediatedWriteFileProvenance {
    pub(crate) logical_destination: String,
    pub(crate) actual_private_path: String,
    pub(crate) before: Option<crate::tool_loop::FileBaseIdentity>,
    pub(crate) after: crate::tool_loop::FileBaseIdentity,
    pub(crate) classification: WorkerResultRetainedProvenance,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MediatedWriteProvenanceRecord {
    pub(crate) schema_version: u32,
    pub(crate) run_id: String,
    pub(crate) tool_name: String,
    pub(crate) tool_call_id: String,
    pub(crate) transaction_id: String,
    pub(crate) operation: String,
    pub(crate) files: Vec<MediatedWriteFileProvenance>,
    pub(crate) recorded_at: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerResultConflictPolicy {
    RefuseOverwrite,
    RequireMatchingDestination,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerResultFalloutDisposition {
    None,
    Resolved,
    Unresolved,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkerResultRetainedEntry {
    pub(crate) logical_destination: String,
    pub(crate) retained_reference: String,
    pub(crate) sha256: String,
    pub(crate) byte_length: u64,
    pub(crate) provenance: WorkerResultRetainedProvenance,
    pub(crate) conflict_policy: WorkerResultConflictPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkerResultRecord {
    pub(crate) schema_version: u32,
    pub(crate) run_id: String,
    pub(crate) revision: u32,
    pub(crate) capability_lease_revision: u32,
    pub(crate) target: WorkerResultTargetIdentity,
    pub(crate) git_source_delta: Option<WorkerGitSourceDelta>,
    pub(crate) retained_entries: Vec<WorkerResultRetainedEntry>,
    pub(crate) evidence_references: Vec<String>,
    pub(crate) fallout_disposition: WorkerResultFalloutDisposition,
    pub(crate) published_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerResultDraft {
    pub(crate) capability_lease_revision: u32,
    pub(crate) target: WorkerResultTargetIdentity,
    pub(crate) git_source_delta: Option<WorkerGitSourceDelta>,
    pub(crate) evidence_references: Vec<String>,
    pub(crate) fallout_disposition: WorkerResultFalloutDisposition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerResultRetainedInput {
    pub(crate) logical_destination: String,
    pub(crate) source_path: PathBuf,
    pub(crate) provenance: WorkerResultRetainedProvenance,
    pub(crate) conflict_policy: WorkerResultConflictPolicy,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerResultReviewDisposition {
    PendingReview,
    Accepted,
    Discarded,
    RetainedForRecovery,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerResultPortionDisposition {
    Pending,
    Accepted,
    Discarded,
    Materialized,
    NotApplicable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkerResultDispositionRecord {
    pub(crate) schema_version: u32,
    pub(crate) run_id: String,
    pub(crate) result_revision: u32,
    pub(crate) disposition_revision: u32,
    pub(crate) review: WorkerResultReviewDisposition,
    pub(crate) git: WorkerResultPortionDisposition,
    pub(crate) retained: WorkerResultPortionDisposition,
    pub(crate) fallout: WorkerResultFalloutDisposition,
    pub(crate) updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkerResultDispositionUpdate {
    pub(crate) review: WorkerResultReviewDisposition,
    pub(crate) git: WorkerResultPortionDisposition,
    pub(crate) retained: WorkerResultPortionDisposition,
    pub(crate) fallout: WorkerResultFalloutDisposition,
}

pub(crate) struct WorkerResultStore;

impl WorkerResultStore {
    pub(crate) fn append_mediated_write(
        paths: &CodeDwellerPaths,
        run_id: &str,
        tool_name: &str,
        tool_call_id: &str,
        operation: &str,
        workspace_root: &Path,
        evidence: &crate::tool_loop::CommittedWriteEvidence,
    ) -> WorkerResultStorageResult<MediatedWriteProvenanceRecord> {
        validate_worker_result_run_id(run_id)?;
        if tool_name.trim().is_empty() || tool_call_id.trim().is_empty() || operation.trim().is_empty() {
            return Err(WorkerResultError::InvalidRecord(
                "mediated-write tool, call, and operation identities must be non-empty".to_string(),
            ));
        }
        Uuid::parse_str(&evidence.transaction_id).map_err(|_| {
            WorkerResultError::InvalidRecord(format!(
                "invalid mediated-write transaction id {:?}",
                evidence.transaction_id
            ))
        })?;
        if !workspace_root.is_absolute() || evidence.files.is_empty() {
            return Err(WorkerResultError::InvalidRecord(format!(
                "mediated-write provenance requires an absolute workspace root and at least one file: {}",
                workspace_root.display()
            )));
        }

        let mut files = Vec::with_capacity(evidence.files.len());
        let mut logical_paths = HashSet::new();
        for file in &evidence.files {
            let relative = file.path.strip_prefix(workspace_root).map_err(|_| {
                WorkerResultError::InvalidRecord(format!(
                    "mediated-write target {} is outside delegated workspace {}",
                    file.path.display(),
                    workspace_root.display()
                ))
            })?;
            let logical_destination = relative.to_string_lossy().replace('\\', "/");
            validate_worker_result_logical_path(&logical_destination)?;
            if !logical_paths.insert(logical_destination.clone()) {
                return Err(WorkerResultError::InvalidRecord(format!(
                    "mediated-write transaction {} names the same logical destination more than once: {}",
                    evidence.transaction_id, logical_destination
                )));
            }
            let metadata = fs::symlink_metadata(&file.path)?;
            if metadata_is_reparse(&metadata) || !metadata.is_file() {
                return Err(WorkerResultError::InvalidRecord(format!(
                    "mediated-write target is not a safe regular file: {}",
                    file.path.display()
                )));
            }
            let (sha256, byte_length) = hash_regular_file(&file.path)?;
            if sha256 != file.after.sha256 || byte_length != file.after.byte_length {
                return Err(WorkerResultError::InvalidRecord(format!(
                    "mediated-write target changed before provenance was durable: {}",
                    file.path.display()
                )));
            }
            files.push(MediatedWriteFileProvenance {
                logical_destination,
                actual_private_path: file.path.to_string_lossy().to_string(),
                before: file.before.clone(),
                after: file.after.clone(),
                classification: WorkerResultRetainedProvenance::MediatedWrite,
            });
        }

        let record = MediatedWriteProvenanceRecord {
            schema_version: MEDIATED_WRITE_SCHEMA_VERSION,
            run_id: run_id.to_string(),
            tool_name: tool_name.to_string(),
            tool_call_id: tool_call_id.to_string(),
            transaction_id: evidence.transaction_id.clone(),
            operation: operation.to_string(),
            files,
            recorded_at: chrono::Utc::now().to_rfc3339(),
        };
        validate_mediated_write_record(&record, run_id)?;

        let root = ensure_mediated_write_root_for_write(paths, run_id)?;
        let record_path = root.join(format!("{}.json", record.transaction_id));
        if record_path.exists() {
            let existing = load_mediated_write_record(&root, &record_path, run_id)?;
            if mediated_write_records_same_transaction(&existing, &record) {
                return Ok(existing);
            }
            return Err(WorkerResultError::InvalidRecord(format!(
                "mediated-write transaction {} already has different durable provenance",
                record.transaction_id
            )));
        }

        let staging_path = root.join(format!(
            ".mediated-write-stage-{}-{}.json",
            record.transaction_id,
            Uuid::new_v4()
        ));
        write_new_json(&staging_path, &record, "mediated-write provenance")?;
        match fs::rename(&staging_path, &record_path) {
            Ok(()) => Ok(record),
            Err(error) => {
                let _ = fs::remove_file(&staging_path);
                if record_path.exists() {
                    let existing = load_mediated_write_record(&root, &record_path, run_id)?;
                    if mediated_write_records_same_transaction(&existing, &record) {
                        return Ok(existing);
                    }
                }
                Err(error.into())
            }
        }
    }

    /// Merge backend-managed pending artifacts with precisely-known file-tool
    /// outputs from an isolated worker. Only paths already named by durable
    /// mediated-write provenance are inspected; this is not a workspace crawl.
    /// A later takeover/user edit of one of those known files is retained as
    /// observed filesystem content rather than falsely attributed to the tool.
    pub(crate) fn retained_inputs_with_mediated_writes(
        paths: &CodeDwellerPaths,
        run_id: &str,
        workspace_root: Option<&Path>,
        managed_inputs: Vec<WorkerResultRetainedInput>,
    ) -> WorkerResultStorageResult<Vec<WorkerResultRetainedInput>> {
        validate_worker_result_run_id(run_id)?;
        let mut retained = BTreeMap::<String, WorkerResultRetainedInput>::new();
        for input in managed_inputs {
            validate_worker_result_logical_path(&input.logical_destination)?;
            if retained.insert(input.logical_destination.clone(), input).is_some() {
                return Err(WorkerResultError::InvalidRecord(
                    "duplicate managed retained logical destination".to_string(),
                ));
            }
        }

        let Some(workspace_root) = workspace_root else {
            return Ok(retained.into_values().collect());
        };
        if !workspace_root.is_absolute() {
            return Err(WorkerResultError::InvalidRecord(format!(
                "mediated-write workspace root is not absolute: {}",
                workspace_root.display()
            )));
        }

        let records = load_mediated_write_records(paths, run_id)?;
        let mut known_cave_paths = BTreeMap::<String, Vec<crate::tool_loop::FileBaseIdentity>>::new();
        for record in records {
            for file in record.files {
                let Some(logical_destination) = file.logical_destination.strip_prefix("the_cave/") else {
                    continue;
                };
                validate_worker_result_logical_path(logical_destination)?;
                let expected_private = workspace_root
                    .join("the_cave")
                    .join(logical_destination.replace('/', std::path::MAIN_SEPARATOR_STR));
                if PathBuf::from(&file.actual_private_path) != expected_private {
                    return Err(WorkerResultError::InvalidRecord(format!(
                        "mediated-write private path does not match its logical destination: {}",
                        file.actual_private_path
                    )));
                }
                known_cave_paths
                    .entry(logical_destination.to_string())
                    .or_default()
                    .push(file.after);
            }
        }

        for (logical_destination, mediated_identities) in known_cave_paths {
            // Managed artifact routing is the stronger, explicit destination
            // authority if both sources ever name the same cave path.
            if retained.contains_key(&logical_destination) {
                continue;
            }
            let source_path = workspace_root
                .join("the_cave")
                .join(logical_destination.replace('/', std::path::MAIN_SEPARATOR_STR));
            let metadata = match fs::symlink_metadata(&source_path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if metadata_is_reparse(&metadata) || !metadata.is_file() {
                return Err(WorkerResultError::InvalidRecord(format!(
                    "known mediated-write output is not a safe regular file: {}",
                    source_path.display()
                )));
            }
            let (sha256, byte_length) = hash_regular_file(&source_path)?;
            let provenance = if mediated_identities.iter().any(|identity| {
                identity.sha256 == sha256 && identity.byte_length == byte_length
            }) {
                WorkerResultRetainedProvenance::MediatedWrite
            } else {
                WorkerResultRetainedProvenance::ObservedFilesystem
            };
            retained.insert(
                logical_destination.clone(),
                WorkerResultRetainedInput {
                    logical_destination,
                    source_path,
                    provenance,
                    conflict_policy: WorkerResultConflictPolicy::RefuseOverwrite,
                },
            );
        }

        Ok(retained.into_values().collect())
    }

    pub(crate) fn publish(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        draft: WorkerResultDraft,
        retained_inputs: &[WorkerResultRetainedInput],
    ) -> WorkerResultStorageResult<WorkerResultRecord> {
        validate_worker_result_run_id(run_id)?;
        validate_worker_result_revision(revision)?;
        validate_worker_result_draft(&draft)?;

        let published = published_result_revisions(paths, run_id)?;
        let expected = published
            .last()
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| {
                WorkerResultError::InvalidRecord("result revision overflow".to_string())
            })?;
        if revision != expected {
            return Err(WorkerResultError::RevisionOutOfSequence {
                expected,
                actual: revision,
            });
        }

        let (_, run_root, results_root) = ensure_result_roots_for_write(paths, run_id)?;
        let revision_root = results_root.join(revision.to_string());
        ensure_result_not_reparse_if_exists(&revision_root)?;
        if revision_root.exists() {
            return Err(WorkerResultError::ResultAlreadyPublished {
                run_id: run_id.to_string(),
                revision,
            });
        }

        // Build the entire immutable revision outside `results/`. A crash before
        // the final rename can therefore leave only an ignorable staging
        // directory; it can never create a numeric revision that poisons the
        // monotonic sequence without a `result.json` publication marker.
        let staging_root = run_root.join(format!(
            ".result-stage-{revision}-{}",
            Uuid::new_v4()
        ));
        fs::create_dir(&staging_root)?;
        ensure_existing_result_directory(&run_root, &staging_root)?;

        let retained_root = staging_root.join(RETAINED_DIR);
        ensure_result_directory(&staging_root, &retained_root)?;
        let mut retained_entries = Vec::with_capacity(retained_inputs.len());
        let publish_result = (|| {
            for (index, input) in retained_inputs.iter().enumerate() {
                validate_worker_result_logical_path(&input.logical_destination)?;
                let retained_name = format!("{index:06}.bin");
                let retained_path = retained_root.join(&retained_name);
                let (sha256, byte_length) =
                    copy_retained_file(&input.source_path, &retained_path)?;
                retained_entries.push(WorkerResultRetainedEntry {
                    logical_destination: input.logical_destination.clone(),
                    retained_reference: format!("{RETAINED_DIR}/{retained_name}"),
                    sha256,
                    byte_length,
                    provenance: input.provenance,
                    conflict_policy: input.conflict_policy,
                });
            }

            let record = WorkerResultRecord {
                schema_version: WORKER_RESULT_SCHEMA_VERSION,
                run_id: run_id.to_string(),
                revision,
                capability_lease_revision: draft.capability_lease_revision,
                target: draft.target,
                git_source_delta: draft.git_source_delta,
                retained_entries,
                evidence_references: draft.evidence_references,
                fallout_disposition: draft.fallout_disposition,
                published_at: chrono::Utc::now().to_rfc3339(),
            };
            validate_worker_result_record(&record, run_id, revision)?;

            let disposition = WorkerResultDispositionRecord {
                schema_version: WORKER_RESULT_DISPOSITION_SCHEMA_VERSION,
                run_id: run_id.to_string(),
                result_revision: revision,
                disposition_revision: 1,
                review: WorkerResultReviewDisposition::PendingReview,
                git: if record.git_source_delta.is_some() {
                    WorkerResultPortionDisposition::Pending
                } else {
                    WorkerResultPortionDisposition::NotApplicable
                },
                retained: if record.retained_entries.is_empty() {
                    WorkerResultPortionDisposition::NotApplicable
                } else {
                    WorkerResultPortionDisposition::Pending
                },
                fallout: record.fallout_disposition,
                updated_at: chrono::Utc::now().to_rfc3339(),
            };
            write_new_json(
                &staging_root.join(DISPOSITION_FILE),
                &disposition,
                "disposition",
            )?;
            write_new_json(&staging_root.join(RESULT_FILE), &record, "result")?;

            // Same-volume directory rename is the immutable publication point.
            // Nothing under the numeric revision becomes visible until every
            // retained byte and both metadata records are durable in staging.
            fs::rename(&staging_root, &revision_root)?;
            Ok(record)
        })();

        if publish_result.is_err() && staging_root.exists() {
            let _ = fs::remove_dir_all(&staging_root);
        }
        publish_result
    }

    pub(crate) fn load(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
    ) -> WorkerResultStorageResult<WorkerResultRecord> {
        let record = Self::load_metadata(paths, run_id, revision)?;
        let revision_root = result_revision_root_for_read(paths, run_id, revision)?;
        validate_retained_result_bytes(&revision_root, &record)?;
        Ok(record)
    }

    /// Metadata-only immutable-result read. This validates the published
    /// `result.json` identity/schema/provenance but deliberately does not hash
    /// retained payload bytes. Roster and validation-identity projections use
    /// this bounded path; acceptance/materialization still call [`Self::load`]
    /// and therefore retain full byte-integrity enforcement.
    pub(crate) fn load_metadata(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
    ) -> WorkerResultStorageResult<WorkerResultRecord> {
        validate_worker_result_run_id(run_id)?;
        validate_worker_result_revision(revision)?;
        let revision_root = result_revision_root_for_read(paths, run_id, revision)?;
        let result_path = revision_root.join(RESULT_FILE);
        ensure_result_file_is_regular(&revision_root, &result_path)?;
        let bytes = fs::read(&result_path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                WorkerResultError::ResultNotFound {
                    run_id: run_id.to_string(),
                    revision,
                }
            } else {
                WorkerResultError::Io(error)
            }
        })?;
        let record: WorkerResultRecord = serde_json::from_slice(&bytes).map_err(|error| {
            WorkerResultError::InvalidRecord(format!("could not decode result.json: {error}"))
        })?;
        validate_worker_result_record(&record, run_id, revision)?;
        Ok(record)
    }

    pub(crate) fn latest_published_revision(
        paths: &CodeDwellerPaths,
        run_id: &str,
    ) -> WorkerResultStorageResult<Option<u32>> {
        validate_worker_result_run_id(run_id)?;
        Ok(published_result_revisions(paths, run_id)?.last().copied())
    }

    pub(crate) fn load_disposition(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
    ) -> WorkerResultStorageResult<WorkerResultDispositionRecord> {
        let _ = Self::load(paths, run_id, revision)?;
        Self::load_disposition_metadata(paths, run_id, revision)
    }

    /// Bounded metadata-only read for roster/status projections. Unlike
    /// [`Self::load_disposition`], this deliberately does not validate retained
    /// artifact bytes; immutable result-byte integrity remains enforced by the
    /// full read/acceptance paths, while ordinary roster listing stays O(metadata).
    pub(crate) fn load_disposition_metadata(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
    ) -> WorkerResultStorageResult<WorkerResultDispositionRecord> {
        let _ = Self::load_metadata(paths, run_id, revision)?;
        let revision_root = result_revision_root_for_read(paths, run_id, revision)?;

        let disposition_path = revision_root.join(DISPOSITION_FILE);
        ensure_result_file_is_regular(&revision_root, &disposition_path)?;
        let bytes = fs::read(&disposition_path)?;
        let disposition: WorkerResultDispositionRecord =
            serde_json::from_slice(&bytes).map_err(|error| {
                WorkerResultError::InvalidRecord(format!(
                    "could not decode disposition.json: {error}"
                ))
            })?;
        validate_worker_result_disposition(&disposition, run_id, revision)?;
        Ok(disposition)
    }

    pub(crate) fn update_disposition(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        expected_disposition_revision: u32,
        update: WorkerResultDispositionUpdate,
    ) -> WorkerResultStorageResult<WorkerResultDispositionRecord> {
        let current = Self::load_disposition(paths, run_id, revision)?;
        if current.disposition_revision != expected_disposition_revision {
            return Err(WorkerResultError::DispositionConflict {
                expected: expected_disposition_revision,
                actual: current.disposition_revision,
            });
        }
        let disposition_revision =
            current.disposition_revision.checked_add(1).ok_or_else(|| {
                WorkerResultError::InvalidRecord("disposition revision overflow".to_string())
            })?;
        let next = WorkerResultDispositionRecord {
            schema_version: WORKER_RESULT_DISPOSITION_SCHEMA_VERSION,
            run_id: run_id.to_string(),
            result_revision: revision,
            disposition_revision,
            review: update.review,
            git: update.git,
            retained: update.retained,
            fallout: update.fallout,
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        validate_worker_result_disposition(&next, run_id, revision)?;

        let revision_root = result_revision_root_for_read(paths, run_id, revision)?;
        let disposition_path = revision_root.join(DISPOSITION_FILE);
        ensure_result_file_is_regular(&revision_root, &disposition_path)?;
        let encoded = serde_json::to_vec_pretty(&next).map_err(|error| {
            WorkerResultError::InvalidRecord(format!("could not encode disposition: {error}"))
        })?;
        replace_file_atomic(&revision_root, &disposition_path, &encoded, "disposition")?;
        Ok(next)
    }

    #[cfg(test)]
    pub(crate) fn retained_path(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        retained_reference: &str,
    ) -> WorkerResultStorageResult<PathBuf> {
        let record = Self::load(paths, run_id, revision)?;
        if !record
            .retained_entries
            .iter()
            .any(|entry| entry.retained_reference == retained_reference)
        {
            return Err(WorkerResultError::InvalidRecord(format!(
                "retained reference {retained_reference:?} is not owned by result revision {revision}"
            )));
        }
        let revision_root = result_revision_root_for_read(paths, run_id, revision)?;
        retained_reference_path(&revision_root, retained_reference)
    }

    /// Refuse acceptance up front when a retained artifact would overwrite
    /// parent work. Existing bytes are accepted only when they already match
    /// the immutable retained identity, which makes crash/retry idempotent.
    pub(crate) fn preflight_retained_materialization(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        target_root: &Path,
    ) -> WorkerResultStorageResult<()> {
        let record = Self::load(paths, run_id, revision)?;
        validate_retained_target_root(target_root)?;
        let cave_root = target_root.join("the_cave");
        if let Ok(metadata) = fs::symlink_metadata(&cave_root) {
            if metadata_is_reparse(&metadata) || !metadata.is_dir() {
                return Err(WorkerResultError::InvalidRecord(format!(
                    "retained artifact destination is not a safe directory: {}",
                    cave_root.display()
                )));
            }
        }
        for entry in &record.retained_entries {
            let destination = retained_destination_path(target_root, &entry.logical_destination)?;
            validate_existing_destination_chain(target_root, &destination)?;
            if let Ok(metadata) = fs::symlink_metadata(&destination) {
                if metadata_is_reparse(&metadata) || !metadata.is_file() {
                    return Err(WorkerResultError::InvalidRecord(format!(
                        "retained artifact destination collides with a non-file: {}",
                        destination.display()
                    )));
                }
                let (sha256, byte_length) = hash_regular_file(&destination)?;
                if sha256 != entry.sha256 || byte_length != entry.byte_length {
                    return Err(WorkerResultError::InvalidRecord(format!(
                        "retained artifact destination already contains different bytes: {}",
                        destination.display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Materialize the retained portion of an immutable Worker Result beneath
    /// `<bound-target>/the_cave`. Files are never overwritten. A retry after a
    /// successful prior materialization recognizes identical bytes as already
    /// applied and leaves them untouched.
    pub(crate) fn materialize_retained(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        target_root: &Path,
    ) -> WorkerResultStorageResult<Vec<String>> {
        let record = Self::load(paths, run_id, revision)?;
        validate_retained_target_root(target_root)?;
        let cave_root = target_root.join("the_cave");
        ensure_materialization_directory(target_root, &cave_root)?;
        let revision_root = result_revision_root_for_read(paths, run_id, revision)?;
        let mut materialized = Vec::with_capacity(record.retained_entries.len());

        for entry in &record.retained_entries {
            let source = retained_reference_path(&revision_root, &entry.retained_reference)?;
            let destination = retained_destination_path(target_root, &entry.logical_destination)?;
            let parent = destination.parent().ok_or_else(|| {
                WorkerResultError::InvalidRecord(format!(
                    "retained artifact destination has no parent: {}",
                    destination.display()
                ))
            })?;
            ensure_materialization_directory(&cave_root, parent)?;

            if let Ok(metadata) = fs::symlink_metadata(&destination) {
                if metadata_is_reparse(&metadata) || !metadata.is_file() {
                    return Err(WorkerResultError::InvalidRecord(format!(
                        "retained artifact destination collides with a non-file: {}",
                        destination.display()
                    )));
                }
                let (sha256, byte_length) = hash_regular_file(&destination)?;
                if sha256 == entry.sha256 && byte_length == entry.byte_length {
                    materialized.push(entry.logical_destination.clone());
                    continue;
                }
                return Err(WorkerResultError::InvalidRecord(format!(
                    "retained artifact destination already contains different bytes: {}",
                    destination.display()
                )));
            }

            let mut source_file = fs::File::open(&source)?;
            let mut staged = tempfile::NamedTempFile::new_in(parent)?;
            io::copy(&mut source_file, staged.as_file_mut())?;
            staged.as_file_mut().sync_all()?;
            match staged.persist_noclobber(&destination) {
                Ok(file) => {
                    file.sync_all()?;
                }
                Err(error) => {
                    let io_error = error.error;
                    if destination.exists() {
                        let (sha256, byte_length) = hash_regular_file(&destination)?;
                        if sha256 == entry.sha256 && byte_length == entry.byte_length {
                            materialized.push(entry.logical_destination.clone());
                            continue;
                        }
                    }
                    return Err(WorkerResultError::Io(io_error));
                }
            }
            let (sha256, byte_length) = hash_regular_file(&destination)?;
            if sha256 != entry.sha256 || byte_length != entry.byte_length {
                return Err(WorkerResultError::InvalidRecord(format!(
                    "materialized retained artifact does not match its immutable identity: {}",
                    destination.display()
                )));
            }
            materialized.push(entry.logical_destination.clone());
        }
        Ok(materialized)
    }

    /// Destructive cleanup after acceptance is legal only when the selected
    /// immutable result says every applicable portion is durably accepted and
    /// arbitrary subprocess fallout is no longer unresolved.
    pub(crate) fn accepted_result_cleanup_eligible(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
    ) -> WorkerResultStorageResult<bool> {
        let result = Self::load(paths, run_id, revision)?;
        let disposition = Self::load_disposition(paths, run_id, revision)?;
        let git_complete = if result.git_source_delta.is_some() {
            disposition.git == WorkerResultPortionDisposition::Accepted
        } else {
            disposition.git == WorkerResultPortionDisposition::NotApplicable
        };
        let retained_complete = if result.retained_entries.is_empty() {
            disposition.retained == WorkerResultPortionDisposition::NotApplicable
        } else {
            matches!(
                disposition.retained,
                WorkerResultPortionDisposition::Materialized
                    | WorkerResultPortionDisposition::Accepted
            )
        };
        Ok(disposition.review == WorkerResultReviewDisposition::Accepted
            && git_complete
            && retained_complete
            && disposition.fallout != WorkerResultFalloutDisposition::Unresolved)
    }

    /// Destructive cleanup after an explicit discard is legal only when the
    /// exact immutable result records every applicable portion as discarded and
    /// any arbitrary subprocess fallout has received an explicit disposition.
    pub(crate) fn discarded_result_cleanup_eligible(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
    ) -> WorkerResultStorageResult<bool> {
        let result = Self::load(paths, run_id, revision)?;
        let disposition = Self::load_disposition(paths, run_id, revision)?;
        let git_complete = if result.git_source_delta.is_some() {
            disposition.git == WorkerResultPortionDisposition::Discarded
        } else {
            disposition.git == WorkerResultPortionDisposition::NotApplicable
        };
        let retained_complete = if result.retained_entries.is_empty() {
            disposition.retained == WorkerResultPortionDisposition::NotApplicable
        } else {
            disposition.retained == WorkerResultPortionDisposition::Discarded
        };
        Ok(disposition.review == WorkerResultReviewDisposition::Discarded
            && git_complete
            && retained_complete
            && disposition.fallout != WorkerResultFalloutDisposition::Unresolved)
    }
}

fn mediated_write_records_same_transaction(
    left: &MediatedWriteProvenanceRecord,
    right: &MediatedWriteProvenanceRecord,
) -> bool {
    left.schema_version == right.schema_version
        && left.run_id == right.run_id
        && left.tool_name == right.tool_name
        && left.tool_call_id == right.tool_call_id
        && left.transaction_id == right.transaction_id
        && left.operation == right.operation
        && left.files == right.files
}

fn validate_mediated_write_record(
    record: &MediatedWriteProvenanceRecord,
    expected_run_id: &str,
) -> WorkerResultStorageResult<()> {
    if record.schema_version != MEDIATED_WRITE_SCHEMA_VERSION {
        return Err(WorkerResultError::InvalidRecord(format!(
            "unsupported mediated-write schema version {}",
            record.schema_version
        )));
    }
    validate_worker_result_run_id(&record.run_id)?;
    if record.run_id != expected_run_id {
        return Err(WorkerResultError::InvalidRecord(format!(
            "mediated-write record belongs to run {:?}, expected {:?}",
            record.run_id, expected_run_id
        )));
    }
    if record.tool_name.trim().is_empty()
        || record.tool_call_id.trim().is_empty()
        || record.operation.trim().is_empty()
        || record.files.is_empty()
    {
        return Err(WorkerResultError::InvalidRecord(
            "mediated-write record is missing tool/call/operation/file identity".to_string(),
        ));
    }
    Uuid::parse_str(&record.transaction_id).map_err(|_| {
        WorkerResultError::InvalidRecord(format!(
            "invalid mediated-write transaction id {:?}",
            record.transaction_id
        ))
    })?;
    let mut logical_paths = HashSet::new();
    for file in &record.files {
        validate_worker_result_logical_path(&file.logical_destination)?;
        if !logical_paths.insert(file.logical_destination.clone()) {
            return Err(WorkerResultError::InvalidRecord(format!(
                "mediated-write record repeats logical destination {:?}",
                file.logical_destination
            )));
        }
        let actual = Path::new(&file.actual_private_path);
        if !actual.is_absolute() {
            return Err(WorkerResultError::InvalidRecord(format!(
                "mediated-write actual path is not absolute: {}",
                actual.display()
            )));
        }
        if file.classification != WorkerResultRetainedProvenance::MediatedWrite {
            return Err(WorkerResultError::InvalidRecord(format!(
                "mediated-write ledger contains invalid classification for {}",
                file.logical_destination
            )));
        }
    }
    Ok(())
}

fn ensure_mediated_write_root_for_write(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> WorkerResultStorageResult<PathBuf> {
    let (_, run_root, _) = ensure_result_roots_for_write(paths, run_id)?;
    let root = run_root.join(MEDIATED_WRITES_DIR);
    ensure_result_directory(&run_root, &root)?;
    Ok(root)
}

fn mediated_write_root_for_read(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> WorkerResultStorageResult<Option<PathBuf>> {
    validate_worker_result_run_id(run_id)?;
    ensure_existing_result_directory(&paths.data_root, &paths.data_root)?;
    let worker_results_root = paths.data_root.join(WORKER_RESULTS_DIR);
    ensure_result_not_reparse_if_exists(&worker_results_root)?;
    if !worker_results_root.exists() {
        return Ok(None);
    }
    ensure_existing_result_directory(&paths.data_root, &worker_results_root)?;
    let run_root = worker_results_root.join(run_id);
    ensure_result_not_reparse_if_exists(&run_root)?;
    if !run_root.exists() {
        return Ok(None);
    }
    ensure_existing_result_directory(&worker_results_root, &run_root)?;
    let root = run_root.join(MEDIATED_WRITES_DIR);
    ensure_result_not_reparse_if_exists(&root)?;
    if !root.exists() {
        return Ok(None);
    }
    ensure_existing_result_directory(&run_root, &root)?;
    Ok(Some(root))
}

fn load_mediated_write_record(
    root: &Path,
    path: &Path,
    run_id: &str,
) -> WorkerResultStorageResult<MediatedWriteProvenanceRecord> {
    ensure_result_file_is_regular(root, path)?;
    let bytes = fs::read(path)?;
    let record: MediatedWriteProvenanceRecord = serde_json::from_slice(&bytes).map_err(|error| {
        WorkerResultError::InvalidRecord(format!(
            "invalid mediated-write provenance {}: {error}",
            path.display()
        ))
    })?;
    validate_mediated_write_record(&record, run_id)?;
    let expected_name = format!("{}.json", record.transaction_id);
    if path.file_name().and_then(|value| value.to_str()) != Some(expected_name.as_str()) {
        return Err(WorkerResultError::InvalidRecord(format!(
            "mediated-write provenance filename does not match transaction id: {}",
            path.display()
        )));
    }
    Ok(record)
}

fn load_mediated_write_records(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> WorkerResultStorageResult<Vec<MediatedWriteProvenanceRecord>> {
    let Some(root) = mediated_write_root_for_read(paths, run_id)? else {
        return Ok(Vec::new());
    };
    let mut record_paths = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".mediated-write-stage-") {
            continue;
        }
        if !name.ends_with(".json") {
            return Err(WorkerResultError::InvalidRecord(format!(
                "unexpected entry in mediated-write provenance directory: {name:?}"
            )));
        }
        record_paths.push(path);
    }
    record_paths.sort();
    record_paths
        .into_iter()
        .map(|path| load_mediated_write_record(&root, &path, run_id))
        .collect()
}

fn validate_retained_target_root(target_root: &Path) -> WorkerResultStorageResult<()> {
    let metadata = fs::symlink_metadata(target_root)?;
    if metadata_is_reparse(&metadata) || !metadata.is_dir() {
        return Err(WorkerResultError::InvalidRecord(format!(
            "bound Worker Result target is not a safe directory: {}",
            target_root.display()
        )));
    }
    Ok(())
}

fn retained_destination_path(
    target_root: &Path,
    logical_destination: &str,
) -> WorkerResultStorageResult<PathBuf> {
    validate_worker_result_logical_path(logical_destination)?;
    Ok(target_root
        .join("the_cave")
        .join(logical_destination.replace('/', std::path::MAIN_SEPARATOR_STR)))
}

fn validate_existing_destination_chain(
    target_root: &Path,
    destination: &Path,
) -> WorkerResultStorageResult<()> {
    let cave_root = target_root.join("the_cave");
    if !destination.starts_with(&cave_root) {
        return Err(WorkerResultError::EscapesResultRoot(destination.to_path_buf()));
    }
    let Some(parent) = destination.parent() else {
        return Err(WorkerResultError::EscapesResultRoot(destination.to_path_buf()));
    };
    let relative = parent
        .strip_prefix(&cave_root)
        .map_err(|_| WorkerResultError::EscapesResultRoot(destination.to_path_buf()))?;
    let mut current = cave_root;
    if let Ok(metadata) = fs::symlink_metadata(&current) {
        if metadata_is_reparse(&metadata) || !metadata.is_dir() {
            return Err(WorkerResultError::ReparsePoint(current));
        }
    }
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata_is_reparse(&metadata) || !metadata.is_dir() => {
                return Err(WorkerResultError::ReparsePoint(current));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn ensure_materialization_directory(
    trusted_root: &Path,
    directory: &Path,
) -> WorkerResultStorageResult<()> {
    if directory == trusted_root {
        return validate_retained_target_root(trusted_root);
    }
    let relative = directory
        .strip_prefix(trusted_root)
        .map_err(|_| WorkerResultError::EscapesResultRoot(directory.to_path_buf()))?;
    let mut current = trusted_root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata_is_reparse(&metadata) || !metadata.is_dir() {
                    return Err(WorkerResultError::ReparsePoint(current));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                let metadata = fs::symlink_metadata(&current)?;
                if metadata_is_reparse(&metadata) || !metadata.is_dir() {
                    return Err(WorkerResultError::ReparsePoint(current));
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn validate_worker_result_run_id(run_id: &str) -> WorkerResultStorageResult<()> {
    let valid = !run_id.is_empty()
        && run_id.len() <= 100
        && !run_id.starts_with('-')
        && run_id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        });
    if valid {
        Ok(())
    } else {
        Err(WorkerResultError::InvalidRunId(run_id.to_string()))
    }
}

fn validate_worker_result_revision(revision: u32) -> WorkerResultStorageResult<()> {
    if revision == 0 {
        Err(WorkerResultError::InvalidRevision(revision))
    } else {
        Ok(())
    }
}

fn validate_worker_result_draft(draft: &WorkerResultDraft) -> WorkerResultStorageResult<()> {
    if draft.capability_lease_revision == 0 {
        return Err(WorkerResultError::InvalidRecord(
            "capability lease revision must be greater than zero".to_string(),
        ));
    }
    validate_worker_result_target(&draft.target)?;
    if let Some(delta) = &draft.git_source_delta {
        validate_git_delta(delta)?;
    }
    if draft
        .evidence_references
        .iter()
        .any(|reference| reference.trim().is_empty())
    {
        return Err(WorkerResultError::InvalidRecord(
            "evidence references cannot be empty".to_string(),
        ));
    }
    Ok(())
}

fn validate_worker_result_target(
    target: &WorkerResultTargetIdentity,
) -> WorkerResultStorageResult<()> {
    if target.effective_workspace_root.trim().is_empty() {
        return Err(WorkerResultError::InvalidRecord(
            "bound target effective workspace root is empty".to_string(),
        ));
    }
    if target
        .repository_root
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
        || target
            .project_id
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
    {
        return Err(WorkerResultError::InvalidRecord(
            "bound target repository/project identities cannot be empty strings".to_string(),
        ));
    }
    Ok(())
}

fn validate_git_delta(delta: &WorkerGitSourceDelta) -> WorkerResultStorageResult<()> {
    if delta.baseline_commit_oid.trim().is_empty()
        || delta.baseline_tree_oid.trim().is_empty()
        || delta.candidate_commit_oid.trim().is_empty()
        || delta.candidate_tree_oid.trim().is_empty()
    {
        return Err(WorkerResultError::InvalidRecord(
            "Git source-delta commit/tree identities cannot be empty".to_string(),
        ));
    }
    if delta
        .candidate_ref
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(WorkerResultError::InvalidRecord(
            "Git candidate ref cannot be empty when present".to_string(),
        ));
    }
    Ok(())
}

fn validate_worker_result_record(
    record: &WorkerResultRecord,
    expected_run_id: &str,
    expected_revision: u32,
) -> WorkerResultStorageResult<()> {
    if record.schema_version != WORKER_RESULT_SCHEMA_VERSION {
        return Err(WorkerResultError::UnsupportedSchema {
            record: "worker-result",
            version: record.schema_version,
        });
    }
    if record.run_id != expected_run_id {
        return Err(WorkerResultError::InvalidRecord(format!(
            "result run id {:?} does not match requested run {expected_run_id:?}",
            record.run_id
        )));
    }
    if record.revision != expected_revision {
        return Err(WorkerResultError::InvalidRecord(format!(
            "result revision {} does not match storage revision {expected_revision}",
            record.revision
        )));
    }
    if record.capability_lease_revision == 0 {
        return Err(WorkerResultError::InvalidRecord(
            "capability lease revision must be greater than zero".to_string(),
        ));
    }
    validate_worker_result_target(&record.target)?;
    if let Some(delta) = &record.git_source_delta {
        validate_git_delta(delta)?;
    }
    if record.published_at.trim().is_empty() {
        return Err(WorkerResultError::InvalidRecord(
            "publishedAt is empty".to_string(),
        ));
    }
    if record
        .evidence_references
        .iter()
        .any(|reference| reference.trim().is_empty())
    {
        return Err(WorkerResultError::InvalidRecord(
            "evidence references cannot be empty".to_string(),
        ));
    }

    let mut references = HashSet::with_capacity(record.retained_entries.len());
    let mut destinations = HashSet::with_capacity(record.retained_entries.len());
    for entry in &record.retained_entries {
        validate_worker_result_logical_path(&entry.logical_destination)?;
        validate_retained_reference(&entry.retained_reference)?;
        if entry.sha256.len() != 64
            || !entry
                .sha256
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return Err(WorkerResultError::InvalidRecord(format!(
                "retained entry {:?} has an invalid SHA-256 identity",
                entry.retained_reference
            )));
        }
        if !references.insert(entry.retained_reference.clone()) {
            return Err(WorkerResultError::InvalidRecord(format!(
                "duplicate retained reference {:?}",
                entry.retained_reference
            )));
        }
        if !destinations.insert(entry.logical_destination.clone()) {
            return Err(WorkerResultError::InvalidRecord(format!(
                "duplicate retained logical destination {:?}",
                entry.logical_destination
            )));
        }
    }
    Ok(())
}

fn validate_worker_result_disposition(
    disposition: &WorkerResultDispositionRecord,
    expected_run_id: &str,
    expected_revision: u32,
) -> WorkerResultStorageResult<()> {
    if disposition.schema_version != WORKER_RESULT_DISPOSITION_SCHEMA_VERSION {
        return Err(WorkerResultError::UnsupportedSchema {
            record: "worker-result disposition",
            version: disposition.schema_version,
        });
    }
    if disposition.run_id != expected_run_id
        || disposition.result_revision != expected_revision
        || disposition.disposition_revision == 0
    {
        return Err(WorkerResultError::InvalidRecord(
            "disposition identity/revision does not match the published result".to_string(),
        ));
    }
    if disposition.updated_at.trim().is_empty() {
        return Err(WorkerResultError::InvalidRecord(
            "disposition updatedAt is empty".to_string(),
        ));
    }
    Ok(())
}

fn validate_worker_result_logical_path(path: &str) -> WorkerResultStorageResult<()> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(WorkerResultError::InvalidRecord(format!(
            "invalid retained logical destination {path:?}"
        )));
    }
    if path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(WorkerResultError::InvalidRecord(format!(
            "invalid retained logical destination {path:?}"
        )));
    }
    Ok(())
}

fn validate_retained_reference(reference: &str) -> WorkerResultStorageResult<()> {
    let path = Path::new(reference);
    let mut components = path.components();
    let valid = matches!(components.next(), Some(Component::Normal(value)) if value == RETAINED_DIR)
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none();
    if valid {
        Ok(())
    } else {
        Err(WorkerResultError::InvalidRecord(format!(
            "invalid retained reference {reference:?}"
        )))
    }
}

fn ensure_result_roots_for_write(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> WorkerResultStorageResult<(PathBuf, PathBuf, PathBuf)> {
    let data_root = paths.data_root.clone();
    ensure_existing_result_directory(&data_root, &data_root)?;
    let worker_results_root = data_root.join(WORKER_RESULTS_DIR);
    let run_root = worker_results_root.join(run_id);
    let results_root = run_root.join(RESULTS_DIR);
    ensure_result_directory(&data_root, &worker_results_root)?;
    ensure_result_directory(&worker_results_root, &run_root)?;
    ensure_result_directory(&run_root, &results_root)?;
    Ok((worker_results_root, run_root, results_root))
}

fn result_revision_root_for_read(
    paths: &CodeDwellerPaths,
    run_id: &str,
    revision: u32,
) -> WorkerResultStorageResult<PathBuf> {
    validate_worker_result_run_id(run_id)?;
    validate_worker_result_revision(revision)?;
    ensure_existing_result_directory(&paths.data_root, &paths.data_root)?;
    let worker_results_root = paths.data_root.join(WORKER_RESULTS_DIR);
    let run_root = worker_results_root.join(run_id);
    let results_root = run_root.join(RESULTS_DIR);
    let revision_root = results_root.join(revision.to_string());

    for (parent, directory) in [
        (&paths.data_root, &worker_results_root),
        (&worker_results_root, &run_root),
        (&run_root, &results_root),
        (&results_root, &revision_root),
    ] {
        match ensure_existing_result_directory(parent, directory) {
            Ok(()) => {}
            Err(WorkerResultError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(WorkerResultError::ResultNotFound {
                    run_id: run_id.to_string(),
                    revision,
                });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(revision_root)
}

fn published_result_revisions(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> WorkerResultStorageResult<Vec<u32>> {
    validate_worker_result_run_id(run_id)?;
    ensure_existing_result_directory(&paths.data_root, &paths.data_root)?;
    let worker_results_root = paths.data_root.join(WORKER_RESULTS_DIR);
    let run_root = worker_results_root.join(run_id);
    let results_root = run_root.join(RESULTS_DIR);

    ensure_result_not_reparse_if_exists(&worker_results_root)?;
    if !worker_results_root.exists() {
        return Ok(Vec::new());
    }
    ensure_existing_result_directory(&paths.data_root, &worker_results_root)?;

    ensure_result_not_reparse_if_exists(&run_root)?;
    if !run_root.exists() {
        return Ok(Vec::new());
    }
    ensure_existing_result_directory(&worker_results_root, &run_root)?;

    ensure_result_not_reparse_if_exists(&results_root)?;
    if !results_root.exists() {
        return Ok(Vec::new());
    }
    ensure_existing_result_directory(&run_root, &results_root)?;

    let mut revisions = Vec::new();
    for entry in fs::read_dir(&results_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let revision = name.parse::<u32>().map_err(|_| {
            WorkerResultError::InvalidRecord(format!(
                "unexpected entry in results directory: {name:?}"
            ))
        })?;
        validate_worker_result_revision(revision)?;
        ensure_existing_result_directory(&results_root, &entry.path())?;
        let result_path = entry.path().join(RESULT_FILE);
        if !result_path.exists() {
            return Err(WorkerResultError::InvalidRecord(format!(
                "result revision {revision} exists without {RESULT_FILE}"
            )));
        }
        let _ = WorkerResultStore::load(paths, run_id, revision)?;
        revisions.push(revision);
    }
    revisions.sort_unstable();
    for (index, revision) in revisions.iter().copied().enumerate() {
        let expected = u32::try_from(index + 1).map_err(|_| {
            WorkerResultError::InvalidRecord("too many result revisions".to_string())
        })?;
        if revision != expected {
            return Err(WorkerResultError::InvalidRecord(format!(
                "worker-result revisions are not contiguous: expected {expected}, found {revision}"
            )));
        }
    }
    Ok(revisions)
}

fn ensure_result_directory(parent: &Path, directory: &Path) -> WorkerResultStorageResult<()> {
    ensure_result_not_reparse_if_exists(parent)?;
    ensure_result_not_reparse_if_exists(directory)?;
    match fs::create_dir(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure_existing_result_directory(parent, directory)
}

fn ensure_existing_result_directory(
    parent: &Path,
    directory: &Path,
) -> WorkerResultStorageResult<()> {
    let metadata = fs::symlink_metadata(directory)?;
    if metadata_is_reparse(&metadata) {
        return Err(WorkerResultError::ReparsePoint(directory.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(WorkerResultError::InvalidRecord(format!(
            "worker-result storage component is not a directory: {}",
            directory.display()
        )));
    }
    if parent != directory && !path_safety::contains(parent, directory) {
        return Err(WorkerResultError::EscapesResultRoot(
            directory.to_path_buf(),
        ));
    }
    Ok(())
}

fn ensure_result_not_reparse_if_exists(path: &Path) -> WorkerResultStorageResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata_is_reparse(&metadata) => {
            Err(WorkerResultError::ReparsePoint(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn ensure_result_file_is_regular(root: &Path, path: &Path) -> WorkerResultStorageResult<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata_is_reparse(&metadata) {
        return Err(WorkerResultError::ReparsePoint(path.to_path_buf()));
    }
    if !metadata.is_file() {
        return Err(WorkerResultError::InvalidRecord(format!(
            "worker-result storage entry is not a regular file: {}",
            path.display()
        )));
    }
    if !path_safety::contains(root, path) {
        return Err(WorkerResultError::EscapesResultRoot(path.to_path_buf()));
    }
    Ok(())
}

fn write_new_json<T: Serialize>(
    path: &Path,
    value: &T,
    record_name: &'static str,
) -> WorkerResultStorageResult<()> {
    ensure_result_not_reparse_if_exists(path)?;
    let encoded = serde_json::to_vec_pretty(value).map_err(|error| {
        WorkerResultError::InvalidRecord(format!("could not encode {record_name}: {error}"))
    })?;
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(&encoded)?;
            file.sync_all()?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(WorkerResultError::InvalidRecord(format!(
                "{record_name} already exists at {}",
                path.display()
            )))
        }
        Err(error) => Err(error.into()),
    }
}

fn replace_file_atomic(
    root: &Path,
    destination: &Path,
    bytes: &[u8],
    label: &str,
) -> WorkerResultStorageResult<()> {
    ensure_result_file_is_regular(root, destination)?;
    let temp = root.join(format!(".{label}-replace-{}.tmp", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);

    let replace_result = replace_path_atomic(&temp, destination);
    if replace_result.is_err() && temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    replace_result
}

#[cfg(windows)]
fn replace_path_atomic(source: &Path, destination: &Path) -> WorkerResultStorageResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source_wide: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let destination_wide: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        MoveFileExW(
            source_wide.as_ptr(),
            destination_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_path_atomic(source: &Path, destination: &Path) -> WorkerResultStorageResult<()> {
    fs::rename(source, destination)?;
    Ok(())
}

fn copy_retained_file(
    source: &Path,
    destination: &Path,
) -> WorkerResultStorageResult<(String, u64)> {
    let source_metadata = fs::symlink_metadata(source)?;
    if metadata_is_reparse(&source_metadata) || !source_metadata.is_file() {
        return Err(WorkerResultError::InvalidRetainedSource(
            source.to_path_buf(),
        ));
    }
    ensure_result_not_reparse_if_exists(destination)?;

    let mut input = fs::File::open(source)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let mut hasher = Sha256::new();
    let mut byte_length = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        byte_length = byte_length.checked_add(read as u64).ok_or_else(|| {
            WorkerResultError::InvalidRecord("retained byte length overflow".to_string())
        })?;
    }
    output.sync_all()?;
    Ok((format!("{:x}", hasher.finalize()), byte_length))
}

fn retained_reference_path(
    revision_root: &Path,
    reference: &str,
) -> WorkerResultStorageResult<PathBuf> {
    validate_retained_reference(reference)?;
    let path = revision_root.join(reference.replace('/', std::path::MAIN_SEPARATOR_STR));
    ensure_result_file_is_regular(revision_root, &path)?;
    Ok(path)
}

fn validate_retained_result_bytes(
    revision_root: &Path,
    record: &WorkerResultRecord,
) -> WorkerResultStorageResult<()> {
    for entry in &record.retained_entries {
        let path = retained_reference_path(revision_root, &entry.retained_reference)?;
        let (sha256, byte_length) = hash_regular_file(&path)?;
        if sha256 != entry.sha256 || byte_length != entry.byte_length {
            return Err(WorkerResultError::InvalidRecord(format!(
                "retained bytes no longer match published identity for {:?}",
                entry.retained_reference
            )));
        }
    }
    Ok(())
}

fn hash_regular_file(path: &Path) -> WorkerResultStorageResult<(String, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata_is_reparse(&metadata) || !metadata.is_file() {
        return Err(WorkerResultError::InvalidRetainedSource(path.to_path_buf()));
    }
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut byte_length = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        byte_length = byte_length.checked_add(read as u64).ok_or_else(|| {
            WorkerResultError::InvalidRecord("retained byte length overflow".to_string())
        })?;
    }
    Ok((format!("{:x}", hasher.finalize()), byte_length))
}

fn validate_run_id(run_id: &str) -> PendingArtifactResult<()> {
    let valid = !run_id.is_empty()
        && run_id.len() <= 100
        && !run_id.starts_with('-')
        && run_id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        });
    if valid {
        Ok(())
    } else {
        Err(PendingArtifactError::InvalidRunId(run_id.to_string()))
    }
}

fn validate_reference(reference: &str) -> PendingArtifactResult<()> {
    let Some(uuid) = reference.strip_prefix(REFERENCE_PREFIX) else {
        return Err(PendingArtifactError::InvalidMetadata(
            "stable reference has an invalid prefix".to_string(),
        ));
    };
    Uuid::parse_str(uuid).map_err(|_| {
        PendingArtifactError::InvalidMetadata("stable reference is not a UUID".to_string())
    })?;
    Ok(())
}

fn validate_logical_path(path: &Path) -> PendingArtifactResult<PathBuf> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(PendingArtifactError::InvalidLogicalPath(
            path.to_string_lossy().into_owned(),
        ));
    }

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            _ => {
                return Err(PendingArtifactError::InvalidLogicalPath(
                    path.to_string_lossy().into_owned(),
                ));
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        Err(PendingArtifactError::InvalidLogicalPath(
            path.to_string_lossy().into_owned(),
        ))
    } else {
        Ok(normalized)
    }
}

fn ensure_storage_tree_is_not_reparse(
    data_root: &Path,
    results_root: &Path,
    run_root: &Path,
    pending_root: &Path,
) -> PendingArtifactResult<()> {
    if !data_root.exists() {
        return Err(PendingArtifactError::InvalidMetadata(format!(
            "data root does not exist: {}",
            data_root.display()
        )));
    }
    for path in [results_root, run_root, pending_root] {
        let metadata = fs::symlink_metadata(path)?;
        if metadata_is_reparse(&metadata) {
            return Err(PendingArtifactError::ReparsePoint(path.to_path_buf()));
        }
    }
    if !path_safety::contains(data_root, pending_root) {
        return Err(PendingArtifactError::EscapesPendingRoot(
            pending_root.to_path_buf(),
        ));
    }
    Ok(())
}

fn ensure_storage_directory(parent: &Path, directory: &Path) -> PendingArtifactResult<()> {
    ensure_not_reparse_if_exists(parent)?;
    ensure_not_reparse_if_exists(directory)?;

    match fs::create_dir(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }

    let metadata = fs::symlink_metadata(directory)?;
    if metadata_is_reparse(&metadata) {
        return Err(PendingArtifactError::ReparsePoint(directory.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(PendingArtifactError::InvalidMetadata(format!(
            "pending-artifact storage component is not a directory: {}",
            directory.display()
        )));
    }
    if !path_safety::contains(parent, directory) {
        return Err(PendingArtifactError::EscapesPendingRoot(
            directory.to_path_buf(),
        ));
    }
    Ok(())
}

fn ensure_not_reparse_if_exists(path: &Path) -> PendingArtifactResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata_is_reparse(&metadata) => {
            Err(PendingArtifactError::ReparsePoint(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn ensure_existing_path_components_are_not_reparse(
    root: &Path,
    target: &Path,
) -> PendingArtifactResult<()> {
    let relative = target
        .strip_prefix(root)
        .map_err(|_| PendingArtifactError::EscapesPendingRoot(target.to_path_buf()))?;

    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata_is_reparse(&metadata) => {
                return Err(PendingArtifactError::ReparsePoint(current));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn metadata_is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn metadata_is_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_paths() -> (tempfile::TempDir, CodeDwellerPaths) {
        let temp = tempdir().expect("temp dir");
        let data_root = temp.path().join("data");
        let source_root = temp.path().join("project");
        fs::create_dir_all(&data_root).expect("data root");
        fs::create_dir_all(&source_root).expect("source root");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        (temp, paths)
    }

    fn result_draft(with_git_delta: bool) -> WorkerResultDraft {
        WorkerResultDraft {
            capability_lease_revision: 1,
            target: WorkerResultTargetIdentity {
                effective_workspace_root: "E:\\project".to_string(),
                repository_root: Some("E:\\project".to_string()),
                selected_relative_scope: None,
                project_id: Some("project-1".to_string()),
            },
            git_source_delta: with_git_delta.then(|| WorkerGitSourceDelta {
                baseline_commit_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                baseline_tree_oid: "1111111111111111111111111111111111111111".to_string(),
                candidate_commit_oid: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                candidate_tree_oid: "2222222222222222222222222222222222222222".to_string(),
                candidate_ref: Some("refs/code-dweller/worker/result".to_string()),
            }),
            evidence_references: vec!["evidence-1".to_string()],
            fallout_disposition: WorkerResultFalloutDisposition::None,
        }
    }

    fn retained_input(
        source_path: PathBuf,
        logical_destination: &str,
    ) -> WorkerResultRetainedInput {
        WorkerResultRetainedInput {
            logical_destination: logical_destination.to_string(),
            source_path,
            provenance: WorkerResultRetainedProvenance::ManagedArtifact,
            conflict_policy: WorkerResultConflictPolicy::RefuseOverwrite,
        }
    }

    /// C3: the cleanup-eligibility predicates are the last gate before
    /// destructive cleanup; pin their disposition matrix directly.
    #[test]
    fn accepted_cleanup_requires_accepted_portions_and_non_unresolved_fallout() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-accepted-cleanup-matrix";

        WorkerResultStore::publish(&paths, run_id, 1, result_draft(false), &[]).unwrap();
        // A pending artifact-only result is not cleanup-eligible.
        assert!(
            !WorkerResultStore::accepted_result_cleanup_eligible(&paths, run_id, 1).unwrap()
        );

        let initial = WorkerResultStore::load_disposition(&paths, run_id, 1).unwrap();
        WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            initial.disposition_revision,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::None,
            },
        )
        .unwrap();
        assert!(WorkerResultStore::accepted_result_cleanup_eligible(&paths, run_id, 1).unwrap());

        // Unresolved fallout revokes eligibility again, even with every
        // portion accepted; only an explicit resolution restores it.
        let current = WorkerResultStore::load_disposition(&paths, run_id, 1).unwrap();
        WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            current.disposition_revision,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Unresolved,
            },
        )
        .unwrap();
        assert!(
            !WorkerResultStore::accepted_result_cleanup_eligible(&paths, run_id, 1).unwrap()
        );
        let current = WorkerResultStore::load_disposition(&paths, run_id, 1).unwrap();
        WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            current.disposition_revision,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Resolved,
            },
        )
        .unwrap();
        assert!(WorkerResultStore::accepted_result_cleanup_eligible(&paths, run_id, 1).unwrap());
    }

    #[test]
    fn discarded_cleanup_requires_discarded_review_and_resolved_fallout() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-discarded-cleanup-matrix";

        WorkerResultStore::publish(&paths, run_id, 1, result_draft(false), &[]).unwrap();
        let initial = WorkerResultStore::load_disposition(&paths, run_id, 1).unwrap();

        // An accepted review disposition is not a discard disposition even
        // with all portions complete.
        WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            initial.disposition_revision,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Resolved,
            },
        )
        .unwrap();
        assert!(
            !WorkerResultStore::discarded_result_cleanup_eligible(&paths, run_id, 1).unwrap()
        );

        // The discarded disposition with unresolved fallout stays blocked.
        let current = WorkerResultStore::load_disposition(&paths, run_id, 1).unwrap();
        WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            current.disposition_revision,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Discarded,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Unresolved,
            },
        )
        .unwrap();
        assert!(
            !WorkerResultStore::discarded_result_cleanup_eligible(&paths, run_id, 1).unwrap()
        );

        // Explicit fallout resolution completes discard eligibility.
        let current = WorkerResultStore::load_disposition(&paths, run_id, 1).unwrap();
        WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            current.disposition_revision,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Discarded,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Resolved,
            },
        )
        .unwrap();
        assert!(WorkerResultStore::discarded_result_cleanup_eligible(&paths, run_id, 1).unwrap());
    }

    #[test]
    fn two_runs_have_isolated_pending_roots_and_stable_references() {
        let (_temp, paths) = test_paths();
        let first = PendingArtifactStore::create(&paths, "sess-100").expect("first store");
        let second = PendingArtifactStore::create(&paths, "sess-200").expect("second store");

        let first_artifact = first
            .resolve_cave_relative("report.md")
            .expect("first artifact");
        let second_artifact = second
            .resolve_cave_relative("report.md")
            .expect("second artifact");
        fs::write(first_artifact.pending_path(), b"first").expect("write first artifact");
        fs::write(second_artifact.pending_path(), b"second").expect("write second artifact");

        assert_ne!(first.pending_root(), second.pending_root());
        assert_ne!(first.reference(), second.reference());
        assert_eq!(fs::read(first_artifact.pending_path()).unwrap(), b"first");
        assert_eq!(fs::read(second_artifact.pending_path()).unwrap(), b"second");

        let reopened = PendingArtifactStore::open(&paths, "sess-100").expect("reopen first");
        assert_eq!(first.reference(), reopened.reference());
        assert_eq!(first.pending_root(), reopened.pending_root());
    }

    #[test]
    fn creating_pending_store_does_not_touch_parent_the_cave() {
        let (_temp, paths) = test_paths();
        fs::create_dir_all(&paths.the_cave).expect("parent cave");
        let marker = paths.the_cave.join("keep.txt");
        fs::write(&marker, b"parent bytes").expect("parent marker");

        let store = PendingArtifactStore::create(&paths, "sess-300").expect("store");
        let pending = store
            .resolve_cave_relative("reports/new.md")
            .expect("pending artifact");
        fs::create_dir_all(pending.pending_path().parent().unwrap()).expect("pending parent");
        fs::write(pending.pending_path(), b"private result").expect("pending bytes");

        assert!(store.pending_root().starts_with(&paths.data_root));
        assert_eq!(fs::read(&marker).unwrap(), b"parent bytes");
        assert!(!paths.the_cave.join("reports/new.md").exists());
    }

    #[test]
    fn traversal_and_absolute_logical_paths_are_rejected() {
        let (_temp, paths) = test_paths();
        let store = PendingArtifactStore::create(&paths, "sess-400").expect("store");

        assert!(matches!(
            store.resolve_cave_relative(Path::new("../outside.txt")),
            Err(PendingArtifactError::InvalidLogicalPath(_))
        ));

        let absolute = paths.source_root.join("outside.txt");
        assert!(matches!(
            store.resolve_cave_relative(&absolute),
            Err(PendingArtifactError::InvalidLogicalPath(_))
        ));
    }

    #[test]
    fn nested_logical_path_stays_inside_pending_root_and_keeps_logical_destination() {
        let (_temp, paths) = test_paths();
        let store = PendingArtifactStore::create(&paths, "sess-500").expect("store");
        let resolved = store
            .resolve_cave_relative(Path::new("reports/deep/result.md"))
            .expect("resolve nested artifact");

        assert_eq!(
            resolved.logical_cave_relative(),
            Path::new("reports/deep/result.md")
        );
        assert_eq!(
            resolved.pending_path(),
            store.pending_root().join("reports/deep/result.md")
        );
        assert!(path_safety::contains(
            store.pending_root(),
            resolved.pending_path()
        ));
    }

    #[test]
    fn repeated_resolution_is_stable() {
        let (_temp, paths) = test_paths();
        let store = PendingArtifactStore::create(&paths, "sess-600").expect("store");

        let first = store
            .resolve_cave_relative(Path::new("report.md"))
            .expect("first resolve");
        let second = store
            .resolve_cave_relative(Path::new("report.md"))
            .expect("second resolve");

        assert_eq!(first, second);
    }

    #[test]
    fn invalid_run_identity_is_rejected_before_storage_creation() {
        let (_temp, paths) = test_paths();

        assert!(matches!(
            PendingArtifactStore::create(&paths, "../other-run"),
            Err(PendingArtifactError::InvalidRunId(_))
        ));
        assert!(!paths.data_root.join(WORKER_RESULTS_DIR).exists());
    }

    #[test]
    fn published_result_revisions_are_create_once_immutable_and_monotonic() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-revisions";
        let first = WorkerResultStore::publish(&paths, run_id, 1, result_draft(true), &[])
            .expect("publish revision 1");
        let result_path = paths
            .data_root
            .join(WORKER_RESULTS_DIR)
            .join(run_id)
            .join(RESULTS_DIR)
            .join("1")
            .join(RESULT_FILE);
        let first_bytes = fs::read(&result_path).expect("read immutable result");

        let mut replacement = result_draft(true);
        replacement.evidence_references = vec!["different-evidence".to_string()];
        assert!(matches!(
            WorkerResultStore::publish(&paths, run_id, 1, replacement, &[]),
            Err(WorkerResultError::RevisionOutOfSequence {
                expected: 2,
                actual: 1
            })
        ));
        assert_eq!(fs::read(&result_path).unwrap(), first_bytes);
        assert_eq!(WorkerResultStore::load(&paths, run_id, 1).unwrap(), first);

        assert!(matches!(
            WorkerResultStore::publish(&paths, run_id, 3, result_draft(true), &[]),
            Err(WorkerResultError::RevisionOutOfSequence {
                expected: 2,
                actual: 3
            })
        ));
        WorkerResultStore::publish(&paths, run_id, 2, result_draft(true), &[])
            .expect("publish revision 2");
        assert_eq!(
            WorkerResultStore::latest_published_revision(&paths, run_id).unwrap(),
            Some(2)
        );
    }

    #[test]
    fn interrupted_result_stage_does_not_consume_or_poison_revision() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-interrupted-stage";
        let (_, run_root, _) = ensure_result_roots_for_write(&paths, run_id).expect("result roots");
        let orphaned_stage = run_root.join(".result-stage-1-interrupted");
        fs::create_dir(&orphaned_stage).expect("orphaned stage");
        fs::write(orphaned_stage.join(RESULT_FILE), b"{partial").expect("partial staged record");

        assert_eq!(
            WorkerResultStore::latest_published_revision(&paths, run_id).unwrap(),
            None
        );

        let published = WorkerResultStore::publish(&paths, run_id, 1, result_draft(false), &[])
            .expect("publish revision 1 after interrupted staging");
        assert_eq!(published.revision, 1);
        assert_eq!(
            WorkerResultStore::latest_published_revision(&paths, run_id).unwrap(),
            Some(1)
        );
    }

    #[test]
    fn retained_result_bytes_survive_pending_mutation_and_removal() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-retained";
        let pending_store = PendingArtifactStore::create(&paths, run_id).expect("pending store");
        let pending = pending_store
            .resolve_cave_relative("reports/output.bin")
            .expect("pending artifact");
        fs::create_dir_all(pending.pending_path().parent().unwrap()).expect("pending parent");
        fs::write(pending.pending_path(), b"published bytes").expect("pending bytes");

        let published = WorkerResultStore::publish(
            &paths,
            run_id,
            1,
            result_draft(false),
            &[retained_input(
                pending.pending_path().to_path_buf(),
                "reports/output.bin",
            )],
        )
        .expect("publish result");
        let retained_reference = published.retained_entries[0].retained_reference.clone();

        fs::write(pending.pending_path(), b"mutated pending bytes").expect("mutate pending");
        fs::remove_dir_all(pending_store.pending_root()).expect("remove pending root");

        let reloaded = WorkerResultStore::load(&paths, run_id, 1).expect("reload result");
        assert_eq!(reloaded, published);
        let retained_path =
            WorkerResultStore::retained_path(&paths, run_id, 1, &retained_reference)
                .expect("retained path");
        assert_eq!(fs::read(retained_path).unwrap(), b"published bytes");
    }

    #[test]
    fn artifact_only_result_is_published_without_fabricating_a_git_delta() {
        let (_temp, paths) = test_paths();
        let source = paths.source_root.join("artifact.txt");
        fs::write(&source, b"artifact only").expect("artifact bytes");

        let result = WorkerResultStore::publish(
            &paths,
            "sess-result-artifact-only",
            1,
            result_draft(false),
            &[retained_input(source, "artifact.txt")],
        )
        .expect("artifact-only result");
        assert!(result.git_source_delta.is_none());
        assert_eq!(result.retained_entries.len(), 1);

        let disposition =
            WorkerResultStore::load_disposition(&paths, "sess-result-artifact-only", 1)
                .expect("artifact disposition");
        assert_eq!(
            disposition.git,
            WorkerResultPortionDisposition::NotApplicable
        );
        assert_eq!(
            disposition.retained,
            WorkerResultPortionDisposition::Pending
        );
    }

    #[test]
    fn disposition_mutation_cannot_rewrite_immutable_result_record() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-disposition";
        let result = WorkerResultStore::publish(&paths, run_id, 1, result_draft(true), &[])
            .expect("publish result");
        let result_path = paths
            .data_root
            .join(WORKER_RESULTS_DIR)
            .join(run_id)
            .join(RESULTS_DIR)
            .join("1")
            .join(RESULT_FILE);
        let before = fs::read(&result_path).expect("result before disposition update");

        let updated = WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            1,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::Accepted,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Resolved,
            },
        )
        .expect("update disposition");

        assert_eq!(updated.disposition_revision, 2);
        assert_eq!(updated.review, WorkerResultReviewDisposition::Accepted);
        assert_eq!(fs::read(&result_path).unwrap(), before);
        assert_eq!(WorkerResultStore::load(&paths, run_id, 1).unwrap(), result);
    }

    #[test]
    fn interrupted_disposition_replacement_preserves_last_committed_record() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-disposition-interrupted";
        WorkerResultStore::publish(&paths, run_id, 1, result_draft(false), &[])
            .expect("publish result");
        let revision_root = paths
            .data_root
            .join(WORKER_RESULTS_DIR)
            .join(run_id)
            .join(RESULTS_DIR)
            .join("1");
        let orphaned_temp = revision_root.join(".disposition-replace-interrupted.tmp");
        fs::write(&orphaned_temp, b"{partial").expect("orphaned replacement temp");

        let committed = WorkerResultStore::load_disposition(&paths, run_id, 1)
            .expect("load committed disposition");
        assert_eq!(committed.disposition_revision, 1);
        assert_eq!(committed.review, WorkerResultReviewDisposition::PendingReview);

        let updated = WorkerResultStore::update_disposition(
            &paths,
            run_id,
            1,
            1,
            WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Discarded,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::Resolved,
            },
        )
        .expect("replace disposition after interrupted temp write");
        assert_eq!(updated.disposition_revision, 2);
        assert_eq!(updated.review, WorkerResultReviewDisposition::Discarded);
    }

    #[test]
    fn corrupt_and_future_result_schema_fail_closed() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-schema";
        WorkerResultStore::publish(&paths, run_id, 1, result_draft(false), &[])
            .expect("publish result");
        let result_path = paths
            .data_root
            .join(WORKER_RESULTS_DIR)
            .join(run_id)
            .join(RESULTS_DIR)
            .join("1")
            .join(RESULT_FILE);
        let original = fs::read(&result_path).expect("original result bytes");

        fs::write(&result_path, b"{not-json").expect("corrupt result");
        assert!(matches!(
            WorkerResultStore::load(&paths, run_id, 1),
            Err(WorkerResultError::InvalidRecord(_))
        ));

        fs::write(&result_path, &original).expect("restore result");
        let mut future: serde_json::Value = serde_json::from_slice(&original).unwrap();
        future["schemaVersion"] = serde_json::json!(WORKER_RESULT_SCHEMA_VERSION + 1);
        fs::write(&result_path, serde_json::to_vec_pretty(&future).unwrap())
            .expect("future schema");
        assert!(matches!(
            WorkerResultStore::load(&paths, run_id, 1),
            Err(WorkerResultError::UnsupportedSchema {
                record: "worker-result",
                version: 2
            })
        ));
    }

    #[test]
    fn pending_artifact_metadata_never_fabricates_a_legacy_worker_result() {
        let (_temp, paths) = test_paths();
        let run_id = "sess-result-no-legacy";
        let pending_store = PendingArtifactStore::create(&paths, run_id).expect("pending store");
        let pending = pending_store
            .resolve_cave_relative("legacy.txt")
            .expect("pending artifact");
        fs::write(pending.pending_path(), b"pending only").expect("pending bytes");

        assert_eq!(
            WorkerResultStore::latest_published_revision(&paths, run_id).unwrap(),
            None
        );
        assert!(matches!(
            WorkerResultStore::load(&paths, run_id, 1),
            Err(WorkerResultError::ResultNotFound { revision: 1, .. })
        ));
    }

    #[test]
    fn mediated_write_provenance_is_exact_durable_and_idempotent() {
        let (temp, paths) = test_paths();
        let run_id = "sess-mediated-ledger";
        let workspace_root = temp.path().join("worker");
        let output = workspace_root.join("the_cave").join("reports").join("result.txt");
        fs::create_dir_all(output.parent().unwrap()).expect("worker cave parent");
        fs::write(&output, b"durable output").expect("worker output");
        let (sha256, byte_length) = hash_regular_file(&output).expect("output identity");
        let transaction_id = Uuid::new_v4().to_string();
        let evidence = crate::tool_loop::CommittedWriteEvidence {
            transaction_id: transaction_id.clone(),
            files: vec![crate::tool_loop::CommittedFileEvidence {
                path: output.clone(),
                before: None,
                after: crate::tool_loop::FileBaseIdentity {
                    sha256: sha256.clone(),
                    byte_length,
                    modified_at: None,
                },
            }],
        };

        let first = WorkerResultStore::append_mediated_write(
            &paths,
            run_id,
            "write_file",
            "call-1",
            "write_file",
            &workspace_root,
            &evidence,
        )
        .expect("append mediated-write provenance");
        let retry = WorkerResultStore::append_mediated_write(
            &paths,
            run_id,
            "write_file",
            "call-1",
            "write_file",
            &workspace_root,
            &evidence,
        )
        .expect("idempotent mediated-write retry");

        assert_eq!(retry, first);
        assert_eq!(first.transaction_id, transaction_id);
        assert_eq!(first.files.len(), 1);
        assert_eq!(first.files[0].logical_destination, "the_cave/reports/result.txt");
        assert_eq!(first.files[0].actual_private_path, output.to_string_lossy());
        assert_eq!(first.files[0].before, None);
        assert_eq!(first.files[0].after.sha256, sha256);
        assert_eq!(first.files[0].after.byte_length, byte_length);
        assert_eq!(
            first.files[0].classification,
            WorkerResultRetainedProvenance::MediatedWrite
        );

        let records = load_mediated_write_records(&paths, run_id).expect("reload ledger");
        assert_eq!(records, vec![first]);
    }

    #[test]
    fn ignored_mediated_cave_output_survives_publication_and_worker_cleanup() {
        let (temp, paths) = test_paths();
        let run_id = "sess-mediated-retained";
        let workspace_root = temp.path().join("worker");
        let output = workspace_root.join("the_cave").join("ignored").join("result.bin");
        fs::create_dir_all(output.parent().unwrap()).expect("worker cave parent");
        fs::write(&output, b"ignored but owned").expect("worker output");
        let (sha256, byte_length) = hash_regular_file(&output).expect("output identity");
        let evidence = crate::tool_loop::CommittedWriteEvidence {
            transaction_id: Uuid::new_v4().to_string(),
            files: vec![crate::tool_loop::CommittedFileEvidence {
                path: output.clone(),
                before: None,
                after: crate::tool_loop::FileBaseIdentity {
                    sha256,
                    byte_length,
                    modified_at: None,
                },
            }],
        };
        WorkerResultStore::append_mediated_write(
            &paths,
            run_id,
            "write_file",
            "call-retained",
            "write_file",
            &workspace_root,
            &evidence,
        )
        .expect("append mediated-write provenance");

        let retained = WorkerResultStore::retained_inputs_with_mediated_writes(
            &paths,
            run_id,
            Some(&workspace_root),
            Vec::new(),
        )
        .expect("collect precise mediated output");
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].logical_destination, "ignored/result.bin");
        assert_eq!(
            retained[0].provenance,
            WorkerResultRetainedProvenance::MediatedWrite
        );

        let published = WorkerResultStore::publish(
            &paths,
            run_id,
            1,
            result_draft(false),
            &retained,
        )
        .expect("publish mediated output");
        assert_eq!(published.retained_entries.len(), 1);
        fs::remove_dir_all(&workspace_root).expect("simulate worker cleanup");

        WorkerResultStore::preflight_retained_materialization(
            &paths,
            run_id,
            1,
            &paths.source_root,
        )
        .expect("preflight parent materialization");
        let materialized = WorkerResultStore::materialize_retained(
            &paths,
            run_id,
            1,
            &paths.source_root,
        )
        .expect("materialize retained output");
        assert_eq!(materialized, vec!["ignored/result.bin".to_string()]);
        assert_eq!(
            fs::read(paths.source_root.join("the_cave/ignored/result.bin")).unwrap(),
            b"ignored but owned"
        );
    }

    #[test]
    fn later_takeover_edit_of_known_mediated_output_is_retained_as_observed_bytes() {
        let (temp, paths) = test_paths();
        let run_id = "sess-mediated-takeover";
        let workspace_root = temp.path().join("worker");
        let output = workspace_root.join("the_cave").join("takeover.txt");
        fs::create_dir_all(output.parent().unwrap()).expect("worker cave parent");
        fs::write(&output, b"worker bytes").expect("worker output");
        let (sha256, byte_length) = hash_regular_file(&output).expect("worker identity");
        let evidence = crate::tool_loop::CommittedWriteEvidence {
            transaction_id: Uuid::new_v4().to_string(),
            files: vec![crate::tool_loop::CommittedFileEvidence {
                path: output.clone(),
                before: None,
                after: crate::tool_loop::FileBaseIdentity {
                    sha256,
                    byte_length,
                    modified_at: None,
                },
            }],
        };
        WorkerResultStore::append_mediated_write(
            &paths,
            run_id,
            "write_file",
            "call-takeover",
            "write_file",
            &workspace_root,
            &evidence,
        )
        .expect("append worker provenance");

        fs::write(&output, b"parent takeover edit").expect("takeover edit");
        let retained = WorkerResultStore::retained_inputs_with_mediated_writes(
            &paths,
            run_id,
            Some(&workspace_root),
            Vec::new(),
        )
        .expect("freeze takeover output");
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].logical_destination, "takeover.txt");
        assert_eq!(
            retained[0].provenance,
            WorkerResultRetainedProvenance::ObservedFilesystem
        );

        let published = WorkerResultStore::publish(
            &paths,
            run_id,
            1,
            result_draft(false),
            &retained,
        )
        .expect("publish takeover output");
        let retained_path = WorkerResultStore::retained_path(
            &paths,
            run_id,
            1,
            &published.retained_entries[0].retained_reference,
        )
        .expect("retained takeover bytes");
        assert_eq!(fs::read(retained_path).unwrap(), b"parent takeover edit");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected() {
        use std::os::unix::fs::symlink;

        let (_temp, paths) = test_paths();
        let store = PendingArtifactStore::create(&paths, "sess-700").expect("store");
        let outside = paths.source_root.join("outside");
        fs::create_dir_all(&outside).expect("outside dir");
        symlink(&outside, store.pending_root().join("escape")).expect("symlink");

        assert!(matches!(
            store.resolve_cave_relative(Path::new("escape/result.md")),
            Err(PendingArtifactError::ReparsePoint(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn reparse_escape_is_rejected_when_symlink_creation_is_available() {
        use std::os::windows::fs::symlink_dir;

        let (_temp, paths) = test_paths();
        let store = PendingArtifactStore::create(&paths, "sess-700").expect("store");
        let outside = paths.source_root.join("outside");
        fs::create_dir_all(&outside).expect("outside dir");
        let link = store.pending_root().join("escape");
        if symlink_dir(&outside, &link).is_err() {
            return;
        }

        assert!(matches!(
            store.resolve_cave_relative(Path::new("escape/result.md")),
            Err(PendingArtifactError::ReparsePoint(_))
        ));
    }

    /// P10 measurement bench: metadata-only projection cost (the roster and
    /// validation-identity read path) must stay bounded regardless of retained
    /// inventory size, while a full load (which re-hashes every retained byte)
    /// scales with it. Run with `cargo test --lib -- --ignored p10_measure`.
    #[test]
    #[ignore = "P10 measurement bench"]
    fn p10_measure_metadata_projection_small_vs_large_inventory() {
        use std::time::Instant;
        let (_temp, paths) = test_paths();

        let run_small = "sess-p10-result-small";
        WorkerResultStore::publish(&paths, run_small, 1, result_draft(false), &[]).unwrap();
        let started = Instant::now();
        let small = WorkerResultStore::load_metadata(&paths, run_small, 1).unwrap();
        println!("P10-MEASURE metadata_projection small_entries=0 {:?}", started.elapsed());
        assert_eq!(small.revision, 1);

        let run_large = "sess-p10-result-large";
        let sources = paths.data_root.join("p10-bench-sources");
        fs::create_dir_all(&sources).unwrap();
        let mut inputs = Vec::new();
        for index in 0..400u32 {
            let source = sources.join(format!("artifact-{index}.bin"));
            fs::write(&source, vec![(index % 251) as u8; 512]).unwrap();
            inputs.push(retained_input(
                source,
                &format!("outputs/artifact-{index}.bin"),
            ));
        }
        WorkerResultStore::publish(&paths, run_large, 1, result_draft(false), &inputs).unwrap();
        let started = Instant::now();
        let large_meta = WorkerResultStore::load_metadata(&paths, run_large, 1).unwrap();
        println!("P10-MEASURE metadata_projection large_entries=400 {:?}", started.elapsed());
        assert_eq!(large_meta.retained_entries.len(), 400);

        let started = Instant::now();
        let large_full = WorkerResultStore::load(&paths, run_large, 1).unwrap();
        println!("P10-MEASURE full_load_with_hashing large_entries=400 {:?}", started.elapsed());
        assert_eq!(large_full.retained_entries.len(), 400);
    }
}
