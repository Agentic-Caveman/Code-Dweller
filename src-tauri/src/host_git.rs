//! Git started by the desktop host must not execute repository-selected programs.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) struct GuardedCommand {
    command: Command,
    _configs: Vec<File>,
    _standalone: Option<tempfile::TempDir>,
}

impl Deref for GuardedCommand {
    type Target = Command;

    fn deref(&self) -> &Self::Target {
        &self.command
    }
}

impl DerefMut for GuardedCommand {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.command
    }
}

fn git_binary(repo: Option<&Path>) -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").ok_or("Git unavailable: PATH is unset")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(if cfg!(windows) { "git.exe" } else { "git" });
        if !candidate.is_file() {
            continue;
        }
        let canonical = candidate
            .canonicalize()
            .map_err(|error| format!("resolve Git executable {}: {error}", candidate.display()))?;
        if repo.is_some_and(|repo| crate::path_safety::contains(repo, &canonical)) {
            return Err(format!(
                "unsafe host Git executable inside the workspace: {}",
                canonical.display()
            ));
        }
        return Ok(canonical);
    }
    Err("Git executable was not found on PATH".to_string())
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

fn base_command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    command.env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR", "USERPROFILE", "HOME"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("GIT_EDITOR", "false")
        .env("GCM_INTERACTIVE", "Never")
        .arg("-c")
        .arg(format!("core.hooksPath={}", null_device()))
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=0")
        .arg("-c")
        .arg("commit.gpgsign=false");
    crate::windows_spawn::mark_no_window(&mut command);
    command
}

fn open_config(path: &Path) -> Result<File, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("inspect Git config {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("unsafe Git config link: {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        if metadata.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(format!("unsafe Git config reparse point: {}", path.display()));
        }
        OpenOptions::new()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(path)
            .map_err(|error| format!("lock Git config {}: {error}", path.display()))
    }
    #[cfg(not(windows))]
    {
        File::open(path).map_err(|error| format!("read Git config {}: {error}", path.display()))
    }
}

fn ensure_plain_directory(path: &Path, label: &str) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("inspect {label} {}: {error}", path.display()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(format!("unsafe {label}: {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(format!("unsafe {label} reparse point: {}", path.display()));
        }
    }
    path.canonicalize()
        .map_err(|error| format!("resolve {label} {}: {error}", path.display()))
}

fn read_locked_text(path: &Path, label: &str) -> Result<(File, String), String> {
    let mut file = open_config(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| format!("read {label} {}: {error}", path.display()))?;
    Ok((file, text))
}

fn resolve_gitdir_pointer(worktree_root: &Path, text: &str) -> Result<PathBuf, String> {
    let line = text.lines().next().unwrap_or_default().trim();
    let raw = line
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("unsafe .git pointer in {}", worktree_root.display()))?;
    let candidate = PathBuf::from(raw);
    let candidate = if candidate.is_absolute() {
        candidate
    } else {
        worktree_root.join(candidate)
    };
    ensure_plain_directory(&candidate, "Git administration directory")
}

fn resolve_relative_admin_path(base: &Path, text: &str, label: &str) -> Result<PathBuf, String> {
    let raw = text.lines().next().unwrap_or_default().trim();
    if raw.is_empty() {
        return Err(format!("empty {label} in {}", base.display()));
    }
    let candidate = PathBuf::from(raw);
    let candidate = if candidate.is_absolute() {
        candidate
    } else {
        base.join(candidate)
    };
    ensure_plain_directory(&candidate, label)
}

struct GitAdmin {
    worktree_root: PathBuf,
    common_config: PathBuf,
    worktree_config: PathBuf,
    authority_files: Vec<File>,
}

/// Discover Git administrative files without asking Git to enter the untrusted
/// repository. This preflight must happen before any repository-scoped Git
/// child exists; otherwise the guard itself can trigger repository-selected
/// programs while trying to decide whether the repository is safe.
fn discover_git_admin(repo: &Path) -> Result<GitAdmin, String> {
    let start = repo
        .canonicalize()
        .map_err(|error| format!("resolve Git workspace {}: {error}", repo.display()))?;
    let mut current = if start.is_dir() {
        start
    } else {
        start.parent().map(Path::to_path_buf).ok_or_else(|| {
            format!("Git workspace has no parent: {}", repo.display())
        })?
    };

    loop {
        let dot_git = current.join(".git");
        if let Ok(metadata) = fs::symlink_metadata(&dot_git) {
            let mut authority_files = Vec::new();
            let git_dir = if metadata.is_dir() {
                ensure_plain_directory(&dot_git, "Git administration directory")?
            } else if metadata.is_file() && !metadata.file_type().is_symlink() {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes()
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                        != 0
                    {
                        return Err(format!("unsafe .git reparse point: {}", dot_git.display()));
                    }
                }
                let (file, text) = read_locked_text(&dot_git, ".git pointer")?;
                authority_files.push(file);
                resolve_gitdir_pointer(&current, &text)?
            } else {
                return Err(format!("unsafe .git entry: {}", dot_git.display()));
            };

            let commondir = git_dir.join("commondir");
            let common_dir = if commondir.exists() {
                let (file, text) = read_locked_text(&commondir, "Git commondir")?;
                authority_files.push(file);
                resolve_relative_admin_path(&git_dir, &text, "Git common administration directory")?
            } else {
                git_dir.clone()
            };
            return Ok(GitAdmin {
                worktree_root: current,
                common_config: common_dir.join("config"),
                worktree_config: git_dir.join("config.worktree"),
                authority_files,
            });
        }

        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }

    Err(format!("not a Git worktree: {}", repo.display()))
}

fn allowed_config_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    // Repository hooks and fsmonitor commands are inert here: base_command
    // overrides core.hooksPath with the null device and core.fsmonitor with false.
    // The repository's own configuration stays untouched.
    if matches!(
        key.as_str(),
        "core.repositoryformatversion"
            | "core.filemode"
            | "core.bare"
            | "core.logallrefupdates"
            | "core.symlinks"
            | "core.ignorecase"
            | "core.autocrlf"
            | "core.eol"
            | "core.safecrlf"
            | "core.longpaths"
            | "core.protectntfs"
            | "core.protecthfs"
            | "core.precomposeunicode"
            | "core.abbrev"
            | "core.quotepath"
            | "core.untrackedcache"
            | "core.compression"
            | "core.fsmonitor"
            | "core.hookspath"
            | "commit.gpgsign"
            | "user.name"
            | "user.email"
            | "extensions.worktreeconfig"
            | "extensions.objectformat"
            | "pull.rebase"
            | "push.default"
            | "remote.pushdefault"
            | "init.defaultbranch"
    ) {
        return true;
    }
    if key.starts_with("branch.") {
        return true;
    }
    if let Some(remote) = key.strip_prefix("remote.") {
        return [".url", ".fetch", ".pushurl", ".tagopt", ".mirror"]
            .iter()
            .any(|suffix| remote.ends_with(suffix));
    }
    false
}

fn check_config(binary: &Path, path: &Path) -> Result<(), String> {
    let git_path = crate::paths::strip_windows_verbatim_prefix(path.to_path_buf());
    let output = base_command(binary)
        .current_dir(std::env::temp_dir())
        .arg("config")
        .arg("--file")
        .arg(&git_path)
        .args(["--no-includes", "--name-only", "--null", "--list"])
        .output()
        .map_err(|error| format!("inspect Git config {}: {error}", path.display()))?;
    if !output.status.success() {
        return Err(format!(
            "inspect Git config {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    for key in output.stdout.split(|byte| *byte == 0).filter(|key| !key.is_empty()) {
        let key = std::str::from_utf8(key)
            .map_err(|_| format!("non-UTF-8 Git config key in {}", path.display()))?;
        if !allowed_config_key(key) {
            return Err(format!(
                "unsafe Git configuration {key} in {}; host Git refused",
                path.display()
            ));
        }
    }
    Ok(())
}

fn config_bool(binary: &Path, path: &Path, key: &str) -> Result<bool, String> {
    let git_path = crate::paths::strip_windows_verbatim_prefix(path.to_path_buf());
    let output = base_command(binary)
        .current_dir(std::env::temp_dir())
        .arg("config")
        .arg("--file")
        .arg(&git_path)
        .args(["--no-includes", "--type=bool", "--get", key])
        .output()
        .map_err(|error| format!("inspect Git config {}: {error}", path.display()))?;
    if !output.status.success() {
        return Ok(false);
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim() == "true")
}

pub(crate) fn repository_root(repo: &Path) -> Result<PathBuf, String> {
    Ok(discover_git_admin(repo)?.worktree_root)
}

/// The safe.directory identity for a Git cwd, or the canonical cwd before
/// `git init` has created repository metadata.
pub(crate) fn safe_directory_root(repo: &Path) -> Result<PathBuf, String> {
    match repository_root(repo) {
        Ok(root) => Ok(root),
        Err(error) if error.starts_with("not a Git worktree:") => repo
            .canonicalize()
            .map(crate::paths::strip_windows_verbatim_prefix)
            .map_err(|error| format!("resolve Git cwd {}: {error}", repo.display())),
        Err(error) => Err(error),
    }
}

pub(crate) fn command(repo: &Path) -> Result<GuardedCommand, String> {
    command_in_root(repo, None)
}

/// Guard a Git worktree whose user-authorized root is narrower than the repo
/// Git discovers. Linked-worktree metadata must stay under that same grant.
pub(crate) fn command_in_root(
    repo: &Path,
    authorized_root: Option<&Path>,
) -> Result<GuardedCommand, String> {
    let binary = git_binary(Some(repo))?;
    let admin = discover_git_admin(repo)?;
    if let Some(authorized_root) = authorized_root {
        let authorized_root = authorized_root
            .canonicalize()
            .map_err(|error| format!("resolve authorized Git root {}: {error}", authorized_root.display()))?;
        for path in [
            &admin.worktree_root,
            admin.common_config.parent().ok_or_else(|| "Git common config has no directory".to_string())?,
            admin.worktree_config.parent().ok_or_else(|| "Git worktree config has no directory".to_string())?,
        ] {
            let identity = crate::path_safety::resolve_for_containment(path);
            let root_identity = crate::path_safety::resolve_for_containment(&authorized_root);
            if !crate::path_safety::is_within(&identity, &root_identity) {
                return Err(format!(
                    "Git worktree or administrative metadata escapes authorized root {}: {}",
                    authorized_root.display(),
                    path.display()
                ));
            }
        }
    }
    let mut configs = admin.authority_files;
    let common = open_config(&admin.common_config)?;
    check_config(&binary, &admin.common_config)?;
    let worktree_config_enabled = config_bool(
        &binary,
        &admin.common_config,
        "extensions.worktreeConfig",
    )?;
    configs.push(common);
    if worktree_config_enabled && admin.worktree_config.exists() {
        let file = open_config(&admin.worktree_config)?;
        check_config(&binary, &admin.worktree_config)?;
        configs.push(file);
    }

    let mut command = base_command(&binary);
    command
        .arg("-C")
        .arg(crate::paths::strip_windows_verbatim_prefix(repo.to_path_buf()));
    Ok(GuardedCommand {
        command,
        _configs: configs,
        _standalone: None,
    })
}

pub(crate) fn standalone_command() -> Result<GuardedCommand, String> {
    let binary = git_binary(None)?;
    let temp = tempfile::tempdir().map_err(|error| format!("create isolated Git cwd: {error}"))?;
    let mut command = base_command(&binary);
    command
        .current_dir(temp.path())
        .env("GIT_CEILING_DIRECTORIES", temp.path());
    Ok(GuardedCommand {
        command,
        _configs: Vec::new(),
        _standalone: Some(temp),
    })
}

pub(crate) fn apply_extra_env(command: &mut Command, env: &[(&str, OsString)]) -> Result<(), String> {
    for (key, value) in env {
        if matches!(
            *key,
            "GIT_INDEX_FILE"
                | "GIT_AUTHOR_NAME"
                | "GIT_AUTHOR_EMAIL"
                | "GIT_COMMITTER_NAME"
                | "GIT_COMMITTER_EMAIL"
        ) {
            command.env(key, value);
        } else if *key != "GIT_CONFIG_GLOBAL" && *key != "GIT_CONFIG_NOSYSTEM" {
            return Err(format!("unsafe host Git environment override: {key}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ordinary_git(root: &Path, args: &[&str]) {
        let mut command = std::process::Command::new("git");
        command.env_clear();
        for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR", "USERPROFILE", "HOME"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let output = command
            .env("GIT_CONFIG_GLOBAL", null_device())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", "false")
            .env("GCM_INTERACTIVE", "Never")
            .arg("-c")
            .arg("maintenance.auto=0")
            .arg("-c")
            .arg("gc.auto=0")
            .arg("-c")
            .arg("core.fsmonitor=false")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn write_repo_fsmonitor_config(root: &Path, value: &str) {
        let path = root.join(".git").join("config");
        let source = fs::read_to_string(&path).unwrap();
        let mut output = String::new();
        let mut in_core = false;
        let mut wrote = false;
        for line in source.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                if in_core && !wrote {
                    output.push_str(&format!("\tfsmonitor = {value}\n"));
                    wrote = true;
                }
                in_core = trimmed.eq_ignore_ascii_case("[core]");
            }
            if in_core
                && trimmed
                    .split_once('=')
                    .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("fsmonitor"))
            {
                if !wrote {
                    output.push_str(&format!("\tfsmonitor = {value}\n"));
                    wrote = true;
                }
                continue;
            }
            output.push_str(line);
            output.push('\n');
        }
        if in_core && !wrote {
            output.push_str(&format!("\tfsmonitor = {value}\n"));
            wrote = true;
        }
        if !wrote {
            output.push_str(&format!("\n[core]\n\tfsmonitor = {value}\n"));
        }
        fs::write(path, output).unwrap();
    }

    #[test]
    fn fsmonitor_neutralization_preflight_never_executes_repository_programs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        ordinary_git(&root, &["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &root, &[("user.email", "test@example.com"), ("user.name", "Code Dweller Test")],
            |key, value| { ordinary_git(&root, &["config", key, value]); },
        );
        fs::write(root.join("tracked.txt"), "tracked\n").unwrap();
        ordinary_git(&root, &["add", "-A"]);
        ordinary_git(&root, &["commit", "-m", "initial"]);

        let marker = root.join("fsmonitor-fired.txt");
        let script = root.join("fsmonitor-probe");
        let marker_for_shell = crate::paths::strip_windows_verbatim_prefix(marker.clone())
            .to_string_lossy()
            .replace('\\', "/");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf 'pid=%s ppid=%s argv=%s\\n' \"$$\" \"$PPID\" \"$*\" > \"{marker_for_shell}\"\ntr '\\0' ' ' < /proc/$PPID/cmdline >> \"{marker_for_shell}\" 2>/dev/null || true\nprintf /\n"
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let script_for_git = crate::paths::strip_windows_verbatim_prefix(script)
            .to_string_lossy()
            .replace('\\', "/");
        write_repo_fsmonitor_config(&root, &script_for_git);

        let assert_quiet = |phase: &str| {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if marker.exists() {
                let detail = fs::read_to_string(&marker)
                    .unwrap_or_else(|_| "<marker unreadable>".to_string());
                panic!(
                    "{phase} executed repository fsmonitor asynchronously: {detail}"
                );
            }
        };
        assert_quiet("fsmonitor setup");

        let binary = git_binary(Some(&root)).unwrap();
        assert_quiet("git binary lookup");
        let admin = discover_git_admin(&root).unwrap();
        assert_quiet("Git admin discovery");
        let common = open_config(&admin.common_config).unwrap();
        assert_quiet("opening repository config");
        check_config(&binary, &admin.common_config).unwrap();
        assert_quiet("repository config validation");
        let _ = config_bool(
            &binary,
            &admin.common_config,
            "extensions.worktreeConfig",
        )
        .unwrap();
        assert_quiet("worktree-config detection");
        drop(common);

        let mut command = command(&root).unwrap();
        assert_quiet("guarded command construction");
        let output = command.args(["rev-parse", "HEAD"]).output().unwrap();
        assert!(output.status.success());
        assert_quiet("guarded rev-parse HEAD");
    }
}
