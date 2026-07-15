//! Path resolution for Task Board intake and agentic planner materialization.
//!
//! Model-authored paths are untrusted. CAVEMAN names what the user prompt gave
//! it; the system resolves those names against disk and approved-root truth.
//! This module implements only what intake needs to populate task records
//! safely (Resolutions 1, 2, 3, 6, 8 from `AgenticFlow_Integrated_Spec_v2.md`):
//!
//! - **Source inputs** must exist, be readable, be inside an approved root, and
//!   match the expected kind. A missing source input fails intake — no worker
//!   is spawned to hunt a fabricated path.
//! - **Output roots** are validated by inside-approved-root containment. The
//!   output root itself does **not** need to exist yet (Resolution 8 —
//!   `create_dir_all` semantics on first write).
//! - **Dependency inputs** stay relationships until the upstream producer is
//!   accepted; they resolve to inline evidence or a real path later.

use crate::agentic_plan::{DependencyInputName, OutputKind, OutputSpec, SourceInputName};
use crate::agentic_types::{
    ResolvedDependencyInput, ResolvedInputKind, ResolvedOutputRoot, ResolvedSourceInput, WriteScope,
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
    /// The output root resolves outside every approved root.
    OutputOutsideApprovedRoot { named: String },
    /// An authored output path is an existing file, but the task declares a
    /// different child deliverable beneath it. Files cannot be output roots
    /// for sibling/child artifacts.
    OutputFileCannotContainDeliverable { named: String, deliverable: String },
}

impl PathResolutionError {
    /// Stable code string for diagnostics / structured intake results.
    pub fn code(&self) -> &'static str {
        match self {
            PathResolutionError::SourceMissing { .. } => "source_input_missing",
            PathResolutionError::SourceUnreadable { .. } => "source_input_unreadable",
            PathResolutionError::SourceOutsideApprovedRoot { .. } => "source_outside_approved_root",
            PathResolutionError::OutputOutsideApprovedRoot { .. } => "output_outside_approved_root",
            PathResolutionError::OutputFileCannotContainDeliverable { .. } => {
                "output_file_cannot_contain_deliverable"
            }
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
            PathResolutionError::OutputOutsideApprovedRoot { named } => {
                format!("output root is outside an approved root: {named}")
            }
            PathResolutionError::OutputFileCannotContainDeliverable { named, deliverable } => {
                format!("output path is a file and cannot contain deliverable {deliverable}: {named}")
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
            let authored_path = PathBuf::from(named.trim());
            let path = if authored_path.is_absolute() {
                authored_path
            } else if authored_path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
            {
                let candidate = approved_roots
                    .iter()
                    .rev()
                    .next()
                    .map(|root| root.join(&authored_path))
                    .unwrap_or(authored_path);
                if !inside_approved_root(&candidate, approved_roots) {
                    return Err(PathResolutionError::SourceOutsideApprovedRoot {
                        named: named.clone(),
                    });
                }
                candidate
            } else {
                approved_roots
                    .iter()
                    .rev()
                    .map(|root| root.join(&authored_path))
                    .find(|candidate| {
                        candidate.exists() && inside_approved_root(candidate, approved_roots)
                    })
                    .unwrap_or(authored_path)
            };
            if !path.exists() {
                return Err(PathResolutionError::SourceMissing {
                    named: named.clone(),
                });
            }
            let metadata =
                std::fs::metadata(&path).map_err(|_| PathResolutionError::SourceUnreadable {
                    named: named.clone(),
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

/// WS4: the validated output root plus the write scope derived from the
/// planner-authored `output.kind`. All four are backend-derived — the planner
/// authors only `output`, never these resolved/derived fields.
#[derive(Debug, Clone)]
pub struct DerivedOutput {
    pub root: ResolvedOutputRoot,
    pub source_root_write: bool,
    pub artifact_write: bool,
    pub write_scope: WriteScope,
}

/// WS4: resolve the planner-authored `output` into a validated output root and
/// the derived write scope. `output.kind` is authoritative and is the SINGLE
/// source for the artifact destination — it is never inferred from source
/// inputs:
///   - omitted           → low-level fallback to `the_cave`. Task
///     materialization supplies a task-specific `the_cave` subfolder before
///     calling this function; this branch is only a defensive resolver fallback.
///   - `the_cave`        → artifact write under `the_cave[/path]`; no source write.
///   - `source_root_write` → artifact write under `source_root[/path]`; source write.
///   - `none`            → no artifact destination and no write capability.
///
/// A nested authored `path` under an approved root is creatable via
/// `create_dir_all` semantics (intermediate dirs are created on first write),
/// so it does not need its parent to exist yet. Capability validation (e.g.
/// RESEARCH may not use `source_root_write`) is performed earlier by WS3 plan
/// preflight; this function trusts the kind it is given.
pub fn resolve_authored_output(
    output: Option<&OutputSpec>,
    the_cave: &Path,
    source_root: &Path,
    approved_roots: &[PathBuf],
) -> Result<DerivedOutput, PathResolutionError> {
    // Defensive fallback only. The task-board materialization path turns an
    // omitted executable output into a task-specific cave subfolder first.
    let kind = output
        .map(|o| o.kind.clone())
        .unwrap_or(OutputKind::TheCave);
    let authored_path = output.and_then(|o| o.path.as_deref());

    // A file may itself be the deliverable, but it cannot act as a directory
    // for a differently named deliverable. This catches malformed authored
    // shapes such as `CaveWallView.tsx/surface-coordinate-conversion` before a
    // worker or reviewer ever receives the impossible path.
    if !matches!(&kind, OutputKind::None) {
        if let Some(output) = output {
            let target = authored_target(
                if matches!(&kind, OutputKind::TheCave) {
                    the_cave
                } else {
                    source_root
                },
                authored_path,
            );
            if target.is_file() {
                let target_name = target.file_name();
                if let Some(deliverable) = output.deliverables.iter().find(|deliverable| {
                    let declared_name = Path::new(deliverable.trim()).file_name();
                    declared_name.is_some() && declared_name != target_name
                }) {
                    return Err(PathResolutionError::OutputFileCannotContainDeliverable {
                        named: target.to_string_lossy().to_string(),
                        deliverable: deliverable.clone(),
                    });
                }
            }
        }
    }

    match kind {
        OutputKind::None => Ok(DerivedOutput {
            // A valid no-write record: a well-formed, readiness-passing record
            // with NO artifact destination. `artifact_write` false withholds all
            // write tools downstream, so nothing is ever written.
            root: ResolvedOutputRoot {
                path: String::new(),
                approved_root: true,
            },
            source_root_write: false,
            artifact_write: false,
            write_scope: WriteScope::None,
        }),
        OutputKind::TheCave => Ok(DerivedOutput {
            root: resolve_output_target(&authored_target(the_cave, authored_path), approved_roots)?,
            source_root_write: false,
            artifact_write: true,
            write_scope: WriteScope::DeclaredOutputRootOnly,
        }),
        OutputKind::SourceRootWrite => Ok(DerivedOutput {
            root: resolve_output_target(
                &authored_target(source_root, authored_path),
                approved_roots,
            )?,
            source_root_write: true,
            artifact_write: true,
            write_scope: WriteScope::DeclaredOutputRootOnly,
        }),
    }
}

/// Join an authored output `path` onto its kind's base root. An absolute
/// authored path is used as-is (it must still land inside an approved root); a
/// relative path is nested under the base (the_cave or source_root).
fn authored_target(base: &Path, path: Option<&str>) -> PathBuf {
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        None => base.to_path_buf(),
        Some(p) => {
            let candidate = PathBuf::from(p);
            if candidate.is_absolute() {
                candidate
            } else {
                base.join(candidate)
            }
        }
    }
}

/// Validate that an output target lands inside an approved root and return a
/// creatable record. WS4 uses `create_dir_all` semantics: a not-yet-existing
/// nested path under an approved root is creatable, so its parent need not
/// already exist. Containment is checked against the deepest existing ancestor
/// (the shared path-safety primitive handles the not-yet-created remainder).
fn resolve_output_target(
    target: &Path,
    approved_roots: &[PathBuf],
) -> Result<ResolvedOutputRoot, PathResolutionError> {
    if !inside_approved_root(target, approved_roots) {
        return Err(PathResolutionError::OutputOutsideApprovedRoot {
            named: target.to_string_lossy().to_string(),
        });
    }
    // Canonicalize the existing portion; an unresolved nested remainder is left
    // as authored (it is created on first write).
    let resolved = target
        .canonicalize()
        .unwrap_or_else(|_| target.to_path_buf());
    Ok(ResolvedOutputRoot {
        path: resolved.to_string_lossy().to_string(),
        approved_root: true,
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
    fn relative_source_input_resolves_against_source_root() {
        let cave = temp_dir();
        let source_root = temp_dir();
        let file = source_root.join("package.json");
        std::fs::write(&file, "{}").unwrap();
        let input = SourceInputName::Path {
            named: "package.json".to_string(),
        };

        let resolved =
            resolve_source_input(&input, &[cave.clone(), source_root.clone()]).expect("resolves");

        assert!(resolved.exists);
        assert!(resolved.approved_root);
        assert_eq!(
            Path::new(&resolved.path),
            file.canonicalize().unwrap().as_path()
        );
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(source_root);
    }

    #[test]
    fn existing_output_file_cannot_contain_different_deliverable() {
        let cave = temp_dir();
        let source_root = temp_dir();
        let file = source_root.join("CaveWallView.tsx");
        std::fs::write(&file, "export {};").unwrap();
        let output = OutputSpec {
            kind: OutputKind::SourceRootWrite,
            path: Some("CaveWallView.tsx".to_string()),
            deliverables: vec!["surface-coordinate-conversion".to_string()],
            reason: None,
        };

        let error = resolve_authored_output(
            Some(&output),
            &cave,
            &source_root,
            &[cave.clone(), source_root.clone()],
        )
        .expect_err("an existing file cannot be used as a child-deliverable directory");

        assert_eq!(error.code(), "output_file_cannot_contain_deliverable");
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(source_root);
    }

    #[test]
    fn existing_output_file_may_be_the_declared_deliverable() {
        let cave = temp_dir();
        let source_root = temp_dir();
        let file = source_root.join("CaveWallView.tsx");
        std::fs::write(&file, "export {};").unwrap();
        let output = OutputSpec {
            kind: OutputKind::SourceRootWrite,
            path: Some("CaveWallView.tsx".to_string()),
            deliverables: vec!["CaveWallView.tsx".to_string()],
            reason: None,
        };

        let resolved = resolve_authored_output(
            Some(&output),
            &cave,
            &source_root,
            &[cave.clone(), source_root.clone()],
        )
        .expect("the existing file itself is a valid deliverable");

        assert_eq!(
            Path::new(&resolved.root.path).canonicalize().unwrap(),
            file.canonicalize().unwrap()
        );
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(source_root);
    }

    #[test]
    fn relative_source_input_outside_approved_root_is_rejected() {
        let root = temp_dir();
        let other = temp_dir();
        let file = other.join("package.json");
        std::fs::write(&file, "{}").unwrap();
        let input = SourceInputName::Path {
            named: format!(
                "../{}/package.json",
                other.file_name().unwrap().to_string_lossy()
            ),
        };

        let err = resolve_source_input(&input, &[root.clone()]).unwrap_err();

        assert_eq!(err.code(), "source_outside_approved_root");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
    }

    #[test]
    fn missing_relative_source_input_still_reports_source_input_missing() {
        let root = temp_dir();
        let input = SourceInputName::Path {
            named: "missing-package.json".to_string(),
        };

        let err = resolve_source_input(&input, &[root.clone()]).unwrap_err();

        assert_eq!(err.code(), "source_input_missing");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn absolute_source_input_policy_unchanged() {
        let root = temp_dir();
        let other = temp_dir();
        let file = other.join("package.json");
        std::fs::write(&file, "{}").unwrap();
        let input = SourceInputName::Path {
            named: file.to_string_lossy().to_string(),
        };

        let err = resolve_source_input(&input, &[root.clone()]).unwrap_err();

        assert_eq!(err.code(), "source_outside_approved_root");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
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

    fn the_cave_output(path: Option<&str>) -> OutputSpec {
        OutputSpec {
            kind: OutputKind::TheCave,
            path: path.map(str::to_string),
            deliverables: vec![],
            reason: None,
        }
    }

    // WS4: a relative authored path nests under the_cave and is creatable via
    // create_dir_all semantics — the deep parent need not pre-exist (this is the
    // case the old `output_root_missing_parent_fails` rejected).
    #[test]
    fn the_cave_nested_relative_path_is_creatable() {
        let cave = temp_dir();
        let src = temp_dir();
        let output = the_cave_output(Some("audits/tauri-pentest/ipc"));
        let derived =
            resolve_authored_output(Some(&output), &cave, &src, &[cave.clone(), src.clone()])
                .expect("resolves");
        assert!(derived.root.approved_root);
        assert!(derived.artifact_write);
        assert!(!derived.source_root_write);
        assert_eq!(derived.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(derived.root.path.contains("audits"));
        assert!(
            !Path::new(&derived.root.path).exists(),
            "not created at resolution"
        );
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(src);
    }

    // WS4: an absolute authored path outside every approved root is rejected.
    #[test]
    fn output_outside_approved_root_fails() {
        let cave = temp_dir();
        let src = temp_dir();
        let other = temp_dir();
        let output = the_cave_output(Some(&other.join("x").to_string_lossy()));
        let err = resolve_authored_output(Some(&output), &cave, &src, &[cave.clone(), src.clone()])
            .unwrap_err();
        assert_eq!(err.code(), "output_outside_approved_root");
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(src);
        let _ = std::fs::remove_dir_all(other);
    }

    // WS4 derive-level fallback: if a low-level caller still passes omitted
    // output, it resolves to a creatable cave record instead of the historical
    // uncreatable placeholder. Real task materialization uses a task-specific
    // cave subfolder before reaching this function.
    #[test]
    fn omitted_output_low_level_fallback_is_creatable_cave_record() {
        let cave = temp_dir();
        let src = temp_dir();
        let derived = resolve_authored_output(None, &cave, &src, &[cave.clone(), src.clone()])
            .expect("resolves");
        assert!(derived.artifact_write);
        assert!(!derived.source_root_write);
        assert_eq!(derived.write_scope, WriteScope::DeclaredOutputRootOnly);
        // Destination is the_cave, never empty/placeholder.
        assert!(!derived.root.path.is_empty());
        assert!(crate::path_safety::contains(
            &cave,
            Path::new(&derived.root.path)
        ));
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(src);
    }

    // WS4 Test C (derive level): output.kind none yields a valid no-write record
    // (passes readiness) with no artifact destination and no write capability.
    #[test]
    fn output_none_is_valid_no_write_record() {
        let cave = temp_dir();
        let src = temp_dir();
        let output = OutputSpec {
            kind: OutputKind::None,
            path: None,
            deliverables: vec![],
            reason: Some("coordination-only".to_string()),
        };
        let derived =
            resolve_authored_output(Some(&output), &cave, &src, &[cave.clone(), src.clone()])
                .expect("resolves");
        assert!(!derived.artifact_write);
        assert!(!derived.source_root_write);
        assert_eq!(derived.write_scope, WriteScope::None);
        // Valid record: passes the readiness gate (parent_exists/approved/creatable),
        // but has no artifact destination.
        assert!(derived.root.approved_root);
        assert!(derived.root.path.is_empty(), "no artifact destination");
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(src);
    }

    // WS4 Test E (derive level): source_root_write derives a source-write scope
    // rooted under source_root, not the_cave.
    #[test]
    fn source_root_write_derives_source_scope() {
        let cave = temp_dir();
        let src = temp_dir();
        let output = OutputSpec {
            kind: OutputKind::SourceRootWrite,
            path: Some("src/generated".to_string()),
            deliverables: vec![],
            reason: None,
        };
        let derived =
            resolve_authored_output(Some(&output), &cave, &src, &[cave.clone(), src.clone()])
                .expect("resolves");
        assert!(derived.source_root_write);
        assert!(derived.artifact_write);
        assert_eq!(derived.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(crate::path_safety::contains(
            &src,
            Path::new(&derived.root.path)
        ));
        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(src);
    }

    // SEC-PATHSAFE-001 wiring: an approved root spelled with a different case and
    // a Windows verbatim `\\?\` prefix still contains a path under it.
    #[cfg(windows)]
    #[test]
    fn approved_root_case_and_verbatim_spelling_still_contains() {
        let root = temp_dir();
        let file = root.join("input.json");
        std::fs::write(&file, "{}").unwrap();
        let weird_root = PathBuf::from(format!("\\\\?\\{}", root.to_string_lossy().to_uppercase()));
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

    // WS4 Test A: Worked Examples §2–§7 resolve output correctly
    #[test]
    fn test_worked_examples_output_resolution() {
        let cave = temp_dir();
        let src = temp_dir();
        let roots = [cave.clone(), src.clone()];

        // §2 CODING audit: Output{kind: the_cave, path: audits/tauri-pentest/ipc}
        let spec_s2 = OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("audits/tauri-pentest/ipc".to_string()),
            deliverables: vec!["findings.md".to_string(), "evidence.json".to_string()],
            reason: None,
        };
        let derived_s2 = resolve_authored_output(Some(&spec_s2), &cave, &src, &roots).expect("s2");
        assert!(derived_s2.artifact_write);
        assert!(!derived_s2.source_root_write);
        assert_eq!(derived_s2.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(derived_s2.root.path.contains("audits/tauri-pentest/ipc"));

        // §3 RESEARCH local: Output{kind: the_cave, path: research/toolcall-emit}
        let spec_s3 = OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("research/toolcall-emit".to_string()),
            deliverables: vec!["findings.md".to_string()],
            reason: None,
        };
        let derived_s3 = resolve_authored_output(Some(&spec_s3), &cave, &src, &roots).expect("s3");
        assert!(derived_s3.artifact_write);
        assert!(!derived_s3.source_root_write);
        assert_eq!(derived_s3.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(derived_s3.root.path.contains("research/toolcall-emit"));

        // §4 WRITER report: Output{kind: the_cave, path: audits/tauri-pentest}
        let spec_s4 = OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("audits/tauri-pentest".to_string()),
            deliverables: vec!["report.md".to_string()],
            reason: None,
        };
        let derived_s4 = resolve_authored_output(Some(&spec_s4), &cave, &src, &roots).expect("s4");
        assert!(derived_s4.artifact_write);
        assert!(!derived_s4.source_root_write);
        assert_eq!(derived_s4.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(derived_s4.root.path.contains("audits/tauri-pentest"));

        // §5 GENERALIST synth: Output{kind: the_cave, path: audits/tauri-pentest/synthesis}
        let spec_s5 = OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("audits/tauri-pentest/synthesis".to_string()),
            deliverables: vec!["themes.md".to_string()],
            reason: None,
        };
        let derived_s5 = resolve_authored_output(Some(&spec_s5), &cave, &src, &roots).expect("s5");
        assert!(derived_s5.artifact_write);
        assert!(!derived_s5.source_root_write);
        assert_eq!(derived_s5.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(derived_s5
            .root
            .path
            .contains("audits/tauri-pentest/synthesis"));

        // §6 external_read: Output{kind: the_cave, path: research/controller-divergence}
        let spec_s6 = OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("research/controller-divergence".to_string()),
            deliverables: vec!["diff.md".to_string()],
            reason: None,
        };
        let derived_s6 = resolve_authored_output(Some(&spec_s6), &cave, &src, &roots).expect("s6");
        assert!(derived_s6.artifact_write);
        assert!(!derived_s6.source_root_write);
        assert_eq!(derived_s6.write_scope, WriteScope::DeclaredOutputRootOnly);
        assert!(derived_s6
            .root
            .path
            .contains("research/controller-divergence"));

        // §7 output:none: Output{kind: none}
        let spec_s7 = OutputSpec {
            kind: OutputKind::None,
            path: None,
            deliverables: vec![],
            reason: Some("coordination-only".to_string()),
        };
        let derived_s7 = resolve_authored_output(Some(&spec_s7), &cave, &src, &roots).expect("s7");
        assert!(!derived_s7.artifact_write);
        assert!(!derived_s7.source_root_write);
        assert_eq!(derived_s7.write_scope, WriteScope::None);
        assert!(derived_s7.root.path.is_empty());

        let _ = std::fs::remove_dir_all(cave);
        let _ = std::fs::remove_dir_all(src);
    }
}
