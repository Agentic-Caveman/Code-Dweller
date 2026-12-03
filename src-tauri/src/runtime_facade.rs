//! Dedicated-user runtime-state facade (design §10).
//!
//! The sandbox account must never see a writable real-user profile. Every
//! dedicated-user launch gets Code Dweller-controlled runtime state:
//!
//! ```text
//! TEMP/TMP:        per-execution disposable directory (created, counted,
//!                  removed after the launch; bounded size; accounted)
//! HOME/USERPROFILE/AppData facade:
//!                  workspace-owned directory tree holding authorized
//!                  runtime state only (no real-user profile content)
//! Cargo target/build output:
//!                  workspace-owned (inside the effective workspace root)
//! mutable package/tool caches:
//!                  workspace/environment-owned (never shared mutable
//!                  across workspaces; no cross-workspace leakage)
//! installed Rust/MSVC/SDK/Bun binaries:
//!                  shared read/execute only (never writable by sandbox)
//! reusable immutable package content:
//!                  shared read-only where safe
//! crash dumps:     bounded/disposable where controllable
//! ```
//!
//! No SDK/toolchain duplication per worker. No writes into the real user's
//! profile merely for compatibility. No full-profile copy.
//!
//! Runtime state is split by ownership instead of placing everything under the
//! execution owner:
//!
//! * `worker-runtime/<execution-owner>/` is disposable execution state only
//!   (`tmp/`, HOME/USERPROFILE/AppData, crash dumps);
//! * `workspace-runtime-cache/<workspace-id>/<incarnation>/` is durable mutable
//!   package/tool cache state shared by members of that exact workspace
//!   incarnation and isolated from every other workspace incarnation.
//!
//! Removing an execution facade therefore never removes workspace/environment
//! caches. Crash reconciliation reaps only abandoned per-execution trees; the
//! workspace cache follows the durable workspace lifecycle and sandbox
//! uninstall path.

use std::path::{Path, PathBuf};

/// Typed fail-closed facade outcomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RuntimeFacadeError {
    /// Facade root could not be created or verified.
    SetupFailed(String),
    /// A configured admission/reconciliation limit (size/count/age) was exceeded.
    LimitExceeded(String),
    /// A facade path escapes the facade root (traversal/reparse).
    EscapeRefused(String),
    /// Cleanup failed; the leftover stays recorded for reconciliation.
    CleanupFailed(String),
}

impl std::fmt::Display for RuntimeFacadeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SetupFailed(detail) => write!(f, "runtime facade setup failed: {detail}"),
            Self::LimitExceeded(detail) => write!(f, "runtime facade limit exceeded: {detail}"),
            Self::EscapeRefused(detail) => {
                write!(f, "runtime facade path escape refused: {detail}")
            }
            Self::CleanupFailed(detail) => {
                write!(f, "runtime facade cleanup failed: {detail}")
            }
        }
    }
}

/// Admission/reconciliation limits. These are monitored bounds, not hard disk quotas.
pub(crate) const FACADE_MAX_BYTES_PER_HOST: u64 = 16 * 1024 * 1024 * 1024; // 16 GiB
pub(crate) const FACADE_MAX_EXECUTIONS_PER_HOST: usize = 64;
/// Stale-tree reap age for crashed launches.
pub(crate) const FACADE_STALE_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

const FACADE_ROOT_DIR: &str = "worker-runtime";
pub(crate) const WORKSPACE_CACHE_ROOT_DIR: &str = "workspace-runtime-cache";
// MSVC link.exe 14.43 is not long-path-aware and fails once the resolved
// output path reaches the classic MAX_PATH boundary. Keep Cargo build output
// under the same workspace/incarnation-owned cache, but use a deliberately
// compact leaf so Cargo's own debug/build/<crate>-<hash>/... nesting retains
// enough path budget. This changes no cache ownership or authority boundary.
const CARGO_TARGET_CACHE_DIR: &str = "t";

/// Per-execution facade layout. All paths are inside the facade root.
pub(crate) struct ExecutionRuntimeFacade {
    /// `worker-runtime/<owner-id>/`
    pub execution_dir: PathBuf,
    /// `.../tmp/` — TEMP/TMP.
    pub temp_dir: PathBuf,
    /// `.../home/` — USERPROFILE/HOME facade root.
    pub home_dir: PathBuf,
    /// `.../home/AppData/Roaming`, `.../home/AppData/Local`.
    pub appdata_roaming: PathBuf,
    pub appdata_local: PathBuf,
    /// Durable `workspace-runtime-cache/<workspace-id>/<incarnation>/`.
    /// This is deliberately outside `execution_dir` so removing execution
    /// scratch cannot destroy mutable workspace/environment cache state.
    pub cache_dir: PathBuf,
    pub cargo_home: PathBuf,
    pub rustup_home: PathBuf,
    /// Workspace-owned Cargo build output. Shared members reuse the same
    /// physical target tree; it is never execution scratch.
    pub cargo_target_dir: PathBuf,
}

impl ExecutionRuntimeFacade {
    /// Environment overrides routing the target away from every real-user
    /// runtime path. Returned as `(key, value)` pairs the caller merges
    /// into the spawn env (facade wins over caller-supplied values for
    /// exactly these keys — never the reverse).
    pub(crate) fn env_overrides(&self) -> Vec<(String, String)> {
        let home = self.home_dir.to_string_lossy().to_string();
        let temp = self.temp_dir.to_string_lossy().to_string();
        let appdata_roaming = self.appdata_roaming.to_string_lossy().to_string();
        let appdata_local = self.appdata_local.to_string_lossy().to_string();
        vec![
            ("TEMP".to_string(), temp.clone()),
            ("TMP".to_string(), temp),
            ("HOME".to_string(), home.clone()),
            ("USERPROFILE".to_string(), home.clone()),
            ("HOMEDRIVE".to_string(), String::new()),
            ("HOMEPATH".to_string(), String::new()),
            ("APPDATA".to_string(), appdata_roaming),
            ("LOCALAPPDATA".to_string(), appdata_local.clone()),
            // Cargo/rustup homes route into the workspace-owned cache so
            // registry caches never leak across workspaces and never touch
            // the real-user profile.
            (
                "CARGO_HOME".to_string(),
                self.cargo_home.to_string_lossy().to_string(),
            ),
            (
                "CARGO_TARGET_DIR".to_string(),
                self.cargo_target_dir.to_string_lossy().to_string(),
            ),
            (
                "RUSTUP_HOME".to_string(),
                self.rustup_home.to_string_lossy().to_string(),
            ),
            // Bun/npm caches route here. Bun 1.4 uses
            // BUN_INSTALL_CACHE_DIR; BUN_INSTALL_CACHE is not a recognized
            // cache override and must not be relied on.
            (
                "BUN_INSTALL_CACHE_DIR".to_string(),
                self.cache_dir.join("bun").to_string_lossy().to_string(),
            ),
            (
                "npm_config_cache".to_string(),
                self.cache_dir.join("npm").to_string_lossy().to_string(),
            ),
            // Crash dumps: disposable and inside the facade; aggregate host
            // admission/reconciliation limits account for retained state.
            (
                "LOCALDUMP_DIR".to_string(),
                self.temp_dir.join("dumps").to_string_lossy().to_string(),
            ),
            // Toolchain discovery stays read-only: these vars are NOT
            // overridden here — the host's machine-wide values (Program
            // Files, SDK roots) pass through the existing allowlist and the
            // sandbox holds no writable authority over them.
            (
                "FACADE_CACHE_DIR".to_string(),
                appdata_local,
            ),
        ]
    }
}

/// Validate an owner id for safe use as a single path component.
fn validate_path_component(label: &str, value: &str) -> Result<(), RuntimeFacadeError> {
    if value.trim().is_empty() || value.len() > 128 {
        return Err(RuntimeFacadeError::SetupFailed(
            format!("runtime facade {label} is empty or too long"),
        ));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(RuntimeFacadeError::SetupFailed(
            format!("runtime facade {label} has unsafe characters"),
        ));
    }
    Ok(())
}

fn validate_owner_id(owner_id: &str) -> Result<(), RuntimeFacadeError> {
    validate_path_component("owner id", owner_id)
}

fn workspace_cache_dir(
    data_root: &Path,
    workspace_id: &str,
    workspace_incarnation: &str,
) -> Result<PathBuf, RuntimeFacadeError> {
    validate_path_component("workspace id", workspace_id)?;
    validate_path_component("workspace incarnation", workspace_incarnation)?;
    Ok(data_root
        .join(WORKSPACE_CACHE_ROOT_DIR)
        .join(workspace_id)
        .join(workspace_incarnation))
}

#[cfg(windows)]
fn runtime_metadata_is_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn runtime_metadata_is_reparse(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn verify_real_directory_metadata(
    path: &Path,
    label: &str,
    metadata: &std::fs::Metadata,
) -> Result<(), RuntimeFacadeError> {
    if !metadata.is_dir() || runtime_metadata_is_reparse(metadata) {
        return Err(RuntimeFacadeError::EscapeRefused(format!(
            "{label} is not a real non-reparse directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn verify_real_directory(path: &Path, label: &str) -> Result<(), RuntimeFacadeError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        RuntimeFacadeError::SetupFailed(format!("inspect {label} {}: {error}", path.display()))
    })?;
    verify_real_directory_metadata(path, label, &metadata)
}

fn ensure_owned_child_directory(
    parent: &Path,
    component: &str,
    label: &str,
) -> Result<PathBuf, RuntimeFacadeError> {
    verify_real_directory(parent, "owned parent directory")?;
    let parent_identity =
        crate::worker_filesystem::directory_instance_identity(parent).map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!(
                "capture owned parent identity {}: {}",
                parent.display(),
                error.detail()
            ))
        })?;
    let child = parent.join(component);
    match std::fs::symlink_metadata(&child) {
        Ok(_) => verify_real_directory(&child, label)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&child).map_err(|error| {
                RuntimeFacadeError::SetupFailed(format!(
                    "create {label} {}: {error}",
                    child.display()
                ))
            })?;
            verify_real_directory(&child, label)?;
        }
        Err(error) => {
            return Err(RuntimeFacadeError::SetupFailed(format!(
                "inspect {label} {}: {error}",
                child.display()
            )))
        }
    }
    let live_parent_identity =
        crate::worker_filesystem::directory_instance_identity(parent).map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!(
                "revalidate owned parent identity {}: {}",
                parent.display(),
                error.detail()
            ))
        })?;
    if live_parent_identity != parent_identity {
        return Err(RuntimeFacadeError::EscapeRefused(format!(
            "owned parent directory changed while creating {label}: {}",
            parent.display()
        )));
    }
    let canonical_parent = parent.canonicalize().map_err(|error| {
        RuntimeFacadeError::SetupFailed(format!(
            "canonicalize owned parent {}: {error}",
            parent.display()
        ))
    })?;
    let canonical_child = child.canonicalize().map_err(|error| {
        RuntimeFacadeError::SetupFailed(format!(
            "canonicalize {label} {}: {error}",
            child.display()
        ))
    })?;
    if !canonical_child.starts_with(&canonical_parent) {
        return Err(RuntimeFacadeError::EscapeRefused(format!(
            "{label} escaped its owned parent: {}",
            child.display()
        )));
    }
    Ok(child)
}

fn create_fresh_owned_child_directory(
    parent: &Path,
    component: &str,
    label: &str,
) -> Result<PathBuf, RuntimeFacadeError> {
    verify_real_directory(parent, "owned parent directory")?;
    let child = parent.join(component);
    match std::fs::symlink_metadata(&child) {
        Ok(_) => {
            return Err(RuntimeFacadeError::SetupFailed(format!(
                "{label} already exists: {}",
                child.display()
            )))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(RuntimeFacadeError::SetupFailed(format!(
                "inspect {label} {}: {error}",
                child.display()
            )))
        }
    }
    let parent_identity =
        crate::worker_filesystem::directory_instance_identity(parent).map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!(
                "capture owned parent identity {}: {}",
                parent.display(),
                error.detail()
            ))
        })?;
    std::fs::create_dir(&child).map_err(|error| {
        RuntimeFacadeError::SetupFailed(format!("create {label} {}: {error}", child.display()))
    })?;
    verify_real_directory(&child, label)?;
    let live_parent_identity =
        crate::worker_filesystem::directory_instance_identity(parent).map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!(
                "revalidate owned parent identity {}: {}",
                parent.display(),
                error.detail()
            ))
        })?;
    if live_parent_identity != parent_identity {
        return Err(RuntimeFacadeError::EscapeRefused(format!(
            "owned parent directory changed while creating {label}: {}",
            parent.display()
        )));
    }
    Ok(child)
}

pub(crate) fn workspace_cache_dir_for_ref(
    data_root: &Path,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> Result<PathBuf, RuntimeFacadeError> {
    workspace_cache_dir(data_root, &workspace.workspace_id, &workspace.incarnation)
}

/// Ensure the durable mutable cache tree exists for one exact workspace
/// incarnation. This runs before containment ACL reconciliation so the cache
/// capability can be part of the durable workspace identity rather than a
/// per-execution afterthought.
pub(crate) fn ensure_workspace_cache(
    data_root: &Path,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> Result<PathBuf, RuntimeFacadeError> {
    verify_real_directory(data_root, "Code Dweller data root")?;
    let cache_root =
        ensure_owned_child_directory(data_root, WORKSPACE_CACHE_ROOT_DIR, "workspace cache root")?;
    let workspace_root = ensure_owned_child_directory(
        &cache_root,
        &workspace.workspace_id,
        "workspace cache identity",
    )?;
    let cache_dir = ensure_owned_child_directory(
        &workspace_root,
        &workspace.incarnation,
        "workspace cache incarnation",
    )?;
    for component in ["cargo", CARGO_TARGET_CACHE_DIR, "rustup", "bun", "npm"] {
        let _ = ensure_owned_child_directory(&cache_dir, component, "workspace cache component")?;
    }
    Ok(cache_dir)
}

/// Create the per-execution facade tree. Fails closed on configured limit pressure or
/// any filesystem error; never falls back to real-user runtime paths.
pub(crate) fn create_execution_facade(
    data_root: &Path,
    owner_id: &str,
    workspace_id: &str,
    workspace_incarnation: &str,
) -> Result<ExecutionRuntimeFacade, RuntimeFacadeError> {
    validate_owner_id(owner_id)?;
    let cache_dir = ensure_workspace_cache(
        data_root,
        &crate::workspace_assignment::WorkspaceRef {
            workspace_id: workspace_id.to_string(),
            incarnation: workspace_incarnation.to_string(),
        },
    )?;
    // Quota is enforced for the N+1st facade: count existing executions
    // first and refuse when admitting one more would exceed the host max.
    enforce_host_limits_for_new_facade(data_root)?;
    verify_real_directory(data_root, "Code Dweller data root")?;
    let runtime_root =
        ensure_owned_child_directory(data_root, FACADE_ROOT_DIR, "execution facade root")?;
    let execution_dir =
        create_fresh_owned_child_directory(&runtime_root, owner_id, "facade execution dir")?;
    let temp_dir = ensure_owned_child_directory(&execution_dir, "tmp", "facade temp dir")?;
    let home_dir = ensure_owned_child_directory(&execution_dir, "home", "facade home dir")?;
    let appdata = ensure_owned_child_directory(&home_dir, "AppData", "facade AppData dir")?;
    let appdata_roaming =
        ensure_owned_child_directory(&appdata, "Roaming", "facade roaming AppData dir")?;
    let appdata_local =
        ensure_owned_child_directory(&appdata, "Local", "facade local AppData dir")?;
    let cargo_home = cache_dir.join("cargo");
    let rustup_home = cache_dir.join("rustup");
    let cargo_target_dir = cache_dir.join(CARGO_TARGET_CACHE_DIR);
    let _ = ensure_owned_child_directory(&temp_dir, "dumps", "facade crash-dump dir")?;
    // Verify containment: every facade path must stay inside the facade
    // root (lexical + canonical check where possible).
    let facade = ExecutionRuntimeFacade {
        execution_dir,
        temp_dir,
        home_dir,
        appdata_roaming,
        appdata_local,
        cache_dir,
        cargo_home,
        rustup_home,
        cargo_target_dir,
    };
    verify_facade_containment(data_root, &facade)?;
    Ok(facade)
}

fn verify_facade_containment(
    data_root: &Path,
    facade: &ExecutionRuntimeFacade,
) -> Result<(), RuntimeFacadeError> {
    let root = data_root.join(FACADE_ROOT_DIR);
    for path in [
        &facade.execution_dir,
        &facade.temp_dir,
        &facade.home_dir,
        &facade.appdata_roaming,
        &facade.appdata_local,
    ] {
        if !path.starts_with(&root) {
            return Err(RuntimeFacadeError::EscapeRefused(format!(
                "facade path escapes root: {}",
                path.display()
            )));
        }
    }
    let cache_root = data_root.join(WORKSPACE_CACHE_ROOT_DIR);
    for path in [
        &facade.cache_dir,
        &facade.cargo_home,
        &facade.rustup_home,
        &facade.cargo_target_dir,
    ] {
        if !path.starts_with(&cache_root) {
            return Err(RuntimeFacadeError::EscapeRefused(format!(
                "workspace cache path escapes root: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn facade_root(data_root: &Path) -> PathBuf {
    data_root.join(FACADE_ROOT_DIR)
}

/// Host-level admission limits: bounded execution count; total size accounting is
/// best-effort (a size walk that fails closed on unreadable trees by
/// refusing new facades rather than over-admitting). Counts the new facade
/// being admitted: `existing_count + 1 > MAX` refuses.
fn enforce_host_limits_for_new_facade(data_root: &Path) -> Result<(), RuntimeFacadeError> {
    enforce_host_limits(data_root, 1)
}

fn enforce_host_limits(data_root: &Path, admitting: usize) -> Result<(), RuntimeFacadeError> {
    let root = facade_root(data_root);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(RuntimeFacadeError::SetupFailed(format!(
                "facade root read failed: {error}"
            )))
        }
    };
    let mut count = admitting;
    let mut total_bytes = 0u64;
    if count > FACADE_MAX_EXECUTIONS_PER_HOST {
        return Err(RuntimeFacadeError::LimitExceeded(format!(
            "facade execution count exceeds {}",
            FACADE_MAX_EXECUTIONS_PER_HOST
        )));
    }
    for entry in entries {
        let entry = entry.map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!("facade root entry failed: {error}"))
        })?;
        count += 1;
        if count > FACADE_MAX_EXECUTIONS_PER_HOST {
            return Err(RuntimeFacadeError::LimitExceeded(format!(
                "facade execution count exceeds {}",
                FACADE_MAX_EXECUTIONS_PER_HOST
            )));
        }
        total_bytes = total_bytes.saturating_add(dir_size(entry.path())?);
        if total_bytes > FACADE_MAX_BYTES_PER_HOST {
            return Err(RuntimeFacadeError::LimitExceeded(format!(
                "facade host storage exceeds {} bytes",
                FACADE_MAX_BYTES_PER_HOST
            )));
        }
    }
    Ok(())
}

fn dir_size(path: PathBuf) -> Result<u64, RuntimeFacadeError> {
    let mut total = 0u64;
    let mut stack = vec![path];
    // Bounded walk: 100k entries max; abort by saturating (caller treats
    // saturation past the configured host limit as refusal, never as success-with-undercount).
    let mut visited = 0usize;
    while let Some(next) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            return Ok(u64::MAX);
        }
        let metadata = match std::fs::symlink_metadata(&next) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(RuntimeFacadeError::SetupFailed(format!(
                    "runtime storage accounting could not inspect {}: {error}",
                    next.display()
                )))
            }
        };
        if metadata.is_symlink() {
            continue;
        }
        if metadata.is_file() {
            total = total.saturating_add(metadata.len());
            continue;
        }
        if metadata.is_dir() {
            let entries = match std::fs::read_dir(&next) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(RuntimeFacadeError::SetupFailed(format!(
                        "runtime storage accounting could not enumerate {}: {error}",
                        next.display()
                    )))
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(RuntimeFacadeError::SetupFailed(format!(
                            "runtime storage accounting could not read an entry in {}: {error}",
                            next.display()
                        )))
                    }
                };
                stack.push(entry.path());
            }
        }
    }
    Ok(total)
}

/// Remove the per-execution facade tree. Best-effort full removal; any
/// failure is a durable `CleanupFailed` (caller records it for startup
/// reconciliation) — never silent, never a fallback to leaving real-user
/// state behind (there is none: the facade IS the only runtime state).
pub(crate) fn remove_execution_facade(
    facade: &ExecutionRuntimeFacade,
) -> Result<(), RuntimeFacadeError> {
    let Some(runtime_root) = facade.execution_dir.parent() else {
        return Err(RuntimeFacadeError::CleanupFailed(
            "facade execution dir has no owned runtime parent".to_string(),
        ));
    };
    remove_owned_tree_under(runtime_root, &facade.execution_dir, "execution facade")
}

pub(crate) fn remove_execution_facade_by_owner(
    data_root: &Path,
    owner_id: &str,
) -> Result<(), RuntimeFacadeError> {
    validate_owner_id(owner_id)?;
    let runtime_root = facade_root(data_root);
    let execution_dir = runtime_root.join(owner_id);
    remove_owned_tree_under(&runtime_root, &execution_dir, "execution facade")
}

fn remove_owned_tree_under(
    owned_parent: &Path,
    target: &Path,
    label: &str,
) -> Result<(), RuntimeFacadeError> {
    let target_metadata = match std::fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(RuntimeFacadeError::CleanupFailed(format!(
                "inspect {label} {}: {error}",
                target.display()
            )))
        }
    };
    if !owned_parent.exists() {
        return Err(RuntimeFacadeError::CleanupFailed(format!(
            "{label} exists after its owned parent disappeared: {}",
            target.display()
        )));
    }
    verify_real_directory(owned_parent, "owned cleanup parent").map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "refuse {label} cleanup under untrusted parent {}: {error}",
            owned_parent.display()
        ))
    })?;
    if !target_metadata.is_dir()
        || crate::worker_filesystem::is_reparse_point(target)
            .map_err(|error| {
                RuntimeFacadeError::CleanupFailed(format!(
                    "inspect {label} reparse state {}: {}",
                    target.display(),
                    error.detail()
                ))
            })?
    {
        return Err(RuntimeFacadeError::CleanupFailed(format!(
            "{label} target is not a real non-reparse directory: {}",
            target.display()
        )));
    }
    let canonical_parent = owned_parent.canonicalize().map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "canonicalize owned cleanup parent {}: {error}",
            owned_parent.display()
        ))
    })?;
    let canonical_target = target.canonicalize().map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "canonicalize {label} target {}: {error}",
            target.display()
        ))
    })?;
    if !canonical_target.starts_with(&canonical_parent) || canonical_target == canonical_parent {
        return Err(RuntimeFacadeError::CleanupFailed(format!(
            "{label} target escaped or equals its owned parent: {}",
            target.display()
        )));
    }
    crate::worker_filesystem::remove_tree_no_follow(target).map_err(|failure| {
        RuntimeFacadeError::CleanupFailed(format!(
            "{label} remove failed for {}: {}",
            target.display(),
            failure.detail()
        ))
    })
}

pub(crate) fn validate_runtime_root_for_uninstall(
    data_root: &Path,
    target: &Path,
) -> Result<(), RuntimeFacadeError> {
    verify_real_directory(data_root, "Code Dweller data root")?;
    let allowed_facade = facade_root(data_root);
    let allowed_cache = data_root.join(WORKSPACE_CACHE_ROOT_DIR);
    if target != allowed_facade && target != allowed_cache {
        return Err(RuntimeFacadeError::CleanupFailed(format!(
            "sandbox uninstall runtime path is not a recognized Code Dweller-owned root: {}",
            target.display()
        )));
    }
    match std::fs::symlink_metadata(target) {
        Ok(_) => verify_real_directory(target, "sandbox uninstall runtime root")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(RuntimeFacadeError::CleanupFailed(format!(
                "inspect sandbox uninstall runtime root {}: {error}",
                target.display()
            )))
        }
    }
    let canonical_data = data_root.canonicalize().map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "canonicalize Code Dweller data root {}: {error}",
            data_root.display()
        ))
    })?;
    let canonical_target = target.canonicalize().map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "canonicalize sandbox uninstall runtime root {}: {error}",
            target.display()
        ))
    })?;
    if canonical_target.parent() != Some(canonical_data.as_path()) {
        return Err(RuntimeFacadeError::CleanupFailed(format!(
            "sandbox uninstall runtime root is not the direct owned child recorded by Code Dweller: {}",
            target.display()
        )));
    }
    Ok(())
}

pub(crate) fn remove_runtime_root_for_uninstall(
    data_root: &Path,
    target: &Path,
) -> Result<(), RuntimeFacadeError> {
    validate_runtime_root_for_uninstall(data_root, target)?;
    remove_owned_tree_under(data_root, target, "sandbox uninstall runtime root")
}

/// Remove mutable cache state owned by one exact workspace incarnation. The
/// cache root is Code Dweller-owned state under the data root, never user
/// source. Callers must invoke this only after durable workspace lifecycle
/// state says the incarnation is no longer live.
pub(crate) fn remove_workspace_cache(
    data_root: &Path,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> Result<(), RuntimeFacadeError> {
    let path = workspace_cache_dir_for_ref(data_root, workspace)?;
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(RuntimeFacadeError::CleanupFailed(format!(
                "inspect workspace cache incarnation {}: {error}",
                path.display()
            )))
        }
    }
    let workspace_parent = path.parent().ok_or_else(|| {
        RuntimeFacadeError::CleanupFailed(
            "workspace cache incarnation has no workspace parent".to_string(),
        )
    })?;
    let cache_root = workspace_parent.parent().ok_or_else(|| {
        RuntimeFacadeError::CleanupFailed("workspace cache has no owned root".to_string())
    })?;
    verify_real_directory(data_root, "Code Dweller data root").map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "workspace cache cleanup data root is untrusted: {error}"
        ))
    })?;
    verify_real_directory(cache_root, "workspace cache root").map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "workspace cache cleanup root is untrusted: {error}"
        ))
    })?;
    verify_real_directory(workspace_parent, "workspace cache identity").map_err(|error| {
        RuntimeFacadeError::CleanupFailed(format!(
            "workspace cache identity is untrusted: {error}"
        ))
    })?;
    remove_owned_tree_under(workspace_parent, &path, "workspace cache incarnation")?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

/// Startup-only, after execution owners and disabled containment grants have
/// been reconciled. Reclaim empty cache trees (including orphan incarnations)
/// without removing any file, link, or directory carrying durable ACL state.
pub(crate) fn reap_empty_workspace_caches_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<usize, String> {
    if crate::execution_containment::read_settings(paths)?.enabled
        || crate::worker_execution::has_unresolved_quarantined_owner_evidence(paths)? {
        return Ok(0);
    }
    fn empty_dirs(root: &Path, dirs: &mut Vec<PathBuf>) -> Result<bool, String> {
        let metadata = std::fs::symlink_metadata(root).map_err(|error| error.to_string())?;
        if !metadata.is_dir() || runtime_metadata_is_reparse(&metadata) { return Ok(false); }
        for child in std::fs::read_dir(root).map_err(|error| error.to_string())? {
            let child = child.map_err(|error| error.to_string())?;
            if !empty_dirs(&child.path(), dirs)? { return Ok(false); }
        }
        dirs.push(root.to_path_buf());
        Ok(true)
    }
    // Durable SID records can remain after a failed disabled-mode contraction.
    // Defer the sweep while any such evidence remains, never guess at its ACLs.
    for name in ["worker-containment", "workspace-source-capabilities"] {
        let root = paths.data_root.join(name);
        match std::fs::symlink_metadata(&root) {
            Ok(_) => if !empty_dirs(&root, &mut Vec::new())? { return Ok(0); },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.to_string()),
        }
    }
    let mut removed = 0;
    for cache in workspace_cache_roots_for_resource_accounting(&paths.data_root)? {
        if crate::sandbox_account::sandbox_ordinary_access_overlaps_path(&paths.data_root, &cache)? { continue; }
        let mut dirs = Vec::new();
        if !empty_dirs(&cache, &mut dirs)? { continue; }
        // remove_dir is non-recursive and fails if a late writer adds bytes.
        // No recursive deletion is used for this maintenance operation.
        for dir in dirs {
            verify_real_directory(&dir, "empty workspace cache").map_err(|error| error.to_string())?;
            std::fs::remove_dir(&dir).map_err(|error| format!("remove empty workspace cache {}: {error}", dir.display()))?;
        }
        if let Some(parent) = cache.parent() { let _ = std::fs::remove_dir(parent); }
        removed += 1;
    }
    Ok(removed)
}

/// Enumerate exact workspace/environment cache roots for managed-storage
/// accounting. The scan never follows reparse/symlink entries. Suspicious
/// entries fail closed instead of being silently omitted from accounting.
pub(crate) fn workspace_cache_roots_for_resource_accounting(
    data_root: &Path,
) -> Result<Vec<PathBuf>, String> {
    let root = data_root.join(WORKSPACE_CACHE_ROOT_DIR);
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) => verify_real_directory_metadata(
            &root,
            "workspace runtime cache root",
            &metadata,
        )
        .map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "inspect workspace runtime cache root {}: {error}",
                root.display()
            ))
        }
    }
    let workspace_entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "read workspace runtime cache root {}: {error}",
                root.display()
            ))
        }
    };
    let mut roots = Vec::new();
    for workspace_entry in workspace_entries {
        let workspace_entry = match workspace_entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "read workspace runtime cache entry {}: {error}",
                    root.display()
                ))
            }
        };
        let workspace_meta = match std::fs::symlink_metadata(workspace_entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "inspect workspace runtime cache identity {}: {error}",
                    workspace_entry.path().display()
                ))
            }
        };
        if !workspace_meta.is_dir() || runtime_metadata_is_reparse(&workspace_meta) {
            return Err(format!(
                "workspace runtime cache identity is not a real directory: {}",
                workspace_entry.path().display()
            ));
        }
        let incarnation_entries = match std::fs::read_dir(workspace_entry.path()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "enumerate workspace runtime cache identity {}: {error}",
                    workspace_entry.path().display()
                ))
            }
        };
        for incarnation_entry in incarnation_entries {
            let incarnation_entry = match incarnation_entry {
                Ok(entry) => entry,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "read workspace runtime cache incarnation {}: {error}",
                        workspace_entry.path().display()
                    ))
                }
            };
            let metadata = match std::fs::symlink_metadata(incarnation_entry.path()) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "inspect workspace runtime cache incarnation {}: {error}",
                        incarnation_entry.path().display()
                    ))
                }
            };
            if !metadata.is_dir() || runtime_metadata_is_reparse(&metadata) {
                return Err(format!(
                    "workspace runtime cache incarnation is not a real directory: {}",
                    incarnation_entry.path().display()
                ));
            }
            roots.push(incarnation_entry.path());
        }
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

pub(crate) fn execution_facade_roots_for_resource_accounting(
    data_root: &Path,
) -> Result<Vec<PathBuf>, String> {
    let root = facade_root(data_root);
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) => verify_real_directory_metadata(&root, "execution facade root", &metadata)
            .map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "inspect execution facade root {}: {error}",
                root.display()
            ))
        }
    }
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "read execution facade root {}: {error}",
                root.display()
            ))
        }
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "read execution facade entry {}: {error}",
                    root.display()
                ))
            }
        };
        let metadata = match std::fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "inspect execution facade {}: {error}",
                    entry.path().display()
                ))
            }
        };
        if !metadata.is_dir() || runtime_metadata_is_reparse(&metadata) {
            return Err(format!(
                "execution facade entry is not a real directory: {}",
                entry.path().display()
            ));
        }
        roots.push(entry.path());
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// Startup reconciliation: reap stale per-execution trees older than
/// `FACADE_STALE_AGE`. Returns `(reaped, retained, failed)` counts.
/// Retained trees are younger than the age bound; failed trees stay
/// recorded via the returned paths for the next pass.
pub(crate) fn reap_stale_facades(data_root: &Path) -> (usize, usize, Vec<PathBuf>) {
    let root = facade_root(data_root);
    if root.exists() && verify_real_directory(&root, "execution facade root").is_err() {
        return (0, 1, vec![root]);
    }
    let Ok(entries) = std::fs::read_dir(&root) else {
        return (0, 0, Vec::new());
    };
    let mut reaped = 0usize;
    let mut retained = 0usize;
    let mut failed = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if crate::sandbox_account::sandbox_ordinary_access_has_record_for_path(data_root, &path)
            .unwrap_or(true)
        {
            retained += 1;
            continue;
        }
        if crate::worker_filesystem::is_reparse_point(&path).unwrap_or(true) {
            retained += 1;
            failed.push(path);
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map(|modified| {
                modified
                    .elapsed()
                    .unwrap_or(std::time::Duration::ZERO)
                    > FACADE_STALE_AGE
            })
            .unwrap_or(true);
        if !stale {
            retained += 1;
            continue;
        }
        match crate::worker_filesystem::remove_tree_no_follow(&path) {
            Ok(()) | Err(crate::worker_filesystem::RemovalFailure::NotFound) => reaped += 1,
            Err(_) => {
                retained += 1;
                failed.push(path);
            }
        }
    }
    (reaped, retained, failed)
}

/// Merge facade overrides into a spawn env: facade keys ALWAYS win over
/// caller-supplied values for the routed runtime keys (TEMP/TMP/HOME/
/// USERPROFILE/APPDATA/LOCALAPPDATA/HOMEDRIVE/HOMEPATH/CARGO_HOME/
/// RUSTUP_HOME/caches). All other caller keys pass through. This is what
/// prevents a caller from accidentally (or maliciously) routing the
/// sandbox back into the real-user profile.
pub(crate) fn apply_facade_env(
    mut envs: Vec<(String, String)>,
    facade: &ExecutionRuntimeFacade,
) -> Vec<(String, String)> {
    const ROUTED_KEYS: &[&str] = &[
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "RUSTUP_HOME",
        "BUN_INSTALL_CACHE",
        "BUN_INSTALL_CACHE_DIR",
        "npm_config_cache",
        "LOCALDUMP_DIR",
        "FACADE_CACHE_DIR",
    ];
    envs.retain(|(key, _)| {
        !ROUTED_KEYS
            .iter()
            .any(|routed| key.eq_ignore_ascii_case(routed))
    });
    envs.extend(facade.env_overrides());
    envs
}

/// Production Git compatibility is process-local and exact-checkout only.
/// Every caller-supplied `GIT_*` variable is discarded before the narrow set
/// below is installed. This is intentionally stronger than filtering only
/// `GIT_CONFIG_*`: `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`,
/// `GIT_INDEX_FILE`, object-directory variables, namespaces, exec-path, and
/// `GIT_CONFIG_PARAMETERS` can all retarget repository/helper/config authority
/// without appearing in argv. HOME remains the disposable execution facade,
/// and system/global config are suppressed for this process; no persistent Git
/// configuration is read or written to make a workspace trusted.
pub(crate) fn apply_git_compat_env(
    mut envs: Vec<(String, String)>,
    checkout_root: &Path,
) -> Result<Vec<(String, String)>, RuntimeFacadeError> {
    let checkout = crate::paths::strip_windows_verbatim_prefix(checkout_root.to_path_buf())
        .canonicalize()
        .map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!(
                "canonicalize exact Git checkout {}: {error}",
                checkout_root.display()
            ))
        })?;
    let checkout = crate::paths::strip_windows_verbatim_prefix(checkout)
        .to_string_lossy()
        .to_string();
    envs.retain(|(key, _)| {
        let upper = key.to_ascii_uppercase();
        !upper.starts_with("GIT_") && upper != "GCM_INTERACTIVE"
    });
    envs.extend([
        (
            "GIT_CONFIG_COUNT".to_string(),
            if cfg!(windows) { "5" } else { "4" }.to_string(),
        ),
        ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
        ("GIT_CONFIG_VALUE_0".to_string(), checkout),
        ("GIT_CONFIG_KEY_1".to_string(), "gc.auto".to_string()),
        ("GIT_CONFIG_VALUE_1".to_string(), "0".to_string()),
        (
            "GIT_CONFIG_KEY_2".to_string(),
            "maintenance.auto".to_string(),
        ),
        ("GIT_CONFIG_VALUE_2".to_string(), "0".to_string()),
        ("GIT_CONFIG_KEY_3".to_string(), "core.fsmonitor".to_string()),
        ("GIT_CONFIG_VALUE_3".to_string(), "false".to_string()),
        ("GIT_CONFIG_GLOBAL".to_string(), "NUL".to_string()),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("GIT_PAGER".to_string(), "cat".to_string()),
        ("GIT_EDITOR".to_string(), "false".to_string()),
        ("GIT_MERGE_AUTOEDIT".to_string(), "no".to_string()),
        ("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string()),
        ("GCM_INTERACTIVE".to_string(), "Never".to_string()),
    ]);
    #[cfg(windows)]
    envs.extend([
        // Windows Git's Schannel TLS backend can fail AcquireCredentialsHandle
        // with SEC_E_NO_CREDENTIALS under a restricted worker token even for
        // anonymous public HTTPS remotes. Git for Windows also ships OpenSSL.
        // Select that backend only for this strict child process; certificate
        // verification remains enabled. Do not change the user's Git config,
        // remove process-token restrictions, or retry an already-started fetch.
        ("GIT_CONFIG_KEY_4".to_string(), "http.sslBackend".to_string()),
        ("GIT_CONFIG_VALUE_4".to_string(), "openssl".to_string()),
    ]);
    Ok(envs)
}

/// Resolve the repository worktree top-level that Git itself treats as the
/// safe.directory identity. A selected project scope may be nested below that
/// top-level; using the selected folder would still trigger Git ownership
/// refusal. Non-Git workspaces retain their exact canonical workspace root.
pub(crate) fn git_safe_directory_root(
    workspace_root: &Path,
) -> Result<PathBuf, RuntimeFacadeError> {
    let canonical = workspace_root.canonicalize().map_err(|error| {
        RuntimeFacadeError::SetupFailed(format!(
            "canonicalize Git workspace {}: {error}",
            workspace_root.display()
        ))
    })?;
    let binding = crate::worker_workspace::resolve_run_target_binding(
        &canonical.to_string_lossy(),
        None,
    );
    if let Ok(binding) = binding {
        if let Some(repository_root) = binding.repository_root {
            return Ok(PathBuf::from(repository_root));
        }
    }
    Ok(crate::paths::strip_windows_verbatim_prefix(canonical))
}

#[cfg(test)]
mod tests {
    use super::{
        apply_facade_env, apply_git_compat_env, create_execution_facade, git_safe_directory_root,
        dir_size, ensure_workspace_cache, reap_empty_workspace_caches_after_restart, reap_stale_facades, remove_execution_facade, validate_owner_id,
        FACADE_MAX_EXECUTIONS_PER_HOST,
    };

    fn temp_data_root(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cd-facade-{label}-{nanos}"));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn create_test_facade(
        root: &std::path::Path,
        owner: &str,
        workspace: &str,
    ) -> super::ExecutionRuntimeFacade {
        create_execution_facade(root, owner, workspace, "inc-test-1").expect("facade builds")
    }

    #[test]
    fn facade_creates_workspace_owned_tree() {
        let root = temp_data_root("create");
        let facade = create_test_facade(&root, "owner-1", "ws-test-1");
        assert!(facade.temp_dir.is_dir());
        assert!(facade.appdata_roaming.is_dir());
        assert!(facade.appdata_local.is_dir());
        assert!(facade.cargo_home.is_dir());
        assert!(facade.rustup_home.is_dir());
        // Nothing under a real-user profile path.
        for path in [&facade.temp_dir, &facade.home_dir] {
            assert!(path.starts_with(root.join("worker-runtime")));
        }
        assert!(
            facade
                .cache_dir
                .starts_with(root.join(super::WORKSPACE_CACHE_ROOT_DIR))
        );
        remove_execution_facade(&facade).expect("facade removes");
        assert!(!facade.execution_dir.exists());
        assert!(
            facade.cache_dir.exists(),
            "execution cleanup must preserve workspace/environment caches"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn runtime_storage_accounting_tolerates_facade_removed_before_inspection() {
        let root = temp_data_root("accounting-cleanup-race");
        let removed = root.join("worker-runtime").join("removed-owner");
        std::fs::create_dir_all(&removed).unwrap();
        std::fs::write(removed.join("payload.bin"), vec![0u8; 13]).unwrap();
        std::fs::remove_dir_all(&removed).unwrap();

        assert_eq!(dir_size(removed).unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn empty_cache_restart_reaps_only_empty_incarnations_and_recreates_on_demand() {
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        std::fs::create_dir_all(&paths.data_root).unwrap();
        let empty = crate::workspace_assignment::WorkspaceRef { workspace_id: "workspace-empty-test".into(), incarnation: "inc-empty-test".into() };
        let nonempty = crate::workspace_assignment::WorkspaceRef { workspace_id: "workspace-content-test".into(), incarnation: "inc-content-test".into() };
        let empty_root = ensure_workspace_cache(&paths.data_root, &empty).unwrap();
        let content_root = ensure_workspace_cache(&paths.data_root, &nonempty).unwrap();
        std::fs::write(content_root.join("cargo").join("cache.bin"), b"preserved").unwrap();
        assert_eq!(reap_empty_workspace_caches_after_restart(&paths).unwrap(), 1);
        assert!(!empty_root.exists());
        assert_eq!(std::fs::read(content_root.join("cargo").join("cache.bin")).unwrap(), b"preserved");
        assert_eq!(reap_empty_workspace_caches_after_restart(&paths).unwrap(), 0);
        let recreated = ensure_workspace_cache(&paths.data_root, &empty).unwrap();
        assert_eq!(recreated, empty_root);
        assert!(recreated.join("cargo").is_dir());
    }

    #[test]
    fn cargo_target_uses_compact_workspace_owned_leaf() {
        let root = temp_data_root("cargo-target-path");
        let facade = create_execution_facade(
            &root,
            "execution-owner-target",
            "workspace-0123456789abcdef0123456789abcdef",
            "workspace-incarnation-fedcba9876543210fedcba9876543210",
        )
        .expect("facade builds");
        assert_eq!(
            facade.cargo_target_dir,
            facade.cache_dir.join(super::CARGO_TARGET_CACHE_DIR)
        );
        assert_eq!(
            facade
                .cargo_target_dir
                .file_name()
                .and_then(|name| name.to_str()),
            Some("t"),
            "Cargo target leaf stays compact for non-long-path-aware MSVC link.exe"
        );
        let env = facade.env_overrides();
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "CARGO_TARGET_DIR")
                .map(|(_, value)| value.as_str()),
            Some(facade.cargo_target_dir.to_string_lossy().as_ref())
        );
        assert!(
            facade.cargo_target_dir.starts_with(&facade.cache_dir),
            "compact Cargo target must remain inside the exact workspace/incarnation cache"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn facade_rejects_unsafe_owner_ids() {
        let root = temp_data_root("owner");
        for bad in [
            "",
            "../escape",
            "owner/id",
            "owner\\id",
            "owner:id",
            "C:\\windows",
            &"x".repeat(200),
        ] {
            assert!(
                create_execution_facade(&root, bad, "ws-test-1", "inc-test-1").is_err(),
                "owner id must be refused: {bad:?}"
            );
        }
        assert!(!validate_owner_id("../escape").is_ok());
        assert!(validate_owner_id("owner-1_abc").is_ok());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn facade_never_returns_real_user_profile_paths() {
        let root = temp_data_root("noprofile");
        let facade = create_test_facade(&root, "owner-9", "ws-test-1");
        let overrides = facade.env_overrides();
        let userprofile = std::env::var("USERPROFILE").unwrap_or_default();
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        for (key, value) in &overrides {
            if matches!(
                key.as_str(),
                "TEMP" | "TMP" | "HOME" | "USERPROFILE" | "APPDATA" | "LOCALAPPDATA"
            ) {
                assert!(
                    !value.trim().is_empty(),
                    "{key} must route somewhere, never empty"
                );
                if !userprofile.is_empty() {
                    assert_ne!(
                        value, &userprofile,
                        "{key} must not point at the real-user profile"
                    );
                }
                if !appdata.is_empty() {
                    assert_ne!(value, &appdata, "{key} must not point at real AppData");
                }
            }
        }
        remove_execution_facade(&facade).expect("facade removes");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn facade_env_always_wins_over_caller_values() {
        let root = temp_data_root("envwin");
        let facade = create_test_facade(&root, "owner-2", "ws-test-1");
        let caller = vec![
            ("TEMP".to_string(), "C:\\Users\\victim\\AppData\\Local\\Temp".to_string()),
            ("USERPROFILE".to_string(), "C:\\Users\\victim".to_string()),
            ("PATH".to_string(), "C:\\tools".to_string()),
        ];
        let merged = apply_facade_env(caller, &facade);
        // Routed keys: facade wins, exactly once each.
        for routed in ["TEMP", "USERPROFILE", "APPDATA", "CARGO_HOME"] {
            let matches: Vec<&(String, String)> =
                merged.iter().filter(|(key, _)| key == routed).collect();
            assert_eq!(matches.len(), 1, "{routed} must appear exactly once");
            assert!(
                !matches[0].1.contains("victim"),
                "{routed} must not retain the caller value"
            );
        }
        // Unrouted keys pass through untouched.
        assert!(merged.iter().any(|(key, value)| key == "PATH" && value == "C:\\tools"));
        remove_execution_facade(&facade).expect("facade removes");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn facade_enforces_host_execution_count_limit() {
        let root = temp_data_root("limit");
        std::fs::create_dir_all(root.join("worker-runtime")).unwrap();
        for index in 0..FACADE_MAX_EXECUTIONS_PER_HOST {
            std::fs::create_dir_all(root.join("worker-runtime").join(format!("owner-{index}")))
                .unwrap();
        }
        let result = create_execution_facade(
            &root,
            "owner-overflow",
            "ws-test-overflow",
            "inc-test-1",
        );
        assert!(
            result.is_err(),
            "execution-count limit must fail closed"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn stale_facade_reap_counts_are_honest() {
        let root = temp_data_root("reap");
        let facade = create_test_facade(&root, "owner-old", "ws-test-old");
        let (reaped_fresh, retained_fresh, _) = reap_stale_facades(&root);
        // Fresh tree: retained, not reaped.
        assert_eq!(reaped_fresh, 0);
        assert!(retained_fresh >= 1);
        remove_execution_facade(&facade).expect("facade removes");
        let (reaped_empty, _, _) = reap_stale_facades(&root);
        assert_eq!(reaped_empty, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cache_identity_is_workspace_incarnation_not_execution_owner() {
        let root = temp_data_root("cache-owner");
        let first = create_execution_facade(
            &root,
            "execution-owner-a",
            "workspace-a",
            "incarnation-a",
        )
        .unwrap();
        std::fs::write(first.cargo_home.join("marker"), b"shared").unwrap();
        remove_execution_facade(&first).unwrap();

        let shared = create_execution_facade(
            &root,
            "execution-owner-b",
            "workspace-a",
            "incarnation-a",
        )
        .unwrap();
        assert_eq!(first.cache_dir, shared.cache_dir);
        assert_eq!(
            std::fs::read(shared.cargo_home.join("marker")).unwrap(),
            b"shared"
        );

        let private = create_execution_facade(
            &root,
            "execution-owner-c",
            "workspace-private",
            "incarnation-private",
        )
        .unwrap();
        assert_ne!(shared.cache_dir, private.cache_dir);
        assert!(!private.cargo_home.join("marker").exists());
        assert_ne!(shared.temp_dir, private.temp_dir);
        remove_execution_facade(&shared).unwrap();
        remove_execution_facade(&private).unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn f3_git_environment_is_exact_process_local_and_noninteractive() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let other_repo = temp.path().join("other-repo");
        std::fs::create_dir_all(repo.join("nested")).unwrap();
        std::fs::create_dir_all(other_repo.join("nested")).unwrap();
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "--initial-branch", "main"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let other_output = std::process::Command::new("git")
            .arg("-C")
            .arg(&other_repo)
            .args(["init", "--initial-branch", "main"])
            .output()
            .unwrap();
        assert!(other_output.status.success());

        let safe_root = git_safe_directory_root(&repo.join("nested")).unwrap();
        assert_eq!(
            safe_root.canonicalize().unwrap(),
            repo.canonicalize().unwrap(),
            "nested selected scopes must trust the Git worktree top-level, not the nested folder"
        );
        let env = apply_git_compat_env(
            vec![
                ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
                ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
                ("GIT_CONFIG_VALUE_0".to_string(), "*".to_string()),
                ("GIT_CONFIG_PARAMETERS".to_string(), "'safe.directory=*'".to_string()),
                ("GIT_DIR".to_string(), "C:\\foreign\\.git".to_string()),
                ("GIT_WORK_TREE".to_string(), "C:\\foreign".to_string()),
                (
                    "GIT_OBJECT_DIRECTORY".to_string(),
                    "C:\\foreign\\objects".to_string(),
                ),
                ("GIT_TERMINAL_PROMPT".to_string(), "1".to_string()),
            ],
            &safe_root,
        )
        .unwrap();
        let value = |key: &str| {
            env.iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(value("GIT_CONFIG_COUNT"), Some(if cfg!(windows) { "5" } else { "4" }));
        assert_eq!(value("GIT_CONFIG_KEY_0"), Some("safe.directory"));
        assert_ne!(value("GIT_CONFIG_VALUE_0"), Some("*"));
        assert_eq!(value("GIT_CONFIG_KEY_3"), Some("core.fsmonitor"));
        assert_eq!(value("GIT_CONFIG_VALUE_3"), Some("false"));
        #[cfg(windows)]
        {
            assert_eq!(value("GIT_CONFIG_KEY_4"), Some("http.sslBackend"));
            assert_eq!(value("GIT_CONFIG_VALUE_4"), Some("openssl"));
        }
        assert_eq!(value("GIT_CONFIG_GLOBAL"), Some("NUL"));
        assert_eq!(value("GIT_CONFIG_NOSYSTEM"), Some("1"));
        assert_eq!(value("GIT_TERMINAL_PROMPT"), Some("0"));
        assert_eq!(value("GIT_OPTIONAL_LOCKS"), Some("0"));
        assert_eq!(value("GIT_CONFIG_PARAMETERS"), None);
        assert_eq!(value("GIT_DIR"), None);
        assert_eq!(value("GIT_WORK_TREE"), None);
        assert_eq!(value("GIT_OBJECT_DIRECTORY"), None);

        let other_safe_root = git_safe_directory_root(&other_repo.join("nested")).unwrap();
        let other_env = apply_git_compat_env(Vec::new(), &other_safe_root).unwrap();
        let other_safe_value = other_env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("GIT_CONFIG_VALUE_0"))
            .map(|(_, value)| crate::path_safety::normalize(value));
        let expected_other = crate::path_safety::normalize(
            &other_repo.canonicalize().unwrap().to_string_lossy(),
        );
        let expected_primary =
            crate::path_safety::normalize(&repo.canonicalize().unwrap().to_string_lossy());
        assert_eq!(
            other_safe_value.as_deref(),
            Some(expected_other.as_str()),
            "Git safe.directory must follow the repository actually being inspected"
        );
        assert_ne!(other_safe_value, Some(expected_primary));
    }
}
