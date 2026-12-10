//! Safe filesystem disposal primitives for worker-owned paths.
//!
//! P1 of the workspace/environment isolation plan: cleanup must be truthful
//! (never claim removal that did not happen) and must never traverse links
//! into parent or external data (spec I-11). Deletion here removes symlinks
//! and junctions AS ENTRIES — the reparse point itself, never its target —
//! and refuses to operate on an owned root that has itself been replaced by
//! a link (substitution race, T-30).

use std::fs;
use std::path::{Path, PathBuf};

const WORKTREE_OWNER_MARKER: &str = "code-dweller-owner";
const WORKTREE_OWNER_MARKER_VERSION: &str = "code-dweller-worktree-owner-v1";

/// Publish a previously synced metadata file on the same filesystem.
/// Flushing file data alone does not make the replacement directory entry
/// durable across abrupt shutdown. Keep the old record until publication.
#[cfg(windows)]
pub(crate) fn publish_synced_metadata(source: &Path, destination: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let source = crate::paths::windows_filesystem_wide(source)?;
    let destination = crate::paths::windows_filesystem_wide(destination)?;
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(),
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn publish_synced_metadata(source: &Path, destination: &Path) -> std::io::Result<()> {
    let parent = destination.parent().ok_or_else(|| std::io::Error::new(
        std::io::ErrorKind::InvalidInput, "metadata destination has no parent"))?;
    if source.parent() != Some(parent) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,
            "metadata temporary file must be beside its destination"));
    }
    fs::rename(source, destination)?;
    fs::File::open(parent)?.sync_all()
}

/// Why a disposal step did not complete. `retryable` is a durable fact:
/// locked-file failures become eligible for recovery retries; ambiguous
/// ownership never becomes eligible — it needs a human decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemovalFailure {
    /// The path was already gone: idempotent retries treat this as success.
    NotFound,
    /// A process or handle still holds part of the tree (Windows sharing
    /// violation) or the OS refused the operation. Retryable after restart.
    Locked(String),
    /// The OS denied the operation for reasons that may persist.
    PermissionDenied(String),
    /// The owned root is not what the record says it is (replaced by a
    /// junction/symlink, missing worktree identity, foreign content).
    /// NEVER auto-deleted: quarantine or manual resolution.
    AmbiguousOwnership(String),
    /// Any other I/O failure.
    Io(String),
}

impl RemovalFailure {
    pub(crate) fn retryable(&self) -> bool {
        matches!(self, RemovalFailure::Locked(_) | RemovalFailure::NotFound)
    }

    pub(crate) fn detail(&self) -> String {
        match self {
            RemovalFailure::NotFound => "path already absent".to_string(),
            RemovalFailure::Locked(detail)
            | RemovalFailure::PermissionDenied(detail)
            | RemovalFailure::AmbiguousOwnership(detail)
            | RemovalFailure::Io(detail) => detail.clone(),
        }
    }
}

impl From<std::io::Error> for RemovalFailure {
    fn from(error: std::io::Error) -> Self {
        classify_io_error(error)
    }
}

/// Map the Windows errors that dominate cleanup failures (locked DLLs, running
/// executables, antivirus handles) to honest, retryable categories.
fn classify_io_error(error: std::io::Error) -> RemovalFailure {
    match error.raw_os_error() {
        // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION
        Some(32) | Some(33) => RemovalFailure::Locked(format!("file is locked: {error}")),
        // ERROR_ACCESS_DENIED
        Some(5) => RemovalFailure::PermissionDenied(format!("access denied: {error}")),
        // ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND
        Some(2) | Some(3) => RemovalFailure::NotFound,
        _ => RemovalFailure::Io(format!("{error}")),
    }
}

/// True when `path` is itself a symlink or junction (a reparse point that
/// behaves like a link). Never follows the link to answer.
pub(crate) fn is_reparse_point(path: &Path) -> Result<bool, RemovalFailure> {
    let metadata = fs::symlink_metadata(path).map_err(RemovalFailure::from)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        return Ok(
            metadata.file_type().is_symlink()
                || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        );
    }
    #[cfg(not(windows))]
    {
        Ok(metadata.file_type().is_symlink())
    }
}

/// Remove a file symlink OR a directory junction/symlink as an entry. The
/// target is never touched. Windows directory links need `remove_dir`, file
/// links need `remove_file`; try both in the safe order.
fn remove_link_no_follow(path: &Path) -> Result<(), RemovalFailure> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(_) => fs::remove_dir(path).map_err(RemovalFailure::from),
    }
}

fn clear_readonly(path: &Path) {
    if let Ok(metadata) = fs::metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
}

fn remove_children_no_follow(dir: &Path) -> Result<(), RemovalFailure> {
    let entries = fs::read_dir(dir).map_err(RemovalFailure::from)?;
    for entry in entries {
        let entry = entry.map_err(RemovalFailure::from)?;
        let path = entry.path();
        // DirEntry::file_type never follows symlinks: a junction child
        // reports as a link and is removed as an entry below.
        let file_type = entry.file_type().map_err(RemovalFailure::from)?;
        if file_type.is_symlink() {
            remove_link_no_follow(&path)?;
        } else if file_type.is_dir() {
            remove_tree_no_follow(&path)?;
        } else {
            clear_readonly(&path);
            fs::remove_file(&path).map_err(RemovalFailure::from)?;
        }
    }
    Ok(())
}

/// Delete a worker-owned directory tree without following links. The root
/// must be a real directory owned by the caller: if the root is itself a
/// reparse point the deletion is refused with [`RemovalFailure::AmbiguousOwnership`]
/// so a swapped-in junction can never redirect the removal at external data.
pub(crate) fn remove_tree_no_follow(root: &Path) -> Result<(), RemovalFailure> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) => return Err(RemovalFailure::from(error)),
    };
    if metadata.file_type().is_symlink() {
        return Err(RemovalFailure::AmbiguousOwnership(format!(
            "owned path {} is a link, not a directory; refusing to delete through it",
            root.display()
        )));
    }
    if !metadata.is_dir() {
        // A file was recorded where a directory was expected: still owned,
        // still removable, but not traversable.
        clear_readonly(root);
        return fs::remove_file(root).map_err(RemovalFailure::from);
    }
    remove_children_no_follow(root)?;
    fs::remove_dir(root).map_err(RemovalFailure::from)
}

fn repository_common_git_dir(repo_root: &Path) -> Result<PathBuf, RemovalFailure> {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return dot_git
            .canonicalize()
            .map_err(|error| RemovalFailure::AmbiguousOwnership(format!(
                "repository Git directory {} is not canonicalizable: {error}",
                dot_git.display()
            )));
    }
    let marker = fs::read_to_string(&dot_git).map_err(|error| {
        RemovalFailure::AmbiguousOwnership(format!(
            "repository {} has no readable worktree Git marker: {error}",
            repo_root.display()
        ))
    })?;
    let gitdir = marker
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            RemovalFailure::AmbiguousOwnership(format!(
                "repository {} Git marker carries no gitdir",
                repo_root.display()
            ))
        })?;
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        repo_root.join(gitdir)
    };
    let gitdir = gitdir.canonicalize().map_err(|error| {
        RemovalFailure::AmbiguousOwnership(format!(
            "repository worktree admin {} is not canonicalizable: {error}",
            gitdir.display()
        ))
    })?;
    let common_dir = gitdir.join("commondir");
    if let Ok(relative) = fs::read_to_string(&common_dir) {
        let relative = relative.trim();
        if !relative.is_empty() {
            return gitdir.join(relative).canonicalize().map_err(|error| {
                RemovalFailure::AmbiguousOwnership(format!(
                    "repository common Git directory {} is not canonicalizable: {error}",
                    gitdir.join(relative).display()
                ))
            });
        }
    }
    // A `.git` file in a submodule points at that repository's common Git
    // directory and normally has no `commondir` file. A linked worktree does
    // have `commondir`, so returning this directory is the safe fallback.
    Ok(gitdir)
}

/// Verify that `checkout` is really the Git worktree it claims to be for
/// `repo_root`, before anything deletes it. The binding is bidirectional:
/// the checkout's `.git` file must point into the repository's common worktree
/// administration, and that admin entry must point back at this checkout.
/// A replaced, copied, or foreign directory fails this check and is never
/// deleted by cleanup. `repo_root` may itself be a managed worktree; in that
/// case its `commondir` identifies the primary repository administration.
fn verified_worktree_admin_dir(
    repo_root: &Path,
    checkout: &Path,
) -> Result<PathBuf, RemovalFailure> {
    let refused = |reason: String| RemovalFailure::AmbiguousOwnership(reason);
    // The checkout root must be a real directory, not a link substitution.
    if is_reparse_point(checkout)? {
        return Err(refused(format!(
            "checkout {} is a link, not a real worktree directory",
            checkout.display()
        )));
    }
    if !checkout.is_dir() {
        return Err(refused(format!(
            "checkout {} is not a directory",
            checkout.display()
        )));
    }
    let git_marker = checkout.join(".git");
    let marker_text = fs::read_to_string(&git_marker)
        .map_err(|error| refused(format!("checkout has no readable .git marker: {error}")))?;
    let gitdir = marker_text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| refused("checkout .git marker carries no gitdir".to_string()))?;
    let gitdir_path = std::path::PathBuf::from(gitdir);
    // Git writes the gitdir path relative to the WORKTREE (or absolute);
    // resolve it against the checkout before comparing roots.
    let gitdir_path = if gitdir_path.is_absolute() {
        gitdir_path
    } else {
        checkout.join(gitdir_path)
    };
    // The admin dir must live inside THIS repository's common worktrees
    // directory, including when repo_root is itself a managed worktree.
    let admin_root = repository_common_git_dir(repo_root)?.join("worktrees");
    let admin_root = crate::paths::strip_windows_verbatim_prefix(admin_root);
    let gitdir_stripped = crate::paths::strip_windows_verbatim_prefix(gitdir_path.clone());
    let inside_admin = gitdir_stripped
        .canonicalize()
        .ok()
        .and_then(|canonical| {
            admin_root
                .canonicalize()
                .ok()
                .map(|admin| canonical.starts_with(&admin))
        })
        .unwrap_or(false);
    if !inside_admin {
        return Err(refused(format!(
            "worktree gitdir {gitdir} does not belong to this repository's worktree administration"
        )));
    }
    // And the admin entry must point back at this checkout.
    let back = fs::read_to_string(gitdir_path.join("gitdir")).map_err(|error| {
        refused(format!("worktree admin entry has no back-reference: {error}"))
    })?;
    // Git's record may carry a trailing newline or separator; strip both
    // before comparing identities.
    let back_trimmed = back.trim().trim_end_matches(['\\', '/']);
    let back_path = std::path::PathBuf::from(back_trimmed);
    let checkout_marker = crate::paths::strip_windows_verbatim_prefix(git_marker);
    let back_matches = back_path
        .canonicalize()
        .ok()
        .zip(checkout_marker.canonicalize().ok())
        .map(|(back, here)| back == here)
        .unwrap_or(false);
    if !back_matches {
        return Err(refused(format!(
            "worktree admin back-reference {back_trimmed} does not name this checkout"
        )));
    }
    Ok(gitdir_path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedPrivateGitMetadata {
    pub repository_root: PathBuf,
    pub admin_dir: PathBuf,
    pub common_dir: PathBuf,
    pub objects_dir: PathBuf,
    pub read_paths: Vec<PathBuf>,
}

pub(crate) fn verified_private_git_metadata(
    repo_root: &Path,
    checkout: &Path,
    run_session_id: &str,
) -> Result<VerifiedPrivateGitMetadata, RemovalFailure> {
    verify_worktree_owner(repo_root, checkout, run_session_id)?;
    let admin = verified_worktree_admin_dir(repo_root, checkout)?;
    let common = repository_common_git_dir(repo_root)?;
    let objects = common.join("objects");
    for path in [&admin, &objects] {
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            RemovalFailure::AmbiguousOwnership(format!(
                "Git metadata root {} is unavailable: {error}",
                path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(RemovalFailure::AmbiguousOwnership(format!(
                "Git metadata root {} is not a real directory",
                path.display()
            )));
        }
    }
    let mut read_paths = vec![admin.clone(), objects.clone()];
    for relative in ["refs", "hooks", "info"] {
        let path = common.join(relative);
        if path.exists() {
            let metadata = fs::symlink_metadata(&path).map_err(RemovalFailure::from)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(RemovalFailure::AmbiguousOwnership(format!(
                    "Git metadata read directory {} is not a real directory",
                    path.display()
                )));
            }
            read_paths.push(path);
        }
    }
    for relative in ["config", "packed-refs", "shallow", "HEAD"] {
        let path = common.join(relative);
        if path.exists() {
            let metadata = fs::symlink_metadata(&path).map_err(RemovalFailure::from)?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(RemovalFailure::AmbiguousOwnership(format!(
                    "Git metadata read file {} is not a real file",
                    path.display()
                )));
            }
            read_paths.push(path);
        }
    }
    read_paths.sort();
    read_paths.dedup();
    Ok(VerifiedPrivateGitMetadata {
        repository_root: repo_root
            .canonicalize()
            .map(crate::paths::strip_windows_verbatim_prefix)
            .map_err(RemovalFailure::from)?,
        admin_dir: admin,
        common_dir: common,
        objects_dir: objects,
        read_paths,
    })
}

/// Test adapter over [`verified_worktree_admin_dir`]: production callers use
/// the admin-dir/owner-marker APIs directly; tests assert the bidirectional
/// checkout-to-repo binding through this simpler shape.
#[cfg(test)]
pub(crate) fn verify_worktree_identity(
    repo_root: &Path,
    checkout: &Path,
) -> Result<(), RemovalFailure> {
    verified_worktree_admin_dir(repo_root, checkout).map(|_| ())
}

fn worktree_owner_marker_text(run_session_id: &str) -> Result<String, RemovalFailure> {
    let run_session_id = run_session_id.trim();
    if run_session_id.is_empty() {
        return Err(RemovalFailure::AmbiguousOwnership(
            "worker worktree ownership marker requires a run identity".to_string(),
        ));
    }
    Ok(format!(
        "{WORKTREE_OWNER_MARKER_VERSION}\nrun_session_id={run_session_id}\n"
    ))
}

/// Bind one Git worktree administration entry to the delegated run that
/// created it. The marker lives in `.git/worktrees/<entry>/`, not in the
/// checkout, so it never appears as source/untracked Worker Result content.
///
/// This is deliberately stronger than path/repository membership: a user (or
/// another recovery attempt) may create a different same-repository worktree
/// at the exact old path. Without this durable marker, recovery must treat the
/// physical checkout as legacy/ambiguous rather than snapshot or delete it.
pub(crate) fn bind_worktree_owner(
    repo_root: &Path,
    checkout: &Path,
    run_session_id: &str,
) -> Result<(), RemovalFailure> {
    let admin_dir = verified_worktree_admin_dir(repo_root, checkout)?;
    let expected = worktree_owner_marker_text(run_session_id)?;
    let marker = admin_dir.join(WORKTREE_OWNER_MARKER);
    if marker.exists() {
        let current = fs::read_to_string(&marker).map_err(RemovalFailure::from)?;
        if current == expected {
            return Ok(());
        }
        return Err(RemovalFailure::AmbiguousOwnership(format!(
            "worktree ownership marker {} belongs to a different run",
            marker.display()
        )));
    }
    fs::write(&marker, expected).map_err(RemovalFailure::from)
}

/// Prove that an existing checkout is the exact Code Dweller worktree created
/// for `run_session_id`, not merely another valid worktree from the same repo.
/// Legacy worktrees without a marker are intentionally ambiguous: P10 must not
/// fabricate a modern ownership guarantee during migration.
pub(crate) fn verify_worktree_owner(
    repo_root: &Path,
    checkout: &Path,
    run_session_id: &str,
) -> Result<(), RemovalFailure> {
    let admin_dir = verified_worktree_admin_dir(repo_root, checkout)?;
    let expected = worktree_owner_marker_text(run_session_id)?;
    let marker = admin_dir.join(WORKTREE_OWNER_MARKER);
    let current = fs::read_to_string(&marker).map_err(|error| {
        RemovalFailure::AmbiguousOwnership(format!(
            "worktree {} has no readable Code Dweller ownership marker for run {run_session_id}: {error}",
            checkout.display()
        ))
    })?;
    if current != expected {
        return Err(RemovalFailure::AmbiguousOwnership(format!(
            "worktree {} ownership marker does not match run {run_session_id}",
            checkout.display()
        )));
    }
    Ok(())
}

/// Stable physical identity for one directory instance, used to keep a
/// cleanup retry from deleting a different directory that was recreated at
/// the same path after the original worker tree disappeared. This is durable
/// evidence, not display data.
pub(crate) fn directory_instance_identity(path: &Path) -> Result<String, RemovalFailure> {
    let metadata = fs::metadata(path).map_err(RemovalFailure::from)?;
    if !metadata.is_dir() {
        return Err(RemovalFailure::AmbiguousOwnership(format!(
            "owned path {} is no longer a directory",
            path.display()
        )));
    }
    path_instance_identity(path)
}

/// Stable physical identity for an existing file OR directory. Temporary Git
/// ACL cleanup uses this to refuse a same-path replacement instead of revoking
/// authority from a different object while leaving the original moved object
/// untracked.
pub(crate) fn path_instance_identity(path: &Path) -> Result<String, RemovalFailure> {
    let metadata = fs::symlink_metadata(path).map_err(RemovalFailure::from)?;
    if metadata.file_type().is_symlink() {
        return Err(RemovalFailure::AmbiguousOwnership(format!(
            "owned path {} is a reparse/symlink",
            path.display()
        )));
    }
    #[cfg(windows)]
    {
        use std::os::windows::{
            ffi::OsStrExt,
            fs::MetadataExt,
            io::{AsRawHandle, FromRawHandle},
        };
        use windows_sys::Win32::{
            Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE},
            Storage::FileSystem::{
                CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
                FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            },
        };
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(RemovalFailure::AmbiguousOwnership(format!(
                "owned path {} is a reparse point",
                path.display()
            )));
        }
        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(RemovalFailure::from(std::io::Error::last_os_error()));
        }
        let directory = unsafe { fs::File::from_raw_handle(handle) };
        let mut information = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
        let ok = unsafe {
            GetFileInformationByHandle(directory.as_raw_handle() as _, &mut information)
        };
        if ok == 0 {
            return Err(RemovalFailure::from(std::io::Error::last_os_error()));
        }
        let file_index = ((information.nFileIndexHigh as u64) << 32)
            | information.nFileIndexLow as u64;
        return Ok(format!(
            "win:{:08x}:{file_index:016x}",
            information.dwVolumeSerialNumber
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        return Ok(format!("unix:{:016x}:{:016x}", metadata.dev(), metadata.ino()));
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = metadata;
        Err(RemovalFailure::AmbiguousOwnership(format!(
            "platform cannot establish a durable directory identity for {}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn synced_metadata_publication_replaces_complete_records_and_reports_failure() {
        use std::io::Write;
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("workspace.json");
        let staged = temp.path().join(".workspace.json.tmp");
        fs::write(&target, b"old complete metadata").unwrap();
        let mut file = fs::File::create(&staged).unwrap();
        file.write_all(b"new complete metadata").unwrap();
        file.sync_all().unwrap();
        drop(file);
        publish_synced_metadata(&staged, &target).unwrap();
        assert!(!staged.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new complete metadata");
        assert!(publish_synced_metadata(&staged, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new complete metadata");
    }

    #[cfg(windows)]
    #[test]
    fn synced_metadata_publication_supports_paths_over_max_path() {
        let temp = TempDir::new().unwrap();
        let root = crate::paths::strip_windows_verbatim_prefix(temp.path().canonicalize().unwrap())
            .join("a".repeat(120)).join("b".repeat(120));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("workspace.json");
        let staged = root.join(".workspace.json.tmp");
        assert!(target.to_string_lossy().encode_utf16().count() > 260);
        fs::write(&target, b"old").unwrap();
        fs::write(&staged, b"new").unwrap();
        fs::OpenOptions::new().write(true).open(&staged).unwrap().sync_all().unwrap();
        publish_synced_metadata(&staged, &target).unwrap();
        assert!(!staged.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(publish_synced_metadata(&staged, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }

    #[cfg(windows)]
    fn create_junction(target: &Path, link: &Path) {
        // mklink is a cmd builtin and treats `/`-prefixed segments as
        // switches: hand it strict backslash paths.
        let link_str = link.to_string_lossy().replace('/', "\\");
        let target_str = target.to_string_lossy().replace('/', "\\");
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "mklink", "/J", &link_str, &target_str]);
        crate::windows_spawn::mark_no_window(&mut command);
        let output = command.output().expect("mklink runs");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(not(windows))]
    fn create_junction(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn remove_tree_deletes_owned_children_and_leaves_external_targets() {
        let temp = TempDir::new().unwrap();
        let owned = temp.path().join("owned");
        fs::create_dir_all(owned.join("nested/deep")).unwrap();
        fs::write(owned.join("nested/deep/file.txt"), "data").unwrap();
        fs::write(owned.join("top.txt"), "top").unwrap();

        // External sentinel directory with content.
        let external = temp.path().join("external");
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("sentinel.txt"), "must survive").unwrap();

        // A junction INSIDE the owned tree pointing at the external dir.
        create_junction(&external, &owned.join("nested/link"));

        remove_tree_no_follow(&owned).unwrap();
        assert!(!owned.exists(), "owned tree removed");
        assert!(
            external.join("sentinel.txt").is_file(),
            "external junction target must survive untouched"
        );
    }

    #[cfg(windows)]
    #[test]
    fn reparse_root_is_refused_and_external_survives() {
        let temp = TempDir::new().unwrap();
        let external = temp.path().join("real-data");
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("sentinel.txt"), "must survive").unwrap();
        // The "owned checkout" path is replaced by a junction to external.
        let swapped = temp.path().join("checkout");
        create_junction(&external, &swapped);

        let failure = remove_tree_no_follow(&swapped).unwrap_err();
        assert!(matches!(failure, RemovalFailure::AmbiguousOwnership(_)), "{failure:?}");
        assert!(external.join("sentinel.txt").is_file(), "external data must survive");
    }

    #[test]
    fn not_found_is_reported_for_retry_logic() {
        let temp = TempDir::new().unwrap();
        let missing = temp.path().join("missing");
        let failure = remove_tree_no_follow(&missing).unwrap_err();
        assert_eq!(failure, RemovalFailure::NotFound);
        assert!(failure.retryable());
    }

    #[cfg(windows)]
    #[test]
    fn locked_file_reports_retryable_failure() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = TempDir::new().unwrap();
        let owned = temp.path().join("owned");
        fs::create_dir_all(&owned).unwrap();
        let locked_path = owned.join("held.dll");
        fs::write(&locked_path, "in use").unwrap();
        // Hold the file with no sharing flags so deletion fails.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_path)
            .unwrap();
        let failure = remove_tree_no_follow(&owned).unwrap_err();
        assert!(matches!(failure, RemovalFailure::Locked(_)), "{failure:?}");
        assert!(failure.retryable());
        drop(file);
        remove_tree_no_follow(&owned).unwrap();
        assert!(!owned.exists(), "retry after the lock is released succeeds");
    }

    #[test]
    fn worktree_identity_binds_checkout_to_repo_bidirectionally() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".git/worktrees/wt-1")).unwrap();
        let checkout = temp.path().join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        fs::write(checkout.join(".git"), "gitdir: ../repo/.git/worktrees/wt-1\n").unwrap();
        fs::write(
            repo.join(".git/worktrees/wt-1/gitdir"),
            format!("{}/.git\n", checkout.to_string_lossy().replace('\\', "/")),
        )
        .unwrap();

        verify_worktree_identity(&repo, &checkout).unwrap();

        // A checkout whose .git points somewhere else is refused.
        let foreign = temp.path().join("foreign");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join(".git"), "gitdir: C:\\somewhere\\else\n").unwrap();
        let failure = verify_worktree_identity(&repo, &foreign).unwrap_err();
        assert!(matches!(failure, RemovalFailure::AmbiguousOwnership(_)), "{failure:?}");

        // A checkout with no marker at all is refused.
        let empty = temp.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(verify_worktree_identity(&repo, &empty).is_err());
    }
}
