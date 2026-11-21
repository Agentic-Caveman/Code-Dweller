//! C15: trusted preference context for Standalone's package-tool steering.
//!
//! Standalone has no session UI or conversation history, so it must not pretend
//! to derive Human intent the way Code Dweller does. Its host can, however,
//! supply the authoritative workspace root, allowing the runtime to derive the
//! same bounded project evidence from real project files. What C15 requires is
//! that the SAME observable contract be expressible, and it is:
//!
//! - preference evidence present for the original command
//!   → the preference redirect is bypassed, and the command takes the normal
//!   capability-resolution path (granted / known-unavailable / unknown);
//! - no preference evidence
//!   → the canonical preference steer, which fabricates no grant.
//!
//! The evidence arrives as an explicit, trusted [`PreferenceContext`] on the
//! execution request. It is host-supplied, never derived from the script being
//! executed, so a script cannot talk itself into an override. A host with no
//! preference to express simply leaves it `none()`.
//!
//! This mirrors `flint::preference` in Code Dweller. The representation differs
//! (a plain request field here versus a backend-stamped metadata field plus a
//! working-root scan there) but the decision is identical.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// The bounded package-tool vocabulary C15 steers. Identical to Code Dweller's,
/// because the steer itself is the shared public contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageTool {
    Bun,
    Npm,
    Pnpm,
    Yarn,
    Pip,
}

impl PackageTool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bun => "bun",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Pip => "pip",
        }
    }

    /// The command that represents this tool in a script line. `npx` is the
    /// npm-ecosystem runner and `pip3` the pip alias, so a script asking for
    /// them is asking for this tool.
    pub fn from_command(command: &str) -> Option<Self> {
        match command {
            "bun" | "bunx" => Some(Self::Bun),
            "npm" | "npx" => Some(Self::Npm),
            "pnpm" => Some(Self::Pnpm),
            "yarn" => Some(Self::Yarn),
            "pip" | "pip3" => Some(Self::Pip),
            _ => None,
        }
    }
}

/// Trusted preference evidence, supplied by the host at build time.
///
/// Standalone has no session UI and no conversation history, so it cannot derive
/// user intent the way Code Dweller does. It therefore receives whatever
/// evidence the embedding host has, and defaults to "none" — which is the
/// canonical-preference case. The decision this produces is identical to Code
/// Dweller's, which is what C15 convergence requires.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceContext {
    /// The tool the host has established this session should use. `None` means
    /// no trusted reason, so the canonical preference applies.
    user_package_tool: Option<PackageTool>,
    /// The authoritative workspace root. It bounds the project-evidence walk so a
    /// lockfile above the workspace can never redefine the project.
    workspace_root: String,
}

impl PreferenceContext {
    /// No trusted evidence: the canonical preference applies, and no project
    /// evidence is consulted.
    pub fn none() -> Self {
        Self::default()
    }

    /// The host's explicit user choice, with no project evidence.
    pub fn for_tool(tool: PackageTool) -> Self {
        Self {
            user_package_tool: Some(tool),
            workspace_root: String::new(),
        }
    }

    pub fn user_package_tool(&self) -> Option<PackageTool> {
        self.user_package_tool
    }

    /// Does trusted evidence say `command` is the tool that belongs here? When
    /// true the preference redirect is bypassed and the command takes the normal
    /// capability path.
    pub fn bypasses_preference(&self, command: &str) -> bool {
        let Some(requested) = PackageTool::from_command(command) else {
            return false;
        };
        self.user_package_tool == Some(requested)
    }
}

/// Lockfile / config markers per tool, kept as data so the evidence surface is
/// reviewable in one place.
const EVIDENCE_FILES: &[(PackageTool, &[&str])] = &[
    (PackageTool::Bun, &["bun.lock", "bun.lockb"]),
    (PackageTool::Npm, &["package-lock.json", "npm-shrinkwrap.json"]),
    (PackageTool::Pnpm, &["pnpm-lock.yaml", "pnpm-workspace.yaml"]),
    (PackageTool::Yarn, &["yarn.lock"]),
];

fn evidence_at(root: &Path) -> Option<PackageTool> {
    if let Some(declared) = declared_package_manager(&root.join("package.json")) {
        return Some(declared);
    }
    // `package.json` alone is NOT tool-specific evidence.
    let mut found: Vec<PackageTool> = EVIDENCE_FILES
        .iter()
        .filter(|(_, files)| files.iter().any(|file| root.join(file).exists()))
        .map(|(tool, _)| *tool)
        .collect();
    found.sort();
    found.dedup();
    // Conflicting families select nothing, so ambiguity can never manufacture an
    // override.
    match found.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn declared_package_manager(package_json: &Path) -> Option<PackageTool> {
    let text = std::fs::read_to_string(package_json).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let declared = value.get("packageManager")?.as_str()?;
    let name = declared.split('@').next()?.trim().to_ascii_lowercase();
    PackageTool::from_command(&name).filter(|tool| *tool != PackageTool::Pip)
}

/// Project evidence for `start`, walking toward `workspace_root` INCLUSIVE and
/// never above it.
pub fn project_tool_for(start: &Path, workspace_root: &Path) -> Option<PackageTool> {
    let boundary = workspace_root.canonicalize().ok()?;
    let start = start.canonicalize().ok()?;
    if start != boundary && !start.starts_with(&boundary) {
        return None;
    }
    let mut current = Some(start);
    let mut reached_boundary = false;
    while let Some(dir) = current {
        if dir == boundary {
            reached_boundary = true;
        }
        if let Some(tool) = evidence_at(&dir) {
            return Some(tool);
        }
        if reached_boundary {
            return None;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    None
}

impl PreferenceContext {
    /// Derive the project half from the command's EFFECTIVE cwd, bounded by the
    /// authoritative workspace root. Standalone's host has no project detector
    /// of its own, so the host passes the workspace root at build time and this
    /// reads the filesystem per command — which is what makes a nested package
    /// in a monorepo resolve to its own package manager.
    pub fn with_workspace_root(mut self, workspace_root: &Path) -> Self {
        self.workspace_root = workspace_root.to_string_lossy().into_owned();
        self
    }

    /// The project tool for a command running at `cwd`, or `None` when there is
    /// no unambiguous evidence within the workspace boundary.
    pub fn project_tool(&self, cwd: &Path) -> Option<PackageTool> {
        if self.workspace_root.is_empty() {
            return None;
        }
        project_tool_for(cwd, Path::new(&self.workspace_root))
    }
}

