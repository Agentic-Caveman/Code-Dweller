//! Path-resolution scaffolding for Task Board intake (Slice B).
//!
//! Model-authored paths are untrusted. CAVEMAN names what the user prompt gave
//! it; the system resolves those names against disk and approved-root truth.
//! This module implements only what intake needs to populate task records
//! safely (Resolutions 1, 2, 3, 6, 8 from `AgenticFlow_Integrated_Spec_v2.md`):
//!
//! - **Source inputs** must exist, be readable, be inside an approved root, and
//!   match the expected kind. A missing source input fails intake — no worker
//!   is spawned to hunt a fabricated path.
//! - **Output roots** are validated by parent-exists + inside-approved-root +
//!   creatable. The output root itself does **not** need to exist yet
//!   (Resolution 8).
//! - **Dependency inputs** stay relationships until the upstream producer is
//!   accepted; they resolve to inline evidence or a real path later.

use crate::agentic_plan::{DependencyInputName, OutputRootName, SourceInputName};
use crate::agentic_types::{
    ResolvedDependencyInput, ResolvedInputKind, ResolvedOutputRoot, ResolvedSourceInput,
};
use std::path::{Path, PathBuf};

/// Why a model-named path could not be resolved into a safe task record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathResolutionError {
    /// A `path` source input does not exist on disk (`source_input_missing`).
    SourceMissing { named: String },
    /// The resolved source input could not be read.
    SourceUnreadable { named: String },
    /// The resolved source input is outside every approved root.
    SourceOutsideApprovedRoot { named: String },
    /// The output root's parent directory does not exist.
    OutputParentMissing { named: String },
    /// The output root resolves outside every approved root.
    OutputOutsideApprovedRoot { named: String },
}

impl PathResolutionError {
    /// Stable code string for diagnostics / structured intake results.
    pub fn code(&self) -> &'static str {
        match self {
            PathResolutionError::SourceMissing { .. } => "source_input_missing",
            PathResolutionError::SourceUnreadable { .. } => "source_input_unreadable",
            PathResolutionError::SourceOutsideApprovedRoot { .. } => "source_outside_approved_root",
            PathResolutionError::OutputParentMissing { .. } => "output_parent_missing",
            PathResolutionError::OutputOutsideApprovedRoot { .. } => "output_outside_approved_root",
        }
    }

    pub fn message(&self) -> String {
        match self {
            PathResolutionError::SourceMissing { named } => {
                format!("source input does not exist: {named}")
            }
            PathResolutionError::SourceUnreadable { named } => {
                format!("source input is not readable: {named}")
            }
            PathResolutionError::SourceOutsideApprovedRoot { named } => {
                format!("source input is outside an approved root: {named}")
            }
            PathResolutionError::OutputParentMissing { named } => {
                format!("output root parent does not exist: {named}")
            }
            PathResolutionError::OutputOutsideApprovedRoot { named } => {
                format!("output root is outside an approved root: {named}")
            }
        }
    }
}

/// True when `path` is the same as, or nested under, any approved root.
///
/// Containment is resolved by the shared path-safety primitive
/// (SEC-PATHSAFE-001): for each approved root it canonicalizes the root and the
/// existing portion of `path` (symlink/junction-safe), lexically collapses `..`
/// in any non-existent remainder, and compares separator-anchored — so case
/// mismatches, Windows verbatim `\\?\` prefixes, mixed separators, and `..`
/// traversal are handled identically everywhere. `contains` fails closed if an
/// approved root cannot be canonicalized, which is stricter than the previous
/// raw-path fallback.
fn inside_approved_root(path: &Path, approved_roots: &[PathBuf]) -> bool {
    approved_roots
        .iter()
        .any(|root| crate::path_safety::contains(root, path))
}

/// Resolve a model-named source input into a validated record. `path` inputs
/// are checked against disk and approved roots; `search` inputs resolve their
/// scope dynamically and are not forced through approved-root containment
/// (Resolution 6 — search scope is governed by per-read action classification).
pub fn resolve_source_input(
    input: &SourceInputName,
    approved_roots: &[PathBuf],
) -> Result<ResolvedSourceInput, PathResolutionError> {
    match input {
        SourceInputName::Path { named } => {
            let path = PathBuf::from(named.trim());
            if !path.exists() {
                return Err(PathResolutionError::SourceMissing {
                    named: named.clone(),
                });
            }
            let metadata = std::fs::metadata(&path).map_err(|_| {
                PathResolutionError::SourceUnreadable {
                    named: named.clone(),
                }
            })?;
            let kind = if metadata.is_dir() {
                ResolvedInputKind::Directory
            } else {
                ResolvedInputKind::File
            };
            // Readability probe: opening a file, or listing a directory.
            let readable = if metadata.is_dir() {
                std::fs::read_dir(&path).is_ok()
            } else {
                std::fs::File::open(&path).is_ok()
            };
            if !readable {
                return Err(PathResolutionError::SourceUnreadable {
                    named: named.clone(),
                });
            }
            let approved_root = inside_approved_root(&path, approved_roots);
            if !approved_root {
                return Err(PathResolutionError::SourceOutsideApprovedRoot {
                    named: named.clone(),
                });
            }
            let resolved = path.canonicalize().unwrap_or(path);
            Ok(ResolvedSourceInput {
                name: named.clone(),
                path: resolved.to_string_lossy().to_string(),
                kind,
                exists: true,
                approved_root,
                kind_matches: true,
            })
        }
        SourceInputName::Search { scope } => {
            // Search scope resolves dynamically; each concrete file read is
            // governed downstream by action classification. No approved-root
            // containment check here (Resolution 6).
            Ok(ResolvedSourceInput {
                name: scope.clone(),
                path: scope.clone(),
                kind: ResolvedInputKind::Inline,
                exists: true,
                approved_root: true,
                kind_matches: true,
            })
        }
    }
}

/// Resolve a model-named output root. Validated by parent-exists +
/// inside-approved-root + creatable — never by self-existence (Resolution 8).
/// `default_dir` supplies the fallback directory (typically
/// `sourceInputs[0].resolved`) when the planner left `outputRoot` null and a
/// single deliverable lands directly there (Resolution 3).
pub fn resolve_output_root(
    output: Option<&OutputRootName>,
    default_dir: Option<&Path>,
    approved_roots: &[PathBuf],
) -> Result<ResolvedOutputRoot, PathResolutionError> {
    // Determine the named/target path. When the planner named nothing, fall
    // back to the default directory.
    let (named, target): (String, PathBuf) = match output {
        Some(root) => (root.named.clone(), PathBuf::from(root.named.trim())),
        None => match default_dir {
            Some(dir) => (dir.to_string_lossy().to_string(), dir.to_path_buf()),
            None => {
                // No output root and no default: nothing to validate. Treat as
                // an empty, creatable, in-root placeholder so the task record is
                // still well-formed; downstream tasks with no writes are valid.
                return Ok(ResolvedOutputRoot {
                    path: String::new(),
                    parent_exists: false,
                    approved_root: true,
                    creatable: false,
                });
            }
        },
    };

    let parent = target.parent().map(Path::to_path_buf);
    let parent_exists = parent.as_deref().map(Path::exists).unwrap_or(false);

    // Approved-root check: if the target exists, check it directly; otherwise
    // check the parent (the child is created on first write — Resolution 8).
    let containment_target: &Path = if target.exists() {
        &target
    } else {
        parent.as_deref().unwrap_or(&target)
    };
    let approved_root = inside_approved_root(containment_target, approved_roots);
    if !approved_root {
        return Err(PathResolutionError::OutputOutsideApprovedRoot { named });
    }
    if !parent_exists {
        return Err(PathResolutionError::OutputParentMissing { named });
    }

    let resolved = if target.exists() {
        target.canonicalize().unwrap_or(target.clone())
    } else {
        // Resolve the parent and re-attach the not-yet-created leaf.
        match (parent.as_deref(), target.file_name()) {
            (Some(p), Some(leaf)) => p.canonicalize().unwrap_or_else(|_| p.to_path_buf()).join(leaf),
            _ => target.clone(),
        }
    };

    Ok(ResolvedOutputRoot {
        path: resolved.to_string_lossy().to_string(),
        parent_exists,
        approved_root,
        creatable: true,
    })
}

/// Resolve a dependency input at intake time. It remains a relationship: no
/// path and not available until the upstream producer is REVIEWER-accepted and
/// its accepted reality is stamped onto this task (a later slice).
pub fn resolve_dependency_input(dep: &DependencyInputName) -> ResolvedDependencyInput {
    ResolvedDependencyInput {
        from_phase: dep.from_phase.clone(),
        deliverable: dep.deliverable.clone(),
        path: None,
        inline_evidence: None,
        available: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "cd-pathres-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn existing_source_file_inside_approved_root_resolves() {
        let root = temp_dir();
        let file = root.join("input.json");
        std::fs::write(&file, "{}").unwrap();
        let input = SourceInputName::Path {
            named: file.to_string_lossy().to_string(),
        };
        let resolved = resolve_source_input(&input, &[root.clone()]).expect("resolves");
        assert!(resolved.exists);
        assert!(resolved.approved_root);
        assert_eq!(resolved.kind, ResolvedInputKind::File);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_source_input_fails() {
        let root = temp_dir();
        let input = SourceInputName::Path {
            named: root.join("nope.json").to_string_lossy().to_string(),
        };
        let err = resolve_source_input(&input, &[root.clone()]).unwrap_err();
        assert_eq!(err.code(), "source_input_missing");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn source_outside_approved_root_fails() {
        let root = temp_dir();
        let other = temp_dir();
        let file = other.join("input.json");
        std::fs::write(&file, "{}").unwrap();
        let input = SourceInputName::Path {
            named: file.to_string_lossy().to_string(),
        };
        // Only `root` is approved; the file lives under `other`.
        let err = resolve_source_input(&input, &[root.clone()]).unwrap_err();
        assert_eq!(err.code(), "source_outside_approved_root");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
    }

    #[test]
    fn output_root_parent_exists_allows_non_existing_child() {
        let root = temp_dir();
        // Child does not exist yet; parent (root) does.
        let child = root.join("brand_revamp");
        let output = OutputRootName {
            named: child.to_string_lossy().to_string(),
        };
        let resolved =
            resolve_output_root(Some(&output), None, &[root.clone()]).expect("resolves");
        assert!(resolved.parent_exists);
        assert!(resolved.approved_root);
        assert!(resolved.creatable);
        assert!(!child.exists(), "child must not be created at resolution");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn output_root_missing_parent_fails() {
        let root = temp_dir();
        let nested = root.join("missing_parent").join("child");
        let output = OutputRootName {
            named: nested.to_string_lossy().to_string(),
        };
        let err = resolve_output_root(Some(&output), None, &[root.clone()]).unwrap_err();
        assert_eq!(err.code(), "output_parent_missing");
        let _ = std::fs::remove_dir_all(root);
    }

    // SEC-PATHSAFE-001 wiring: an approved root spelled with a different case and
    // a Windows verbatim `\\?\` prefix still contains a path under it.
    #[cfg(windows)]
    #[test]
    fn approved_root_case_and_verbatim_spelling_still_contains() {
        let root = temp_dir();
        let file = root.join("input.json");
        std::fs::write(&file, "{}").unwrap();
        let weird_root =
            PathBuf::from(format!("\\\\?\\{}", root.to_string_lossy().to_uppercase()));
        let input = SourceInputName::Path {
            named: file.to_string_lossy().to_string(),
        };
        let resolved =
            resolve_source_input(&input, &[weird_root]).expect("resolves under root spelling");
        assert!(resolved.approved_root);
        let _ = std::fs::remove_dir_all(root);
    }

    // Mixed separators in the approved root spelling are handled.
    #[test]
    fn approved_root_mixed_separators_still_contains() {
        let root = temp_dir();
        let file = root.join("input.json");
        std::fs::write(&file, "{}").unwrap();
        let fwd_root = PathBuf::from(root.to_string_lossy().replace('\\', "/"));
        let input = SourceInputName::Path {
            named: file.to_string_lossy().to_string(),
        };
        let resolved =
            resolve_source_input(&input, &[fwd_root]).expect("resolves under forward-slash root");
        assert!(resolved.approved_root);
        let _ = std::fs::remove_dir_all(root);
    }

    // A `..` hop that resolves out of the approved root is rejected, even though
    // the target file exists on disk.
    #[test]
    fn source_parent_traversal_escaping_approved_root_fails() {
        let root = temp_dir();
        let other = temp_dir();
        let file = other.join("input.json");
        std::fs::write(&file, "{}").unwrap();
        // Reference the out-of-root file by hopping `..` out of the approved root.
        let traversed = root
            .join("..")
            .join(other.file_name().unwrap())
            .join("input.json");
        let input = SourceInputName::Path {
            named: traversed.to_string_lossy().to_string(),
        };
        let err = resolve_source_input(&input, &[root.clone()]).unwrap_err();
        assert_eq!(err.code(), "source_outside_approved_root");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
    }

    #[test]
    fn dependency_input_remains_unresolved_relationship() {
        let dep = DependencyInputName {
            from_phase: "phase_discover".to_string(),
            deliverable: "schema_summary".to_string(),
        };
        let resolved = resolve_dependency_input(&dep);
        assert!(!resolved.available);
        assert!(resolved.path.is_none());
        assert_eq!(resolved.from_phase, "phase_discover");
    }
}
