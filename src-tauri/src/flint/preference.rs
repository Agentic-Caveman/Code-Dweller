//! C15: trusted preference context for Flint's package-manager steering.
//!
//! C15 separates two questions that were previously conflated:
//!
//! - **Capability** ([`crate::flint::manifest`]): *may this executable run?*
//! - **Preference** (this module): *should the agent be reaching for this
//!   executable at all?*
//!
//! A preference steer is NOT a claim that the command is unsupported. It says:
//! "no trusted reason exists to choose this noncanonical tool, so use the
//! canonical one." That makes it conditional by nature — a trusted reason to use
//! the original tool must be able to bypass it and fall through to ordinary
//! capability classification.
//!
//! Both inputs are backend-derived and unforgeable:
//!
//! - [`PreferenceContext::user_tool`] comes from the real latest user message,
//!   stamped in `inference` and carried on `ToolExecutionMetadata` with
//!   `skip_deserializing`, exactly like `user_explicit_verbatim_shell`.
//! - [`PreferenceContext::project_tool`] is read from the filesystem at the
//!   authoritative working root. The model cannot conjure a lockfile by
//!   claiming one in a tool call.
//!
//! Deliberately conservative: an ambiguous or absent signal produces no
//! override, which means the canonical preference applies. Absence of evidence
//! must never manufacture certainty, and a steer never fabricates a grant for
//! its destination — the destination takes the normal capability path when the
//! agent actually runs it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// The bounded package-tool vocabulary C15 steers. Small on purpose: a fixed
/// set of well-known launchers, not a natural-language classifier.
///
/// `Serialize`/`Deserialize` exist so it can ride on
/// `ToolExecutionMetadata`, where the field is `skip_deserializing` — the
/// derives make the trusted value representable without ever letting a wire
/// payload supply it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PackageTool {
    Bun,
    Npm,
    Pnpm,
    Yarn,
    Pip,
}

impl PackageTool {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Bun => "bun",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Pip => "pip",
        }
    }

    /// The command that represents this tool in a `run_command` line. `npx` is
    /// the npm-ecosystem runner and `pip3` the pip alias, so a model asking for
    /// them is asking for this tool.
    pub(crate) fn from_command(command: &str) -> Option<Self> {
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

/// Where a preference override came from. User intent outranks project
/// evidence: an explicit "use npm for this" beats a `bun.lock` in the repo.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreferenceSource {
    UserExplicit,
    ProjectEvidence,
}

/// What the project itself says about its package manager.
///
/// The shapes are deliberately distinct. `Ambiguous` is not folded into `None`:
/// "conflicting evidence" and "no evidence" are different facts, and only the
/// second one means the canonical preference simply applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectPackageEvidence {
    /// `package.json` `packageManager` — the strongest explicit declaration.
    Declared(PackageTool),
    /// Exactly one lockfile/config family present.
    Single(PackageTool),
    /// Two or more different families present: no project intent is claimed.
    Ambiguous,
    /// No package-manager evidence anywhere up the root chain.
    None,
}

impl ProjectPackageEvidence {
    /// The tool this evidence selects, if it selects exactly one.
    pub(crate) fn selected(self) -> Option<PackageTool> {
        match self {
            Self::Declared(tool) | Self::Single(tool) => Some(tool),
            Self::Ambiguous | Self::None => None,
        }
    }
}

/// Lockfile / config markers per tool. Kept as data so the whole evidence
/// surface is reviewable in one place and a rename cannot orphan a family.
const EVIDENCE_FILES: &[(PackageTool, &[&str])] = &[
    (PackageTool::Bun, &["bun.lock", "bun.lockb"]),
    (PackageTool::Npm, &["package-lock.json", "npm-shrinkwrap.json"]),
    (PackageTool::Pnpm, &["pnpm-lock.yaml", "pnpm-workspace.yaml"]),
    (PackageTool::Yarn, &["yarn.lock"]),
];

/// Read `package.json`'s `packageManager` field, which Corepack writes as
/// `name@version` (e.g. `pnpm@9.1.0`). A bare name, a name outside the bounded
/// vocabulary, or unparsable JSON yields `None`: an unrecognized declaration is
/// not evidence for any tool C15 steers.
fn declared_package_manager(package_json: &Path) -> Option<PackageTool> {
    let text = std::fs::read_to_string(package_json).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let declared = value.get("packageManager")?.as_str()?;
    let name = declared.split('@').next()?.trim().to_ascii_lowercase();
    PackageTool::from_command(&name).filter(|tool| *tool != PackageTool::Pip)
}

/// Classify package-manager evidence at ONE directory.
pub(crate) fn project_evidence_at(root: &Path) -> ProjectPackageEvidence {
    if let Some(declared) = declared_package_manager(&root.join("package.json")) {
        return ProjectPackageEvidence::Declared(declared);
    }
    let present: BTreeSet<PackageTool> = EVIDENCE_FILES
        .iter()
        .filter(|(_, files)| files.iter().any(|file| root.join(file).exists()))
        .map(|(tool, _)| *tool)
        .collect();
    match present.len() {
        0 => ProjectPackageEvidence::None,
        1 => ProjectPackageEvidence::Single(*present.iter().next().expect("len is 1")),
        _ => ProjectPackageEvidence::Ambiguous,
    }
}

/// Classify package-manager evidence between `start` and `boundary`, inclusive.
///
/// The walk is BOUNDED on purpose. `boundary` is the authoritative workspace
/// root, and nothing above it is ever inspected: a `yarn.lock` in a parent
/// directory of the user's project must not be able to redefine the package
/// manager of a workspace. Only the first ancestor carrying ANY evidence is
/// classified, so a nested package in a monorepo is judged on its own evidence
/// rather than the repository top level.
///
/// If `start` is not inside `boundary` (a caller that passes an unrelated
/// directory), only `boundary` itself is considered — never its ancestors.
pub(crate) fn project_package_evidence(
    start: &Path,
    boundary: &Path,
) -> ProjectPackageEvidence {
    // Project evidence is meaningful only for an existing working directory.
    // Require successful canonicalization on BOTH endpoints before reading a
    // marker. Falling back to a lexical `workspace\..\outside` path would let
    // a nonexistent cwd climb outside the workspace on its next parent step.
    let Ok(boundary) = boundary.canonicalize() else {
        return ProjectPackageEvidence::None;
    };
    let Ok(start) = start.canonicalize() else {
        return ProjectPackageEvidence::None;
    };
    // Fail closed before reading a single marker outside the authoritative
    // workspace. This also catches a lexically-inside symlink/junction whose
    // canonical target escapes the workspace.
    if start != boundary && !start.starts_with(&boundary) {
        return ProjectPackageEvidence::None;
    }
    let mut current = Some(start);
    let mut reached_boundary = false;
    while let Some(dir) = current {
        if dir == boundary {
            reached_boundary = true;
        }
        let evidence = project_evidence_at(&dir);
        if evidence != ProjectPackageEvidence::None {
            return evidence;
        }
        if reached_boundary {
            // The boundary is inclusive and its ancestors are out of bounds.
            return ProjectPackageEvidence::None;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    ProjectPackageEvidence::None
}

/// Trusted, backend-only preference state for one tool execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PreferenceContext {
    /// The tool the real latest user message explicitly asked for.
    user_tool: Option<PackageTool>,
    /// The tool this project genuinely uses, when the evidence is unambiguous.
    project_tool: Option<PackageTool>,
}

impl PreferenceContext {
    /// No trusted override exists: the canonical preference applies.
    pub(crate) fn none() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn with_user_tool(tool: PackageTool) -> Self {
        Self {
            user_tool: Some(tool),
            project_tool: None,
        }
    }

    /// Derive the project half from the command's EFFECTIVE cwd, bounded by the
    /// authoritative workspace root. Ambiguous evidence yields `None`, so it
    /// cannot manufacture an override.
    ///
    /// `start` is the resolved working directory of the command being executed
    /// (not the repository top level), which is what makes a nested package in a
    /// monorepo resolve to its own package manager.
    pub(crate) fn for_working_root(
        user_tool: Option<PackageTool>,
        start: &Path,
        boundary: &Path,
    ) -> Self {
        Self {
            user_tool,
            project_tool: project_package_evidence(start, boundary).selected(),
        }
    }

    pub(crate) fn user_tool(&self) -> Option<PackageTool> {
        self.user_tool
    }

    #[cfg(test)]
    pub(crate) fn project_tool(&self) -> Option<PackageTool> {
        self.project_tool
    }

    /// Does trusted evidence say `command` is the tool this session/project
    /// actually wants? When true the preference steer is bypassed and the
    /// command takes the normal capability path.
    pub(crate) fn bypasses_preference(&self, command: &str) -> bool {
        let Some(requested) = PackageTool::from_command(command) else {
            return false;
        };
        // User intent outranks project evidence.
        self.user_tool == Some(requested) || self.project_tool == Some(requested)
    }

    /// Why the steer is being bypassed, for the teaching note.
    #[cfg(test)]
    pub(crate) fn bypass_source(&self, command: &str) -> Option<PreferenceSource> {
        let requested = PackageTool::from_command(command)?;
        if self.user_tool == Some(requested) {
            Some(PreferenceSource::UserExplicit)
        } else if self.project_tool == Some(requested) {
            Some(PreferenceSource::ProjectEvidence)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, name: &str) {
        std::fs::write(root.join(name), b"").unwrap();
    }

    #[test]
    fn package_json_alone_is_not_tool_specific_evidence() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "package.json");
        assert_eq!(
            project_evidence_at(temp.path()),
            ProjectPackageEvidence::None,
            "a bare package.json must not be read as npm intent"
        );
    }

    #[test]
    fn lockfile_families_are_strong_evidence() {
        for (file, expected) in [
            ("bun.lock", PackageTool::Bun),
            ("bun.lockb", PackageTool::Bun),
            ("package-lock.json", PackageTool::Npm),
            ("npm-shrinkwrap.json", PackageTool::Npm),
            ("pnpm-lock.yaml", PackageTool::Pnpm),
            ("pnpm-workspace.yaml", PackageTool::Pnpm),
            ("yarn.lock", PackageTool::Yarn),
        ] {
            let temp = tempfile::tempdir().unwrap();
            touch(temp.path(), file);
            assert_eq!(
                project_evidence_at(temp.path()),
                ProjectPackageEvidence::Single(expected),
                "{file}"
            );
        }
    }

    #[test]
    fn package_manager_declaration_outranks_lockfiles() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("package.json"),
            br#"{"packageManager":"pnpm@9.1.0"}"#,
        )
        .unwrap();
        touch(temp.path(), "yarn.lock");
        assert_eq!(
            project_evidence_at(temp.path()),
            ProjectPackageEvidence::Declared(PackageTool::Pnpm)
        );
    }

    #[test]
    fn conflicting_families_are_ambiguous_not_arbitrary() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "yarn.lock");
        touch(temp.path(), "pnpm-lock.yaml");
        assert_eq!(
            project_evidence_at(temp.path()),
            ProjectPackageEvidence::Ambiguous
        );
        assert_eq!(ProjectPackageEvidence::Ambiguous.selected(), None);
    }

    #[test]
    fn unknown_package_manager_declaration_is_not_evidence() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("package.json"),
            br#"{"packageManager":"deno@2.0.0"}"#,
        )
        .unwrap();
        assert_eq!(project_evidence_at(temp.path()), ProjectPackageEvidence::None);
    }

    #[test]
    fn nearest_package_root_wins_in_a_monorepo() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "bun.lock");
        let nested = temp.path().join("packages").join("app");
        std::fs::create_dir_all(&nested).unwrap();
        touch(&nested, "pnpm-lock.yaml");
        assert_eq!(
            project_package_evidence(&nested, temp.path()),
            ProjectPackageEvidence::Single(PackageTool::Pnpm),
            "a nested package must be judged on its own evidence"
        );
    }

    /// C15: the ancestor walk is bounded by the authoritative workspace root.
    /// A lockfile ABOVE the workspace must never redefine the project.
    #[test]
    fn ancestor_search_never_escapes_the_workspace_root() {
        let temp = tempfile::tempdir().unwrap();
        // An outer directory that is emphatically a yarn project...
        touch(temp.path(), "yarn.lock");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        // ...but the authoritative workspace has no package evidence of its own.
        assert_eq!(
            project_package_evidence(&workspace, &workspace),
            ProjectPackageEvidence::None,
            "a lockfile above the workspace root must not be visible"
        );
        // The workspace's own evidence is still found, because the boundary is
        // inclusive.
        touch(&workspace, "bun.lock");
        assert_eq!(
            project_package_evidence(&workspace, &workspace),
            ProjectPackageEvidence::Single(PackageTool::Bun)
        );

        // An explicitly outside start is rejected before any marker there can
        // influence the result.
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        touch(&outside, "pnpm-lock.yaml");
        assert_eq!(
            project_package_evidence(&outside, &workspace),
            ProjectPackageEvidence::None
        );

        // A nonexistent cwd with lexical `..` components must also fail closed
        // before its existing outside parent can be inspected.
        let nonexistent_escape = workspace.join("..").join("outside").join("missing");
        assert_eq!(
            project_package_evidence(&nonexistent_escape, &workspace),
            ProjectPackageEvidence::None
        );
    }

    #[test]
    fn user_intent_outranks_project_evidence() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "bun.lock");
        let context =
            PreferenceContext::for_working_root(Some(PackageTool::Npm), temp.path(), temp.path());
        assert!(context.bypasses_preference("npm"));
        assert!(context.bypasses_preference("npx"));
        assert!(!context.bypasses_preference("yarn"));
        assert_eq!(
            context.bypass_source("npm"),
            Some(PreferenceSource::UserExplicit)
        );
    }

    #[test]
    fn project_evidence_bypasses_only_its_own_family() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "package-lock.json");
        let context = PreferenceContext::for_working_root(None, temp.path(), temp.path());
        assert!(context.bypasses_preference("npm"));
        assert!(!context.bypasses_preference("pnpm"));
        assert_eq!(
            context.bypass_source("npm"),
            Some(PreferenceSource::ProjectEvidence)
        );
    }

    #[test]
    fn ambiguous_project_evidence_creates_no_override() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "yarn.lock");
        touch(temp.path(), "pnpm-lock.yaml");
        let context = PreferenceContext::for_working_root(None, temp.path(), temp.path());
        assert_eq!(context.project_tool(), None);
        assert!(!context.bypasses_preference("yarn"));
        assert!(!context.bypasses_preference("pnpm"));
    }

    #[test]
    fn non_package_commands_never_bypass() {
        let context = PreferenceContext::with_user_tool(PackageTool::Npm);
        for command in ["curl", "sudo", "fetch", "git", "ls"] {
            assert!(!context.bypasses_preference(command), "{command}");
            assert_eq!(context.bypass_source(command), None, "{command}");
        }
    }

    #[test]
    fn no_evidence_at_all_leaves_the_canonical_preference_in_force() {
        let temp = tempfile::tempdir().unwrap();
        let context = PreferenceContext::for_working_root(None, temp.path(), temp.path());
        assert_eq!(context.project_tool(), None);
        for command in ["npm", "pnpm", "yarn", "npx", "bunx"] {
            assert!(!context.bypasses_preference(command), "{command}");
        }
    }
}
