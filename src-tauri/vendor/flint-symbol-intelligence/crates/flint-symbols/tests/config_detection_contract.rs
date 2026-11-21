//! Configuration, trust evaluation, and bounded detection from specification
//! Section 13. Detection is read-only and has no activation effect.

use flint_symbols::config::{parse_settings, LanguageSelection};
use flint_symbols::detection::{detect, CoverageReason, DetectionResult};
use flint_symbols::host::SymbolWorkspaceTreeReader;
use flint_symbols::LanguageKey;
use flint_core::CanonicalProjectIdentity;
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn identity(root: &Path) -> CanonicalProjectIdentity {
    CanonicalProjectIdentity {
        schema_version: 1,
        project_id: "proj_test".into(),
        canonical_root: root.to_path_buf(),
    }
}

// ---------------------------------------------------------------------------
// Configuration and trust

#[test]
fn absent_symbols_table_means_disabled() {
    let parsed = parse_settings("schema = 1\n[commands]\nfoo = 1\n").unwrap();
    assert!(!parsed.enabled);
    assert!(parsed.languages.is_empty());
    let effective = parsed.evaluate(true).unwrap();
    assert!(!effective.active);
}

#[test]
fn enabled_false_keeps_persisted_languages_but_activates_nothing() {
    let parsed = parse_settings(
        "[symbols]\nschemaVersion = 1\nenabled = false\nlanguages = [\"rust\"]\n",
    )
    .unwrap();
    assert!(!parsed.enabled);
    // The selection remains recorded for a later explicit re-enable.
    assert_eq!(
        parsed.languages,
        vec![LanguageSelection::Supported(LanguageKey::Rust)]
    );
    let effective = parsed.evaluate(true).unwrap();
    assert!(!effective.active);
    assert!(effective.languages.is_empty());
}

#[test]
fn untrusted_projects_stay_disabled_even_when_the_file_requests_enablement() {
    let parsed = parse_settings(
        "[symbols]\nschemaVersion = 1\nenabled = true\nlanguages = [\"rust\", \"go\"]\n",
    )
    .unwrap();
    let untrusted = parsed.evaluate(false).unwrap();
    assert!(!untrusted.active);
    let trusted = parsed.evaluate(true).unwrap();
    assert!(trusted.active);
    assert_eq!(
        trusted.languages,
        [LanguageKey::Go, LanguageKey::Rust].into_iter().collect()
    );
}

#[test]
fn unknown_languages_are_preserved_but_never_activate() {
    let parsed = parse_settings(
        "[symbols]\nschemaVersion = 1\nenabled = true\nlanguages = [\"zig\", \"rust\"]\n",
    )
    .unwrap();
    assert_eq!(
        parsed.languages[0],
        LanguageSelection::Unknown("zig".into())
    );
    let effective = parsed.evaluate(true).unwrap();
    assert_eq!(
        effective.languages,
        [LanguageKey::Rust].into_iter().collect()
    );
}

#[test]
fn enabled_with_only_unknown_languages_is_rejected() {
    let error = parse_settings(
        "[symbols]\nschemaVersion = 1\nenabled = true\nlanguages = [\"zig\"]\n",
    )
    .unwrap()
    .evaluate(true)
    .unwrap_err();
    assert_eq!(error.code, flint_symbols::SymbolErrorCode::RequestInvalid);
}

#[test]
fn duplicates_are_rejected_after_normalization() {
    let error = parse_settings(
        "[symbols]\nschemaVersion = 1\nenabled = true\nlanguages = [\"rust\", \"Rust\"]\n",
    )
    .unwrap_err();
    assert_eq!(error.code, flint_symbols::SymbolErrorCode::RequestInvalid);
}

#[test]
fn unknown_fields_inside_symbols_are_rejected_strictly() {
    let error = parse_settings(
        "[symbols]\nschemaVersion = 1\nenabled = true\nlanguages = [\"rust\"]\nautoInstall = true\n",
    )
    .unwrap_err();
    assert_eq!(error.code, flint_symbols::SymbolErrorCode::RequestInvalid);

    // Wrong schema version is rejected even when disabled.
    let error = parse_settings("[symbols]\nschemaVersion = 2\nenabled = false\n").unwrap_err();
    assert_eq!(error.code, flint_symbols::SymbolErrorCode::RequestInvalid);
}

// ---------------------------------------------------------------------------
// Detection through an in-memory tree

struct MemoryTree {
    dirs: std::collections::BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, Vec<u8>>,
}

impl MemoryTree {
    fn new() -> Self {
        Self {
            dirs: std::collections::BTreeSet::new(),
            files: BTreeMap::new(),
        }
    }
    fn dir(&mut self, path: &str) {
        self.dirs.insert(PathBuf::from(path));
    }
    fn file(&mut self, path: &str, contents: &[u8]) {
        let path = PathBuf::from(path);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                self.dirs.insert(parent.to_path_buf());
            }
        }
        self.files.insert(path, contents.to_vec());
    }

    fn children_of(&self, path: &Path) -> Vec<(PathBuf, bool)> {
        let mut out = Vec::new();
        for dir in &self.dirs {
            if dir.parent().map(|parent| parent == path).unwrap_or(false) {
                out.push((dir.clone(), true));
            }
        }
        for file in self.files.keys() {
            if file.parent().map(|parent| parent == path).unwrap_or(false) {
                out.push((file.clone(), false));
            }
        }
        out
    }
}

#[async_trait]
impl SymbolWorkspaceTreeReader for MemoryTree {
    async fn list_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, flint_symbols::SymbolError> {
        Ok(self.children_of(path))
    }

    async fn read_capped(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<Vec<u8>, flint_symbols::SymbolError> {
        Ok(self
            .files
            .get(path)
            .map(|bytes| bytes[..bytes.len().min(max_bytes)].to_vec())
            .unwrap_or_default())
    }
}

fn tree() -> MemoryTree {
    let mut tree = MemoryTree::new();
    tree.file("/p/Cargo.toml", b"[package]\nname = \"x\"\n");
    tree.file("/p/src/main.rs", b"fn main() {}");
    tree.file("/p/tsconfig.json", b"{}");
    tree.dir("/p/node_modules");
    tree.file("/p/src/app.ts", b"");
    tree.dir("/p/node_modules/leftpad");
    tree.file("/p/node_modules/leftpad/index.js", b"");
    tree.file("/p/service.pyi", b"");
    tree
}

#[tokio::test]
async fn detection_ranks_strong_markers_and_counts_extensions_without_reading_bodies() {
    let mut tree = tree();
    // A source body that must never be read by detection.
    tree.file("/p/src/secret_body.rs", b"THIS IS SOURCE CONTENT");
    let result = detect(&tree, &identity(Path::new("/p"))).await.unwrap();

    let languages: Vec<LanguageKey> =
        result.candidates.iter().map(|c| c.language).collect();
    // Strong candidates first; within a class, deterministic language order.
    assert_eq!(languages, vec![LanguageKey::Rust, LanguageKey::TypeScript, LanguageKey::Python]);
    let rust = result
        .candidates
        .iter()
        .find(|c| c.language == LanguageKey::Rust)
        .unwrap();
    assert_eq!(rust.strong_markers, vec!["Cargo.toml"]);
    // main.rs plus the bait source body file: counted, never read.
    assert_eq!(rust.extension_counts.get("rs"), Some(&2));
    assert!(result.complete);
    assert!(result.coverage_reasons.is_empty());
    // Ignored trees are recorded as classes.
    assert_eq!(result.ignored_paths_hit.get("node_modules").map(String::as_str), Some("dependency"));
}

#[tokio::test]
async fn ignored_directories_do_not_contribute_candidates_or_entries_beyond_class_note() {
    let mut tree = MemoryTree::new();
    tree.dir("/p");
    tree.dir("/p/node_modules");
    tree.file("/p/go.mod", b"module x\n");
    tree.file("/p/node_modules/pkg/main.go", b"package main\n");
    let result = detect(&tree, &identity(Path::new("/p"))).await.unwrap();
    let go = &result.candidates[0];
    assert_eq!(go.language, LanguageKey::Go);
    // The only counted Go extension source is none; node_modules was skipped.
    assert!(!go.extension_counts.contains_key("go"));
    assert!(result.ignored_paths_hit.contains_key("node_modules"));
}

#[tokio::test]
async fn marker_reads_are_capped_and_report_coverage_gaps() {
    let mut tree = MemoryTree::new();
    // 64 marker files x 8 KiB = 512 KiB of marker content, twice the budget.
    for index in 0..64 {
        tree.file(
            &format!("/p/requirements{index}.txt"),
            &[b'x'; 8 * 1024],
        );
    }
    tree.file("/p/a.py", b"");
    tree.file("/p/b.py", b"");

    let result = detect(&tree, &identity(Path::new("/p"))).await.unwrap();
    assert!(!result.complete);
    assert_eq!(
        result.coverage_reasons,
        vec![CoverageReason::MarkerByteLimitReached]
    );
    // The candidate is still proposed; the gap is visible, not hidden.
    assert_eq!(result.candidates[0].language, LanguageKey::Python);
    assert!(!result.candidates[0].strong_markers.is_empty());
}

#[tokio::test]
async fn empty_projects_yield_no_candidates_and_complete_coverage() {
    let mut tree = MemoryTree::new();
    tree.dir("/p");
    let result: DetectionResult = detect(&tree, &identity(Path::new("/p"))).await.unwrap();
    assert!(result.candidates.is_empty());
    assert!(result.complete);
}
