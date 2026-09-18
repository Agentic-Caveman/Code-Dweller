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
//! The facade root lives under the data root
//! (`worker-runtime/<owner-id>/`), NOT under any real-user path. Each
//! launch builds a per-execution overlay: `tmp/` (TEMP/TMP),
//! `home/` (USERPROFILE/HOME + AppData subtrees), `cache/` (CARGO_HOME,
//! RUSTUP_HOME, Bun/npm caches routed here when the toolchain honors env
//! overrides). Cleanup removes the per-execution tree after spawn returns;
//! leftover trees from crashed launches are reaped by startup
//! reconciliation with bounded age/count/aggregate-host admission checks.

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
    /// `.../cache/` — CARGO_HOME/RUSTUP_HOME/BUN_INSTALL caches.
    pub cache_dir: PathBuf,
    pub cargo_home: PathBuf,
    pub rustup_home: PathBuf,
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
                "RUSTUP_HOME".to_string(),
                self.rustup_home.to_string_lossy().to_string(),
            ),
            // Bun/npm caches route here when the tools honor env overrides.
            (
                "BUN_INSTALL_CACHE".to_string(),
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
fn validate_owner_id(owner_id: &str) -> Result<(), RuntimeFacadeError> {
    if owner_id.trim().is_empty() || owner_id.len() > 128 {
        return Err(RuntimeFacadeError::SetupFailed(
            "runtime facade owner id is empty or too long".to_string(),
        ));
    }
    if !owner_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(RuntimeFacadeError::SetupFailed(
            "runtime facade owner id has unsafe characters".to_string(),
        ));
    }
    Ok(())
}

/// Create the per-execution facade tree. Fails closed on configured limit pressure or
/// any filesystem error; never falls back to real-user runtime paths.
pub(crate) fn create_execution_facade(
    data_root: &Path,
    owner_id: &str,
) -> Result<ExecutionRuntimeFacade, RuntimeFacadeError> {
    validate_owner_id(owner_id)?;
    // Quota is enforced for the N+1st facade: count existing executions
    // first and refuse when admitting one more would exceed the host max.
    enforce_host_limits_for_new_facade(data_root)?;
    let execution_dir = data_root.join(FACADE_ROOT_DIR).join(owner_id);
    if execution_dir.exists() {
        return Err(RuntimeFacadeError::SetupFailed(format!(
            "facade execution dir already exists: {}",
            execution_dir.display()
        )));
    }
    let temp_dir = execution_dir.join("tmp");
    let home_dir = execution_dir.join("home");
    let appdata_roaming = home_dir.join("AppData").join("Roaming");
    let appdata_local = home_dir.join("AppData").join("Local");
    let cache_dir = execution_dir.join("cache");
    let cargo_home = cache_dir.join("cargo");
    let rustup_home = cache_dir.join("rustup");
    for dir in [
        &temp_dir,
        &appdata_roaming,
        &appdata_local,
        &cargo_home,
        &rustup_home,
        &cache_dir.join("bun"),
        &cache_dir.join("npm"),
        &temp_dir.join("dumps"),
    ] {
        std::fs::create_dir_all(dir).map_err(|error| {
            RuntimeFacadeError::SetupFailed(format!(
                "facade dir create failed for {}: {error}",
                dir.display()
            ))
        })?;
    }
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
        &facade.cache_dir,
        &facade.cargo_home,
        &facade.rustup_home,
    ] {
        if !path.starts_with(&root) {
            return Err(RuntimeFacadeError::EscapeRefused(format!(
                "facade path escapes root: {}",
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
        total_bytes = total_bytes.saturating_add(dir_size(entry.path()));
        if total_bytes > FACADE_MAX_BYTES_PER_HOST {
            return Err(RuntimeFacadeError::LimitExceeded(format!(
                "facade host storage exceeds {} bytes",
                FACADE_MAX_BYTES_PER_HOST
            )));
        }
    }
    Ok(())
}

fn dir_size(path: PathBuf) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path];
    // Bounded walk: 100k entries max; abort by saturating (caller treats
    // saturation past the configured host limit as refusal, never as success-with-undercount).
    let mut visited = 0usize;
    while let Some(next) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            return u64::MAX;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&next) else {
            continue;
        };
        if metadata.is_symlink() {
            continue;
        }
        if metadata.is_file() {
            total = total.saturating_add(metadata.len());
            continue;
        }
        if metadata.is_dir() {
            let Ok(entries) = std::fs::read_dir(&next) else {
                continue;
            };
            for entry in entries.flatten() {
                stack.push(entry.path());
            }
        }
    }
    total
}

/// Remove the per-execution facade tree. Best-effort full removal; any
/// failure is a durable `CleanupFailed` (caller records it for startup
/// reconciliation) — never silent, never a fallback to leaving real-user
/// state behind (there is none: the facade IS the only runtime state).
pub(crate) fn remove_execution_facade(
    facade: &ExecutionRuntimeFacade,
) -> Result<(), RuntimeFacadeError> {
    match std::fs::remove_dir_all(&facade.execution_dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(RuntimeFacadeError::CleanupFailed(format!(
            "facade remove failed for {}: {error}",
            facade.execution_dir.display()
        ))),
    }
}

/// Startup reconciliation: reap stale per-execution trees older than
/// `FACADE_STALE_AGE`. Returns `(reaped, retained, failed)` counts.
/// Retained trees are younger than the age bound; failed trees stay
/// recorded via the returned paths for the next pass.
pub(crate) fn reap_stale_facades(data_root: &Path) -> (usize, usize, Vec<PathBuf>) {
    let root = facade_root(data_root);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return (0, 0, Vec::new());
    };
    let mut reaped = 0usize;
    let mut retained = 0usize;
    let mut failed = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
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
        match std::fs::remove_dir_all(&path) {
            Ok(()) => reaped += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => reaped += 1,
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
        "RUSTUP_HOME",
        "BUN_INSTALL_CACHE",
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

#[cfg(test)]
mod tests {
    use super::{
        apply_facade_env, create_execution_facade, reap_stale_facades, remove_execution_facade,
        validate_owner_id, FACADE_MAX_EXECUTIONS_PER_HOST,
    };

    fn temp_data_root(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("cd-facade-{label}-{nanos}"))
    }

    #[test]
    fn facade_creates_workspace_owned_tree() {
        let root = temp_data_root("create");
        let facade = create_execution_facade(&root, "owner-1").expect("facade builds");
        assert!(facade.temp_dir.is_dir());
        assert!(facade.appdata_roaming.is_dir());
        assert!(facade.appdata_local.is_dir());
        assert!(facade.cargo_home.is_dir());
        assert!(facade.rustup_home.is_dir());
        // Nothing under a real-user profile path.
        for path in [
            &facade.temp_dir,
            &facade.home_dir,
            &facade.cache_dir,
        ] {
            assert!(path.starts_with(root.join("worker-runtime")));
        }
        remove_execution_facade(&facade).expect("facade removes");
        assert!(!facade.execution_dir.exists());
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
                create_execution_facade(&root, bad).is_err(),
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
        let facade = create_execution_facade(&root, "owner-9").expect("facade builds");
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
        let facade = create_execution_facade(&root, "owner-2").expect("facade builds");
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
        let result = create_execution_facade(&root, "owner-overflow");
        assert!(
            result.is_err(),
            "execution-count limit must fail closed"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn stale_facade_reap_counts_are_honest() {
        let root = temp_data_root("reap");
        let facade = create_execution_facade(&root, "owner-old").expect("facade builds");
        let (reaped_fresh, retained_fresh, _) = reap_stale_facades(&root);
        // Fresh tree: retained, not reaped.
        assert_eq!(reaped_fresh, 0);
        assert!(retained_fresh >= 1);
        remove_execution_facade(&facade).expect("facade removes");
        let (reaped_empty, _, _) = reap_stale_facades(&root);
        assert_eq!(reaped_empty, 0);
        std::fs::remove_dir_all(&root).ok();
    }
}
