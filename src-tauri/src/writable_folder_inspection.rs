//! Read-only, session-scoped inspection of additional write folders.
//! These APIs do not add folders to the primary workspace or to Git commit
//! scope. Every call resolves the *exact* folder against live Main grants.

use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use std::process::Command;
use tauri::State;
use crate::{
    code_mode::{self, GitDiffScope, GitDiffView, WorkspaceDirectoryListing, WorkspaceGitDiff},
    commands::{self, CommandError, CommandResult},
    paths::CodeDwellerPaths,
};

fn authorized_root(paths: &CodeDwellerPaths, session_id: &str, supplied: &str) -> CommandResult<PathBuf> {
    commands::verify_writable_locations_owner(paths, session_id)
        .map_err(CommandError::PermissionFailed)?;
    let requested = crate::path_safety::normalize(supplied);
    let granted = crate::path_authority::list_additional_roots(session_id)
        .into_iter().find(|item| crate::path_safety::normalize(&item.path) == requested)
        .ok_or_else(|| CommandError::PermissionFailed("Folder is not an active write grant for this session".into()))?;
    let root = PathBuf::from(&granted.path).canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("Write folder unavailable: {error}")))?;
    if !root.is_dir() || crate::path_safety::normalize(&root.to_string_lossy()) != requested {
        return Err(CommandError::PermissionFailed("Write folder identity changed; remove and add it again".into()));
    }
    Ok(root)
}

/// Recheck the live grant and the canonical target for each user-initiated OS
/// action. Unlike code_mode workspace actions, this never uses the primary
/// workspace root and never expands an agent's permissions.
fn resolve_granted_path(allowed: &Path, relative: &str) -> CommandResult<PathBuf> {
    let target = if relative.is_empty() {
        allowed.to_path_buf()
    } else {
        code_mode::path_inside_root(allowed, relative)?
    };
    let canonical = target.canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("Write-folder path unavailable: {error}")))?;
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&canonical.to_string_lossy()),
        &crate::path_safety::normalize(&allowed.to_string_lossy()),
    ) {
        return Err(CommandError::PermissionFailed("Path is outside the granted folder".into()));
    }
    Ok(canonical)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WritableFolderPathAction {
    Resolve,
    Reveal,
    OpenDefault,
}

#[tauri::command(async)]
pub fn writable_folder_path_action(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    root: String,
    path: String,
    action: WritableFolderPathAction,
) -> CommandResult<String> {
    let allowed = authorized_root(&paths, &session_id, &root)?;
    let target = resolve_granted_path(&allowed, &path)?;
    match action {
        WritableFolderPathAction::Resolve => {},
        WritableFolderPathAction::Reveal => {
            #[cfg(target_os = "windows")]
            Command::new("explorer").arg("/select,").arg(&target).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal write-folder path: {error}")))?;
            #[cfg(target_os = "macos")]
            Command::new("open").arg("-R").arg(&target).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal write-folder path: {error}")))?;
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let directory = if target.is_dir() { target.as_path() } else { target.parent().unwrap_or(&target) };
                Command::new("xdg-open").arg(directory).spawn()
                    .map_err(|error| CommandError::ToolFailed(format!("reveal write-folder path: {error}")))?;
            }
        },
        WritableFolderPathAction::OpenDefault => {
            if !target.is_file() {
                return Err(CommandError::ToolFailed("Only files can open in the default app".into()));
            }
            tauri_plugin_opener::open_path(target.to_string_lossy().as_ref(), None::<&str>)
                .map_err(|error| CommandError::ToolFailed(format!("open write-folder file: {error}")))?;
        },
    }
    Ok(target.to_string_lossy().to_string())
}

#[tauri::command(async)]
pub fn writable_folder_directory(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    root: String,
    path: String,
) -> CommandResult<WorkspaceDirectoryListing> {
    let allowed = authorized_root(&paths, &session_id, &root)?;
    code_mode::build_directory_listing(&allowed, &path)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WritableFolderFileContent {
    pub content: Option<String>,
    pub message: Option<String>,
}

#[tauri::command(async)]
pub fn writable_folder_file_content(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    root: String,
    path: String,
) -> CommandResult<WritableFolderFileContent> {
    let allowed = authorized_root(&paths, &session_id, &root)?;
    preview_file(&allowed, &path)
}

fn preview_file(allowed: &Path, path: &str) -> CommandResult<WritableFolderFileContent> {
    if path.trim().is_empty() {
        return Err(CommandError::ToolFailed("A file path is required".into()));
    }
    let file = code_mode::path_inside_root(allowed, path)?;
    let canonical = file.canonicalize().map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&canonical.to_string_lossy()),
        &crate::path_safety::normalize(&allowed.to_string_lossy()),
    ) {
        return Err(CommandError::PermissionFailed("File is outside the granted folder".into()));
    }
    let meta = std::fs::metadata(&canonical).map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    if !meta.is_file() {
        return Err(CommandError::ToolFailed("Selected path is not a file".into()));
    }
    const PREVIEW_LIMIT: u64 = 256 * 1024;
    if meta.len() > PREVIEW_LIMIT {
        return Ok(WritableFolderFileContent {
            content: None, message: Some("File exceeds the 256 KiB text preview limit".into()),
        });
    }
    let bytes = std::fs::read(&canonical).map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    match String::from_utf8(bytes) {
        Ok(content) if !content.contains('\0') => Ok(WritableFolderFileContent { content: Some(content), message: None }),
        _ => Ok(WritableFolderFileContent { content: None, message: Some("Binary or non-UTF-8 file; text preview unavailable".into()) }),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WritableFolderGitView {
    pub branch: Option<String>,
    pub folder_prefix: String,
    pub added: u64,
    pub removed: u64,
    pub diff: Option<WorkspaceGitDiff>,
}

fn inspect_git(
    folder: &Path,
    view: GitDiffView,
    file_path: Option<&str>,
    cursor: Option<&str>,
) -> CommandResult<WritableFolderGitView> {
    if !code_mode::passive_git_available(folder)? {
        return Ok(WritableFolderGitView { branch: None, folder_prefix: String::new(), added: 0, removed: 0, diff: None });
    }
    let repository = crate::host_git::repository_root(folder).map_err(CommandError::GitFailed)?;
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&folder.to_string_lossy()),
        &crate::path_safety::normalize(&repository.to_string_lossy()),
    ) {
        return Err(CommandError::GitFailed("Write folder is outside the Git worktree".into()));
    }
    let repo_relative = code_mode::normalize_relative(&repository, folder);
    let scope = if let Some(relative) = file_path {
        if relative.trim().is_empty() {
            return Err(CommandError::ToolFailed("A file path is required".into()));
        }
        let target = code_mode::path_inside_root(folder, relative)?;
        GitDiffScope::File { path: code_mode::normalize_relative(&repository, &target) }
    } else if repo_relative.is_empty() {
        GitDiffScope::All
    } else {
        GitDiffScope::Folder { path: repo_relative.clone() }
    };
    let diff = code_mode::git_diff_page_for_scope_view(
        &repository, &scope, Some(code_mode::DEFAULT_GIT_DIFF_PAGE_BYTES),
        cursor, &[], view, None,
    )?;
    let (added, removed) = if file_path.is_some() {
        (0, 0)
    } else {
        diff.file_index.iter().fold((0u64, 0u64), |(a, r), file|
            (a.saturating_add(file.added_lines), r.saturating_add(file.removed_lines)))
    };
    Ok(WritableFolderGitView {
        branch: Some(code_mode::git_branch(&repository).map_err(CommandError::GitFailed)?),
        folder_prefix: repo_relative,
        added, removed, diff: Some(diff),
    })
}

#[tauri::command(async)]
pub fn writable_folder_git_diff(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    root: String,
    view: Option<GitDiffView>,
    file_path: Option<String>,
    cursor: Option<String>,
) -> CommandResult<WritableFolderGitView> {
    let allowed = authorized_root(&paths, &session_id, &root)?;
    inspect_git(&allowed, view.unwrap_or(GitDiffView::Uncommitted), file_path.as_deref(), cursor.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(output.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn separate_repo_and_nested_folder_show_only_their_own_changes() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join("scoped")).unwrap();
        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "tester@example.test"]);
        git(&repo, &["config", "user.name", "Tester"]);
        std::fs::write(repo.join("scoped/a.txt"), "one\n").unwrap();
        std::fs::write(repo.join("outside.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "baseline"]);
        std::fs::write(repo.join("scoped/a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("outside.txt"), "base\noutside\n").unwrap();
        let sub = inspect_git(&repo.join("scoped"), GitDiffView::Uncommitted, None, None).unwrap();
        let diff = sub.diff.unwrap();
        assert_eq!(sub.added, 1);
        assert_eq!(sub.removed, 0);
        assert_eq!(diff.file_index.len(), 1);
        assert_eq!(diff.file_index[0].path, "scoped/a.txt");
        assert!(!diff.diff.contains("outside.txt"));
        let entire = inspect_git(&repo, GitDiffView::Uncommitted, None, None).unwrap();
        assert_eq!(entire.diff.unwrap().file_index.len(), 2);
        assert!(inspect_git(&repo.join("scoped"), GitDiffView::Uncommitted, Some("../outside.txt"), None).is_err());

        // A second granted folder can be its own Git repository. Its scope,
        // branch and file index must never be derived from the first repo.
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init"]);
        git(&other, &["config", "user.email", "tester@example.test"]);
        git(&other, &["config", "user.name", "Tester"]);
        std::fs::write(other.join("other.txt"), "before\n").unwrap();
        git(&other, &["add", "."]);
        git(&other, &["commit", "-m", "other baseline"]);
        std::fs::write(other.join("other.txt"), "before\nafter\n").unwrap();
        let other_view = inspect_git(&other, GitDiffView::Uncommitted, None, None).unwrap();
        assert_eq!(other_view.added, 1);
        assert_eq!(other_view.diff.unwrap().file_index[0].path, "other.txt");

        // Staged and unstaged are independent baselines and are still
        // filtered to the granted subfolder, not the parent worktree.
        git(&repo, &["add", "scoped/a.txt"]);
        let staged = inspect_git(&repo.join("scoped"), GitDiffView::Staged, None, None).unwrap();
        assert_eq!(staged.added, 1);
        assert_eq!(staged.diff.unwrap().file_index.len(), 1);
        let unstaged = inspect_git(&repo.join("scoped"), GitDiffView::Unstaged, None, None).unwrap();
        assert!(unstaged.diff.unwrap().file_index.is_empty());
    }

    #[test]
    fn non_git_folder_still_supports_file_browsing() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), "hello").unwrap();
        assert!(inspect_git(root.path(), GitDiffView::Uncommitted, None, None).unwrap().branch.is_none());
        assert!(code_mode::build_directory_listing(root.path(), "").is_ok());
        assert_eq!(preview_file(root.path(), "note.txt").unwrap().content.as_deref(), Some("hello"));
        assert!(preview_file(root.path(), "../outside.txt").is_err());
    }

    #[test]
    fn writable_folder_os_actions_cannot_resolve_outside_the_exact_grant() {
        let sandbox = tempfile::tempdir().unwrap();
        let allowed = sandbox.path().join("grant");
        std::fs::create_dir_all(allowed.join("nested")).unwrap();
        std::fs::write(allowed.join("nested/file.txt"), "okay").unwrap();
        std::fs::write(sandbox.path().join("outside.txt"), "private").unwrap();
        let allowed = allowed.canonicalize().unwrap();
        assert_eq!(resolve_granted_path(&allowed, "").unwrap(), allowed);
        assert_eq!(resolve_granted_path(&allowed, "nested/file.txt").unwrap(), allowed.join("nested/file.txt"));
        assert!(resolve_granted_path(&allowed, "../outside.txt").is_err());
        assert!(resolve_granted_path(&allowed, "nested/../../outside.txt").is_err());
        #[cfg(windows)] {
            std::os::windows::fs::symlink_file(sandbox.path().join("outside.txt"), allowed.join("nested/link.txt"))
                .ok(); // User may lack the Windows symbolic-link privilege.
            if allowed.join("nested/link.txt").exists() {
                assert!(resolve_granted_path(&allowed, "nested/link.txt").is_err());
            }
        }
        #[cfg(unix)] {
            std::os::unix::fs::symlink(sandbox.path().join("outside.txt"), allowed.join("nested/link.txt")).unwrap();
            assert!(resolve_granted_path(&allowed, "nested/link.txt").is_err());
        }
    }

    #[test]
    fn write_folder_inspection_requires_an_exact_live_main_session_grant() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".into(), temp.path().join("source"));
        std::fs::create_dir_all(&paths.source_root).unwrap();
        paths.ensure_directories().unwrap();
        let project = temp.path().join("project");
        let extra = temp.path().join("extra");
        let sibling = temp.path().join("extra-other");
        for root in [&project, &extra, &sibling] { std::fs::create_dir_all(root).unwrap(); }
        let session = "sess-writable-folder-inspection-main";
        crate::sessions::ensure_session(&paths, session, "Main").unwrap();
        let project_str = project.to_string_lossy().to_string();
        crate::sessions::set_session_workspace_root_raw(&paths, session, Some(project_str.clone())).unwrap();
        crate::sessions::apply_session_root_command(&paths, session, Some(&project_str)).unwrap();
        crate::path_authority::add_additional_root_for_session(&paths, session, &extra.to_string_lossy()).unwrap();
        assert!(authorized_root(&paths, session, &extra.to_string_lossy()).is_ok());
        assert!(authorized_root(&paths, session, &sibling.to_string_lossy()).is_err());
        assert!(authorized_root(&paths, "sess-other", &extra.to_string_lossy()).is_err());
        crate::path_authority::remove_additional_root_for_session(&paths, session, &extra.to_string_lossy()).unwrap();
        assert!(authorized_root(&paths, session, &extra.to_string_lossy()).is_err());
    }
}
