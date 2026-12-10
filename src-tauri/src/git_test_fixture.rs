//! Test-only batching of known fixture-local Git configuration.
//!
//! Keep real `git init`, commits, worktrees, and repository inspection. Only
//! eliminate repeated subprocesses for the ordinary freshly generated config.
//! Unfamiliar configuration, environment overrides, and nonstandard layouts
//! use the caller's original Git commands without modification.
use std::{collections::HashSet, fs, path::Path};

fn git_config_target_overridden() -> bool {
    [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

fn ordinary_fresh_config(source: &str) -> bool {
    let mut lines = source.lines();
    if lines.next() != Some("[core]") {
        return false;
    }
    let mut keys = HashSet::new();
    for line in lines {
        let Some((key, value)) = line.trim().split_once('=') else {
            return false;
        };
        let key = key.trim();
        let value = value.trim();
        let known = match key {
            "repositoryformatversion" => value == "0",
            "bare" => value == "false",
            "filemode" | "logallrefupdates" | "symlinks" | "ignorecase" | "precomposeunicode" => {
                matches!(value, "true" | "false")
            }
            _ => false,
        };
        if !known || !keys.insert(key) {
            return false;
        }
    }
    [
        "repositoryformatversion",
        "bare",
        "filemode",
        "logallrefupdates",
    ]
    .iter()
    .all(|key| keys.contains(key))
}

fn batch_fresh_config(repo: &Path, settings: &[(&str, &str)]) -> bool {
    let git = repo.join(".git");
    let config = git.join("config");
    if !fs::symlink_metadata(&git).is_ok_and(|m| m.file_type().is_dir())
        || !fs::symlink_metadata(&config).is_ok_and(|m| m.file_type().is_file())
        || fs::symlink_metadata(git.join("config.lock")).is_ok()
    {
        return false;
    }
    let Ok(mut source) = fs::read_to_string(&config) else {
        return false;
    };
    if !ordinary_fresh_config(&source) {
        return false;
    }
    let mut keys = HashSet::new();
    for &(key, value) in settings {
        if !matches!(
            key,
            "user.name" | "user.email" | "commit.gpgsign" | "core.autocrlf"
        ) || !keys.insert(key)
            || value.is_empty()
            || value.trim() != value
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'@' | b'_' | b'-'))
        {
            return false;
        }
    }
    // Git's initial core section is retained byte-for-byte; append only known
    // missing values. No includes, duplicate keys, or existing custom config
    // are accepted by the fast path. Each fixture owns a separate repository.
    if !source.ends_with('\n') {
        source.push('\n');
    }
    for section in ["core", "user", "commit"] {
        let mut entries = settings
            .iter()
            .filter_map(|(key, value)| {
                let (group, name) = key.split_once('.')?;
                (group == section).then_some((name, *value))
            })
            .peekable();
        if entries.peek().is_none() {
            continue;
        }
        if section != "core" {
            source.push_str(&format!("[{section}]\n"));
        }
        for (name, value) in entries {
            source.push_str(&format!("\t{name} = {value}\n"));
        }
    }
    // The target is a freshly initialized, exclusively owned test fixture.
    // Never fall back after a failed write (a partial config must fail the test).
    fs::write(&config, source).expect("write fresh fixture Git config");
    true
}

pub(crate) fn configure_fresh_repo(
    repo: &Path,
    settings: &[(&str, &str)],
    mut git_config: impl FnMut(&str, &str),
) {
    if !git_config_target_overridden() && batch_fresh_config(repo, settings) {
        return;
    }
    for &(key, value) in settings {
        git_config(key, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn git_config_file(path: &Path, args: &[&str]) -> Vec<u8> {
        let output = Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(path)
            .args(args)
            .output()
            .expect("git config runs");
        assert!(
            output.status.success(),
            "git config {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    const INITIAL: &str = "[core]\n\trepositoryformatversion = 0\n\tfilemode = false\n\tbare = false\n\tlogallrefupdates = true\n\tignorecase = true\n";
    const SETTINGS: &[(&str, &str)] = &[
        ("user.email", "test@example.com"),
        ("user.name", "Code Dweller Test"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ];

    #[test]
    fn batched_config_has_exact_git_config_semantics() {
        let temp = TempDir::new().unwrap();
        let git = temp.path().join(".git");
        fs::create_dir(&git).unwrap();
        let config = git.join("config");
        let reference = temp.path().join("reference.config");
        fs::write(&config, INITIAL).unwrap();
        fs::write(&reference, INITIAL).unwrap();
        for &(key, value) in SETTINGS {
            git_config_file(&reference, &[key, value]);
        }
        assert!(batch_fresh_config(temp.path(), SETTINGS));
        let parse = |path: &Path| {
            let bytes = git_config_file(path, &["--null", "--list"]);
            let mut entries: Vec<_> = bytes.split(|b| *b == 0).map(|e| e.to_vec()).collect();
            entries.sort();
            entries
        };
        assert_eq!(parse(&config), parse(&reference));
        assert!(
            !batch_fresh_config(temp.path(), SETTINGS),
            "configured repo must not be batched again"
        );
    }

    #[test]
    fn unfamiliar_configs_and_values_use_original_commands() {
        let temp = TempDir::new().unwrap();
        let git = temp.path().join(".git");
        fs::create_dir(&git).unwrap();
        let config = git.join("config");
        for custom in [
            format!("{INITIAL}[user]\n\tname = Existing\n"),
            format!("{INITIAL}[include]\n\tpath = other.config\n"),
            format!("{INITIAL}\tautocrlf = true\n"),
        ] {
            fs::write(&config, &custom).unwrap();
            let mut calls = Vec::new();
            configure_fresh_repo(temp.path(), SETTINGS, |k, v| {
                calls.push((k.to_owned(), v.to_owned()))
            });
            assert_eq!(
                calls,
                SETTINGS
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect::<Vec<_>>()
            );
            assert_eq!(fs::read_to_string(&config).unwrap(), custom);
        }
        fs::write(&config, INITIAL).unwrap();
        assert!(!batch_fresh_config(
            temp.path(),
            &[("user.name", "escaped\nvalue")]
        ));
        assert!(!batch_fresh_config(
            temp.path(),
            &[("user.name", "a"), ("user.name", "b")]
        ));
        assert_eq!(fs::read_to_string(&config).unwrap(), INITIAL);
    }
}
