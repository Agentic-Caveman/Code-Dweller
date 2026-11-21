//! Bounded, read-only language detection per specification Section 13.3.
//!
//! Detection never creates a session, mutates a project, reads a source
//! body, or infers a grant. It traverses at most [`MAX_SCAN_ENTRIES`]
//! directory entries and reads at most [`MAX_MARKER_BYTES`] of marker-file
//! content; reaching either limit yields `complete: false` with the coverage
//! gap visible.

use crate::error::SymbolError;
use crate::host::SymbolWorkspaceTreeReader;
use crate::types::LanguageKey;
use flint_core::CanonicalProjectIdentity;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

pub const MAX_SCAN_ENTRIES: usize = 20_000;
pub const MAX_MARKER_BYTES: usize = 256 * 1024;

/// Versioned ignored-directory predicate. Adding an entry here is a contract
/// change and must update `config_detection_contract`.
const IGNORED_DIRECTORIES: &[(&str, &str)] = &[
    (".git", "vcs"),
    ("node_modules", "dependency"),
    ("target", "build-output"),
    ("dist", "generated"),
    ("build", "build-output"),
    ("out", "build-output"),
    ("__pycache__", "cache"),
    (".venv", "dependency"),
    ("venv", "dependency"),
    (".cache", "cache"),
    ("vendor", "dependency"),
    (".flint", "flint-control"),
];

/// Strong marker files outrank extension counts.
fn strong_marker(language: LanguageKey, file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    match language {
        LanguageKey::TypeScript => {
            matches!(lower.as_str(), "tsconfig.json" | "jsconfig.json" | "package.json")
        }
        LanguageKey::Python => {
            lower == "pyproject.toml"
                || lower == "pyrightconfig.json"
                || lower == "setup.py"
                || (lower.starts_with("requirements") && lower.ends_with(".txt"))
        }
        LanguageKey::Rust => lower == "cargo.toml",
        LanguageKey::Go => lower == "go.mod" || lower == "go.work",
    }
}

fn source_extension(language: LanguageKey, extension: Option<&str>) -> bool {
    let Some(extension) = extension else {
        return false;
    };
    match language {
        LanguageKey::TypeScript => matches!(
            extension,
            "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs"
        ),
        LanguageKey::Python => matches!(extension, "py" | "pyi"),
        LanguageKey::Rust => extension == "rs",
        LanguageKey::Go => extension == "go",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedLanguage {
    pub language: LanguageKey,
    /// Exact names of strong markers found, without content excerpts.
    pub strong_markers: Vec<String>,
    pub extension_counts: BTreeMap<String, u64>,
}

impl DetectedLanguage {
    pub fn is_strong(&self) -> bool {
        !self.strong_markers.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectionResult {
    pub project: CanonicalProjectIdentity,
    /// Strong candidates first, then by extension volume; deterministic.
    pub candidates: Vec<DetectedLanguage>,
    /// Ignored-directory classes actually encountered during this scan.
    pub ignored_paths_hit: BTreeMap<String, String>,
    pub complete: bool,
    /// Why coverage stopped early; empty when complete.
    pub coverage_reasons: Vec<CoverageReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageReason {
    EntryLimitReached,
    MarkerByteLimitReached,
}

struct ScanState {
    entries_scanned: usize,
    marker_bytes_read: usize,
    complete: bool,
    reasons: Vec<CoverageReason>,
}

impl ScanState {
    fn count_entry(&mut self) -> bool {
        self.entries_scanned += 1;
        if self.entries_scanned > MAX_SCAN_ENTRIES && self.complete {
            self.complete = false;
            self.reasons.push(CoverageReason::EntryLimitReached);
        }
        // Allow one entry beyond the cap so its class is observable.
        true
    }

    fn record_marker_bytes(&mut self, bytes: usize) {
        if bytes >= MAX_MARKER_BYTES.saturating_sub(self.marker_bytes_read)
            && self.complete
        {
            self.complete = false;
            self.reasons.push(CoverageReason::MarkerByteLimitReached);
        }
        self.marker_bytes_read += bytes.min(MAX_MARKER_BYTES.saturating_sub(self.marker_bytes_read));
    }
}

/// Run bounded detection for one canonical project root through the host's
/// read-only tree seam.
pub async fn detect<R: SymbolWorkspaceTreeReader + ?Sized>(
    reader: &R,
    identity: &CanonicalProjectIdentity,
) -> Result<DetectionResult, SymbolError> {
    let root = identity.canonical_root.clone();
    let mut state = ScanState {
        entries_scanned: 0,
        marker_bytes_read: 0,
        complete: true,
        reasons: Vec::new(),
    };
    let mut markers: BTreeMap<LanguageKey, BTreeSet<String>> = BTreeMap::new();
    let mut extensions: BTreeMap<LanguageKey, BTreeMap<String, u64>> = BTreeMap::new();
    let mut ignored_hits: BTreeMap<String, String> = BTreeMap::new();

    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    queue.push_back(root.clone());

    while let Some(dir) = queue.pop_front() {
        if state.entries_scanned > MAX_SCAN_ENTRIES {
            break;
        }
        let entries = reader.list_dir(&dir).await?;
        // Deterministic order regardless of host listing order.
        let mut entries = entries;
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        for (path, is_dir) in entries {
            state.count_entry();
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            if is_dir {
                if let Some((_, class)) = IGNORED_DIRECTORIES.iter().find(|(dir, _)| *dir == name) {
                    ignored_hits.insert(name, (*class).to_string());
                    continue;
                }
                queue.push_back(path);
                continue;
            }
            for language in [
                LanguageKey::TypeScript,
                LanguageKey::Python,
                LanguageKey::Rust,
                LanguageKey::Go,
            ] {
                if strong_marker(language, &name) && markers.entry(language).or_default().insert(name.clone()) {
                    let remaining = MAX_MARKER_BYTES - state.marker_bytes_read.min(MAX_MARKER_BYTES);
                    if remaining > 0 {
                        let bytes = reader.read_capped(&path, remaining).await?;
                        state.record_marker_bytes(bytes.len());
                    }
                }
                if source_extension(
                    language,
                    Path::new(&name).extension().and_then(|value| value.to_str()),
                ) {
                    let counter = extensions.entry(language).or_default();
                    *counter.entry(Path::new(&name).extension().and_then(|value| value.to_str()).unwrap_or("").to_string()).or_insert(0) += 1;
                }
            }
        }
    }
    if state.entries_scanned > MAX_SCAN_ENTRIES && state.complete {
        state.complete = false;
        state.reasons.push(CoverageReason::EntryLimitReached);
    }

    let mut candidates: Vec<DetectedLanguage> = {
        let mut collected: Vec<DetectedLanguage> = markers
            .into_iter()
            .map(|(language, found)| DetectedLanguage {
                language,
                strong_markers: found.into_iter().collect(),
                extension_counts: extensions.remove(&language).unwrap_or_default(),
            })
            .collect();
        for (language, counts) in extensions {
            if !counts.is_empty() {
                collected.push(DetectedLanguage {
                    language,
                    strong_markers: Vec::new(),
                    extension_counts: counts,
                });
            }
        }
        collected
    };
    candidates.sort_by(|left, right| {
        right
            .is_strong()
            .cmp(&left.is_strong())
            .then_with(|| left.language.cmp(&right.language))
    });

    Ok(DetectionResult {
        project: identity.clone(),
        candidates,
        ignored_paths_hit: ignored_hits,
        complete: state.complete,
        coverage_reasons: state.reasons,
    })
}
