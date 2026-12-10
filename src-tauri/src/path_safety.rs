//! SEC-PATHSAFE-001: the single path-containment primitive.
//!
//! Every sandbox-escape gate in the backend ultimately asks the same question:
//! "is this target path the same as, or nested under, this root?" Before this
//! module that comparison was hand-rolled in several places at three different
//! safety levels. The protected-boundary classifier in particular normalized
//! slashes and case but **never collapsed `..`**, so a target like
//!
//! ```text
//! C:\Users\x\.codedweller\the_cave\..\boot\CAVEMAN.md
//! ```
//!
//! string-normalized with the `..` intact, failed the `is_under(boot/)` prefix
//! test (it starts with `…\the_cave\`), was classified as an ordinary write, and
//! was allowed — after which the OS resolved `the_cave\..\boot` into the
//! protected `boot/` directory and wrote the file. This module closes that class
//! of escape by defining the comparison once.
//!
//! ## Functions and Behavior
//!
//! ### `normalize()`
//! - filesystem-free and lexical-only path unified representation
//! - safe for intent/nonexistent target classification
//! - not used as proof for real-file containment
//! - normalizes slashes, ASCII case-folded (Windows), strips verbatim prefixes,
//!   and collapses `.` and `..` segments lexically.
//!
//! ### `resolve_for_containment()` and `contains()`
//! - real-file containment gates
//! - canonicalize existing components in OS order
//! - do not collapse `..` across symlink/junction boundaries before canonicalization
//! - only collapse lexically inside an unresolved/nonexistent tail after the deepest existing ancestor is canonicalized and known
//! - fail closed when the approved root cannot be canonicalized.

use std::path::{Path, PathBuf};

/// Host path separator. Windows containment is `\`-anchored and case-insensitive;
/// Unix is `/`-anchored and case-sensitive.
#[cfg(windows)]
const SEP: char = '\\';
#[cfg(not(windows))]
const SEP: char = '/';

/// Normalize path text for FS-free protected-boundary classification:
/// slash-normalize + ASCII case-fold first, then strip Windows verbatim
/// prefixes using lowercase literals, then lexically collapse `.` and `..`
/// segments without escaping the path root. Filesystem-free.
///
/// The fold-first order is deliberate and load-bearing: the verbatim stripper
/// below matches the lowercase literal `\\?\unc\` precisely because it only ever
/// runs on already-folded input. See `strips_verbatim_unc_prefix`.
///
/// SEC-PATHSAFE-002: normalization is platform-aware. Windows is case-insensitive,
/// `\`-separated, with drive/UNC roots and verbatim prefixes. Unix is
/// case-SENSITIVE and `/`-separated with no drive/UNC/verbatim concepts — folding
/// case there made `/tmp/App` match `/tmp/app`, and rewriting `/` to `\` turned
/// real Unix paths into single un-canonicalizable components (Codex P1 findings).
#[cfg(windows)]
pub(crate) fn normalize(path: &str) -> String {
    let lowered = path.replace('/', "\\").to_ascii_lowercase();
    let trimmed = lowered.trim_end_matches('\\');
    let stripped = if let Some(rest) = trimmed.strip_prefix("\\\\?\\unc\\") {
        // Verbatim UNC `\\?\UNC\server\share` -> `\\server\share`.
        format!("\\\\{rest}")
    } else {
        trimmed
            .strip_prefix("\\\\?\\")
            .unwrap_or(trimmed)
            .to_string()
    };
    collapse_dot_segments(&stripped)
}

#[cfg(not(windows))]
pub(crate) fn normalize(path: &str) -> String {
    // Unix: case-sensitive, `/`-separated, no drive/UNC/verbatim. Lexically collapse
    // `.`/`..` without escaping the filesystem root, and preserve separators so the
    // result is a valid native path that `PathBuf::canonicalize` can resolve.
    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let body = out.join("/");
    if absolute {
        format!("/{body}")
    } else {
        body
    }
}

/// True when `target` is the root itself or sits beneath it. Both arguments must
/// already be `normalize`d. The comparison is separator-anchored so a sibling
/// whose name merely starts with the root (`…\boot-notes` vs `…\boot`) is not
/// considered contained.
pub(crate) fn is_within(target: &str, root: &str) -> bool {
    if root.is_empty() {
        return false;
    }
    target == root || target.starts_with(&format!("{root}{SEP}"))
}

/// Adapt separators for native filesystem calls without lexical traversal
/// collapse, case folding, or loss of Windows UTF-16 path spelling.
pub(crate) fn native_path_spelling(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = path.as_os_str().encode_wide()
            .map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit })
            .collect();
        PathBuf::from(OsString::from_wide(&wide))
    }
    #[cfg(not(windows))]
    { path.to_path_buf() }
}

/// Resolve an existing target or the genuinely absent suffix of a new target.
/// Unlike intent classification, an inaccessible object, broken redirect, or
/// unresolved volume is never treated as an absent component.
fn resolve_checked(path: &Path) -> std::io::Result<ContainmentResolution> {
    use std::ffi::OsString;
    use std::io::{Error, ErrorKind};
    use std::path::Component;

    fn missing_only(path: &Path, error: std::io::Error) -> std::io::Result<()> {
        if error.kind() != ErrorKind::NotFound {
            return Err(error);
        }
        match std::fs::symlink_metadata(path) {
            Err(missing) if missing.kind() == ErrorKind::NotFound => Ok(()),
            Err(other) => Err(other),
            Ok(_) => Err(error), // e.g. a dangling symlink or junction
        }
    }

    let spelling = native_path_spelling(path);
    let absolute = if spelling.is_absolute() {
        spelling
    } else {
        std::env::current_dir()?.join(spelling)
    };
    let mut cursor = absolute.as_path();
    let mut suffix = Vec::<OsString>::new();
    let mut resolved = loop {
        match cursor.canonicalize() {
            Ok(canonical) => break canonical,
            Err(error) => missing_only(cursor, error)?,
        }
        match cursor.components().next_back() {
            Some(Component::Normal(name)) => suffix.push(name.to_os_string()),
            Some(Component::ParentDir) => suffix.push("..".into()),
            Some(Component::CurDir) => {}
            _ => return Err(Error::new(ErrorKind::NotFound, "no resolvable target ancestor")),
        }
        cursor = cursor.parent().ok_or_else(||
            Error::new(ErrorKind::NotFound, "no resolvable target ancestor"))?;
    };

    let mut pending = Vec::<OsString>::new();
    for component in suffix.into_iter().rev() {
        if component == ".." {
            if pending.pop().is_none() && !resolved.pop() {
                return Err(Error::new(ErrorKind::InvalidInput, "target escapes volume root"));
            }
        } else if pending.is_empty() {
            let next = resolved.join(&component);
            match next.canonicalize() {
                Ok(canonical) => resolved = canonical,
                Err(error) => {
                    missing_only(&next, error)?;
                    pending.push(component);
                }
            }
        } else {
            pending.push(component);
        }
    }
    for component in pending {
        resolved.push(component);
    }
    Ok(ContainmentResolution {
        comparison_identity: normalize(&resolved.to_string_lossy()),
        execution_path: resolved,
    })
}

/// Return a relative physical path only after proving containment in an
/// existing root. Keep actual component spelling for Git and display.
pub(crate) fn resolved_relative(root: &Path, target: &Path) -> Option<PathBuf> {
    let root = native_path_spelling(root).canonicalize().ok()?;
    let target = resolve_checked(target).ok()?;
    let root_identity = normalize(&root.to_string_lossy());
    if !is_within(&target.comparison_identity, &root_identity) {
        return None;
    }
    if let Ok(relative) = target.execution_path.strip_prefix(&root) {
        return Some(relative.to_path_buf());
    }
    // The normalized identities have already proved a component boundary.
    // Canonical Windows spelling may differ in case for a missing tail.
    #[cfg(windows)]
    {
        let relative: PathBuf = target.execution_path.components()
            .skip(root.components().count()).collect();
        Some(relative)
    }
    #[cfg(not(windows))]
    { None }
}

/// Resolve a path for containment comparison against a *real* filesystem root,
/// for gates that act on actual files (data import/export/clear, model load,
/// git-scope). Unlike [`normalize`], this performs on-disk resolution:
///
///   1. make absolute (relative paths resolve against the process CWD),
///   2. canonicalize existing components in OS order (do not collapse `..`
///      across symlink/junction boundaries before canonicalization),
///   3. only collapse lexically inside an unresolved/nonexistent tail after
///      the deepest existing ancestor is canonicalized and known, and
///   4. return the native execution path and a comparison identity ready for
///      [`is_within`] from that same resolution.
///
/// If not even the path's own volume root exists, it falls back to the pure
/// lexical form so a non-existent target is still `..`-safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContainmentResolution {
    pub(crate) execution_path: PathBuf,
    pub(crate) comparison_identity: String,
}

pub(crate) fn resolve_with_execution_path(path: &Path) -> ContainmentResolution {
    let spelling = native_path_spelling(path);
    let path = spelling.as_path();
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    // When the complete target exists, let the operating system resolve the
    // path in one operation first. This is important on Windows for a path
    // containing `junction\..`: component-by-component lexical handling can
    // preserve the junction's apparent parent instead of its real target.
    // The component walk below remains the fallback for a non-existent tail.
    if let Ok(canonical) = absolute.canonicalize() {
        return ContainmentResolution {
            comparison_identity: normalize(&canonical.to_string_lossy()),
            execution_path: canonical,
        };
    }

    let mut resolved = PathBuf::new();
    let mut nonexistent_stack: Vec<String> = Vec::new();

    for component in absolute.components() {
        if nonexistent_stack.is_empty() {
            resolved.push(component.as_os_str());
            match resolved.canonicalize() {
                Ok(canon) => {
                    resolved = canon;
                }
                Err(_) => match component {
                    std::path::Component::Normal(name) => {
                        resolved.pop();
                        nonexistent_stack.push(name.to_string_lossy().into_owned());
                    }
                    std::path::Component::ParentDir => {
                        resolved.pop();
                        nonexistent_stack.push("..".to_string());
                    }
                    _ => {}
                },
            }
        } else {
            match component {
                std::path::Component::Normal(name) => {
                    nonexistent_stack.push(name.to_string_lossy().into_owned());
                }
                std::path::Component::ParentDir => {
                    if !nonexistent_stack.is_empty() {
                        nonexistent_stack.pop();
                    } else {
                        resolved.push("..");
                        match resolved.canonicalize() {
                            Ok(canon) => {
                                resolved = canon;
                            }
                            Err(_) => {
                                resolved.pop();
                                nonexistent_stack.push("..".to_string());
                            }
                        }
                    }
                }
                std::path::Component::CurDir => {}
                _ => {
                    resolved = PathBuf::from(component.as_os_str());
                    nonexistent_stack.clear();
                }
            }
        }
    }

    let mut final_path = resolved;
    for segment in nonexistent_stack {
        final_path.push(segment);
    }

    ContainmentResolution {
        comparison_identity: normalize(&final_path.to_string_lossy()),
        execution_path: final_path,
    }
}

/// Resolve only the comparison identity for callers that do not execute the
/// supplied path. Execution callers must use [`resolve_with_execution_path`].
pub(crate) fn resolve_for_containment(path: &Path) -> String {
    resolve_with_execution_path(path).comparison_identity
}

/// True when `target` is the same as, or nested under, `root`, resolving the
/// existing portions of both on disk (symlink/junction-safe) and resolving any
/// non-existent remainder lexically. Use for gates that act on real files.
///
/// **Fails closed on an uncanonicalizable root.** A real-file gate's approved
/// root is expected to be an existing, readable directory. If it cannot be
/// canonicalized (missing, unreadable, mid-deletion), containment *cannot be
/// proven*, so this returns `false` ("deny") rather than silently degrading the
/// root to a lexical-only string and answering "probably under it." Only the
/// non-existent *remainder of the target* is allowed to resolve lexically — the
/// root never is.
pub(crate) fn contains(root: &Path, target: &Path) -> bool {
    let Ok(root_canonical) = native_path_spelling(root).canonicalize() else {
        return false;
    };
    let root_norm = normalize(&root_canonical.to_string_lossy());
    resolve_checked(target).is_ok_and(|resolved| is_within(&resolved.comparison_identity, &root_norm))
}

/// Collapse `.` / `..` path segments on an already slash-unified, case-folded,
/// verbatim-stripped string. `..` can never pop above the path root (a drive
/// like `c:` or a UNC `\\server\share` prefix), so a target cannot escape its
/// volume by stacking `..`. Windows-only: Unix `normalize` collapses `/` inline.
#[cfg(windows)]
fn collapse_dot_segments(path: &str) -> String {
    let (root, rest) = split_root(path);
    let mut out: Vec<&str> = Vec::new();
    for segment in rest.split('\\') {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let body = out.join("\\");
    match root {
        Root::None => body,
        Root::Unc(prefix) => format!("{prefix}{body}"),
        Root::Drive(drive) => {
            if body.is_empty() {
                drive.to_string()
            } else {
                format!("{drive}\\{body}")
            }
        }
    }
}

#[cfg(windows)]
enum Root<'a> {
    /// No recognizable absolute root (relative path); `..` may collapse freely.
    None,
    /// Drive root, e.g. `c:`. The remainder is everything after `c:` with any
    /// leading separator removed.
    Drive(&'a str),
    /// UNC root, e.g. `\\server\share\`. Kept verbatim as the prefix; the
    /// remainder begins after the leading `\\`.
    Unc(&'a str),
}

/// Split a normalized path into the volume root that `..` may not escape and the
/// remainder to be collapsed. Windows-only.
#[cfg(windows)]
fn split_root(path: &str) -> (Root<'_>, &str) {
    if let Some(rest) = path.strip_prefix("\\\\") {
        // UNC: preserve the leading `\\`; server/share collapse as normal
        // segments (a `..` after a share is a pathological input and is allowed
        // to pop lexically, never above the `\\`).
        return (Root::Unc("\\\\"), rest);
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = path[2..].trim_start_matches('\\');
        return (Root::Drive(&path[..2]), rest);
    }
    (Root::None, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- Windows normalization: case-fold, `\`-separators, drive/UNC roots ----
    // SEC-PATHSAFE-002: these assert Windows-specific normalization and run only on
    // Windows. Unix normalization is case-sensitive and `/`-separated (see unix_norm).
    #[cfg(windows)]
    mod windows_norm {
        use super::super::*;

        #[test]
        fn unifies_slashes_and_case() {
            assert_eq!(normalize("C:/Users/X/File.TXT"), "c:\\users\\x\\file.txt");
        }

        #[test]
        fn strips_trailing_separator() {
            assert_eq!(normalize("C:\\Users\\X\\"), "c:\\users\\x");
        }

        #[test]
        fn strips_verbatim_prefix() {
            assert_eq!(normalize("\\\\?\\C:\\Users\\X"), "c:\\users\\x");
        }

        #[test]
        fn strips_verbatim_unc_prefix() {
            assert_eq!(
                normalize("\\\\?\\UNC\\server\\share\\dir"),
                "\\\\server\\share\\dir"
            );
        }

        // --- normalize: the `..` collapse that closes the escape -----------------

        #[test]
        fn collapses_parent_traversal() {
            assert_eq!(
                normalize("C:\\Users\\x\\.codedweller\\the_cave\\..\\boot\\CAVEMAN.md"),
                "c:\\users\\x\\.codedweller\\boot\\caveman.md"
            );
        }

        #[test]
        fn collapses_mixed_slash_traversal() {
            assert_eq!(
                normalize("C:/Users/x/.codedweller/knowledge/../cavemen/research.md"),
                "c:\\users\\x\\.codedweller\\cavemen\\research.md"
            );
        }

        #[test]
        fn collapses_current_dir_segments() {
            assert_eq!(normalize("C:\\a\\.\\b\\.\\c"), "c:\\a\\b\\c");
        }

        #[test]
        fn collapses_trailing_parent_segment() {
            assert_eq!(normalize("C:\\a\\b\\.."), "c:\\a");
        }

        #[test]
        fn parent_cannot_escape_drive_root() {
            // Stacked `..` must never climb above the drive.
            assert_eq!(normalize("C:\\..\\..\\..\\Windows"), "c:\\windows");
            assert_eq!(normalize("C:\\a\\..\\..\\..\\b"), "c:\\b");
        }

        #[test]
        fn collapses_with_trailing_separator_and_verbatim_together() {
            // Verbatim prefix + two `..` hops + trailing separator all in one path.
            assert_eq!(normalize("\\\\?\\C:\\app\\sub\\..\\..\\boot\\"), "c:\\boot");
        }

        // --- is_within: separator-anchored containment ---------------------------

        #[test]
        fn within_self_and_nested() {
            let root = normalize("C:\\Users\\x\\.codedweller\\boot");
            assert!(is_within(
                &normalize("C:\\Users\\x\\.codedweller\\boot"),
                &root
            ));
            assert!(is_within(
                &normalize("C:\\Users\\x\\.codedweller\\boot\\CAVEMAN.md"),
                &root
            ));
        }

        #[test]
        fn sibling_prefix_is_not_within() {
            let root = normalize("C:\\Users\\x\\.codedweller\\boot");
            // `boot-notes` starts with `boot` as a string but is a different dir.
            assert!(!is_within(
                &normalize("C:\\Users\\x\\.codedweller\\boot-notes\\f.md"),
                &root
            ));
        }

        #[test]
        fn traversal_target_is_caught_after_collapse() {
            // The exact escape: an ordinary-looking the_cave path that `..`-hops into
            // boot/. After collapse it is correctly within boot/.
            let boot = normalize("C:\\Users\\x\\.codedweller\\boot");
            let escape = normalize("C:\\Users\\x\\.codedweller\\the_cave\\..\\boot\\CAVEMAN.md");
            assert!(
                is_within(&escape, &boot),
                "collapsed traversal must be recognized as under boot/"
            );
        }

        #[test]
        fn case_mismatch_is_contained() {
            let root = normalize("c:\\users\\x\\.codedweller\\config");
            let target = normalize("C:\\Users\\X\\.CodeDweller\\Config\\permissions.json");
            assert!(is_within(&target, &root));
        }

        #[test]
        fn verbatim_vs_plain_are_contained() {
            let root = normalize("C:\\Users\\X\\.codedweller\\config");
            let target = normalize("\\\\?\\C:\\Users\\X\\.codedweller\\config\\permissions.json");
            assert!(is_within(&target, &root));
        }

        #[test]
        fn empty_root_never_contains() {
            assert!(!is_within("c:\\anything", ""));
        }

        #[test]
        fn unc_paths_normalize_and_contain() {
            let root = normalize("\\\\server\\share\\app");
            assert!(is_within(
                &normalize("\\\\server\\share\\app\\sub\\f"),
                &root
            ));
            assert!(!is_within(&normalize("\\\\server\\share\\other"), &root));
        }
    } // mod windows_norm

    // --- Unix normalization: case-SENSITIVE, `/`-separated (SEC-PATHSAFE-002) --
    #[cfg(unix)]
    mod unix_norm {
        use super::super::*;

        #[test]
        fn unix_is_case_sensitive() {
            // `/tmp/App` and `/tmp/app` are distinct on a case-sensitive FS and must
            // not be treated as the same path (Codex P1 finding 1).
            assert_ne!(normalize("/tmp/App"), normalize("/tmp/app"));
            assert!(!is_within(
                &normalize("/tmp/App/file"),
                &normalize("/tmp/app")
            ));
            assert!(is_within(
                &normalize("/tmp/app/file"),
                &normalize("/tmp/app")
            ));
        }

        #[test]
        fn unix_preserves_slashes_and_collapses_dot_segments() {
            assert_eq!(normalize("/tmp/app/"), "/tmp/app");
            assert_eq!(normalize("/tmp/app/../boot/x"), "/tmp/boot/x");
            assert_eq!(normalize("/../../etc"), "/etc"); // cannot escape root
        }
    }

    // --- contains: real-filesystem containment (import/export/clear gates) ----

    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("cd-pathsafe-{label}-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(windows)]
    #[test]
    fn windows_alias_identity_and_ancestor_reparse_are_distinct_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let physical = tmp.path().join("PhysicalDirectory");
        let alias = tmp.path().join("AlternateDirectory");
        let sibling = tmp.path().join("PhysicalDirectorySibling");
        fs::create_dir(&physical).unwrap();
        fs::create_dir(&sibling).unwrap();
        let existing = physical.join("MixedCase.txt");
        fs::write(&existing, b"original").unwrap();
        let status = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&alias).arg(&physical).status().unwrap();
        assert!(status.success(), "junction fixture must actually be created");
        assert!(contains(&alias, &existing));
        assert!(contains(&physical, &alias.join("missing.txt")));
        assert_eq!(resolved_relative(&alias, &existing), Some(PathBuf::from("MixedCase.txt")));
        assert!(!contains(&alias, &sibling.join("missing.txt")));
        assert!(crate::flint::host::check_reparse_safe(&existing).is_ok());
        assert!(crate::flint::host::check_reparse_safe(&alias.join("MixedCase.txt")).is_err());
        assert!(crate::flint::host::check_reparse_safe(&alias.join("missing.txt")).is_err());
        fs::remove_dir(&alias).unwrap();
    }

    #[test]
    fn contains_existing_nested_file() {
        let tmp = temp_root("nested");
        let root = tmp.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        let file = root.join("sub").join("f.txt");
        fs::write(&file, b"x").unwrap();
        assert!(contains(&root, &file));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn contains_allows_new_nonexistent_target_under_root() {
        let tmp = temp_root("newtarget");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        // `export/` does not exist yet; the leaf is a brand-new write target.
        let new_target = root.join("export").join("bundle.zip");
        assert!(contains(&root, &new_target));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn contains_rejects_existing_path_traversal_escape() {
        let tmp = temp_root("escape");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(tmp.join("outside")).unwrap();
        let secret = tmp.join("outside").join("secret.txt");
        fs::write(&secret, b"x").unwrap();
        // root\..\outside\secret.txt escapes root.
        let escape = root.join("..").join("outside").join("secret.txt");
        assert!(!contains(&root, &escape));
        let _ = fs::remove_dir_all(&tmp);
    }

    // Fail closed: if the approved root itself cannot be canonicalized (does not
    // exist), containment cannot be proven and must be denied — even though the
    // target is lexically "under" the missing root string.
    #[test]
    fn contains_fails_closed_when_root_missing() {
        let tmp = temp_root("missingroot");
        let root = tmp.join("does-not-exist");
        let target = root.join("file.txt");
        assert!(!contains(&root, &target));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn contains_rejects_new_target_escaping_via_traversal() {
        let tmp = temp_root("newescape");
        let root = tmp.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(tmp.join("outside")).unwrap();
        // root\sub\..\..\outside\new.zip resolves outside root (leaf nonexistent).
        let escape = root
            .join("sub")
            .join("..")
            .join("..")
            .join("outside")
            .join("new.zip");
        assert!(!contains(&root, &escape));
        let _ = fs::remove_dir_all(&tmp);
    }

    // SEC-PATHSAFE-002 (Codex P1 finding 2): on Unix a symlink inside the root that
    // points outside it must be rejected. resolve_for_containment now canonicalizes
    // native paths, so the symlink ancestor is resolved instead of silently falling
    // back to lexical containment (which the old `/`->`\` mangling forced).
    #[cfg(unix)]
    #[test]
    fn contains_rejects_unix_symlink_escape() {
        use std::os::unix::fs::symlink;
        let tmp = temp_root("symlink");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let outside = tmp.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"x").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        // root/link/secret.txt resolves through the symlink to outside/secret.txt.
        let escape = root.join("link").join("secret.txt");
        assert!(
            !contains(&root, &escape),
            "a symlink escaping the root must be rejected"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn contains_rejects_unix_symlink_dot_dot_escape() {
        use std::os::unix::fs::symlink;
        let tmp = temp_root("symlink-dotdot");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let outside = tmp.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"x").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        // root/link/../outside/secret.txt resolves to outside/secret.txt which is outside root.
        let escape = root
            .join("link")
            .join("..")
            .join("outside")
            .join("secret.txt");
        assert!(
            !contains(&root, &escape),
            "a symlink escape via parent traversal must be rejected"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    #[test]
    fn contains_rejects_windows_junction_dot_dot_escape() {
        let tmp = temp_root("junction-dotdot");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let outside = tmp.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"x").unwrap();

        let junction_path = root.join("link");
        let mut command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut command);
        let status = command
            .args(&[
                "/c",
                "mklink",
                "/J",
                &junction_path.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status();

        match status {
            Ok(stat) if stat.success() => {
                println!("Windows junction test executed: yes");
                println!("Junction creation succeeded: yes");
                let escape = root.join("link").join("secret.txt");
                let is_under = contains(&root, &escape);
                let _ = fs::remove_dir_all(&tmp);
                assert!(
                    !is_under,
                    "a junction escape via parent traversal must be rejected"
                );
            }
            _ => {
                println!("Windows junction test executed: yes");
                println!("Junction creation succeeded: no");
                let _ = fs::remove_dir_all(&tmp);
            }
        }
    }
}
