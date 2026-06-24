// ---------------------------------------------------------------------------
// Soul capability matrix — canonical source of truth (WS2).
//
// This module is the single owner of per-soul capability declarations.
// All downstream consumers are DERIVED from or DRIFT-TESTED against this:
//   - soul markdown/prose    (soul_defaults.rs constants)
//   - scoped_tools_for_soul  (sub_agents.rs)
//   - plan preflight         (WS3, not yet implemented)
//   - output write scoping   (WS4, not yet implemented)
//
// WS2↔WS4 INVARIANT: `granted_tools` is what scoped_tools_for_soul returns
// today (no per-task write-scope context). `artifact_write_tools` declares
// tools the soul MAY receive once WS4 enforces task-scoped output mode.
// Do NOT move artifact_write_tools into granted_tools before WS4 lands.
// ---------------------------------------------------------------------------

pub struct SoulCapability {
    pub id: &'static str,
    /// Closed input kinds this soul may be assigned in a plan task.
    pub allowed_input_kinds: &'static [&'static str],
    /// output.kind values this soul may be assigned.
    pub allowed_output_kinds: &'static [&'static str],
    /// Tools returned by scoped_tools_for_soul — always granted in agentic context.
    pub granted_tools: &'static [&'static str],
    /// Tools this soul may receive when WS4 task-scope permits artifact write.
    /// NOT included in scoped_tools_for_soul until WS4 exists.
    pub artifact_write_tools: &'static [&'static str],
    /// Tools explicitly forbidden for this soul — must not appear in prose or runtime grants.
    pub forbidden_tools: &'static [&'static str],
    pub write_scope: &'static str,
    pub source_root_write: bool,
    pub may_use_web_search: bool,
    pub may_run_commands: bool,
    pub deliverable_style: &'static str,
    pub evidence_expectations: &'static str,
}

pub static SOUL_CAPABILITY_MATRIX: &[SoulCapability] = &[
    SoulCapability {
        id: "CODING",
        allowed_input_kinds: &[
            "file_read",
            "codebase_search",
            "dependency",
            "external_read",
        ],
        allowed_output_kinds: &["the_cave", "source_root_write", "none"],
        granted_tools: &[
            "read_file",
            "write_file",
            "write_file_chunked",
            "run_command",
        ],
        artifact_write_tools: &[],
        forbidden_tools: &["tavily_search"],
        write_scope: "source_root",
        source_root_write: true,
        may_use_web_search: false,
        may_run_commands: true,
        deliverable_style: "code_artifacts_and_findings",
        evidence_expectations: "file:line citation for every finding",
    },
    SoulCapability {
        id: "WRITER",
        allowed_input_kinds: &[
            "file_read",
            "codebase_search",
            "dependency",
            "external_read",
        ],
        allowed_output_kinds: &["the_cave", "none"],
        granted_tools: &["read_file", "write_file", "write_file_chunked"],
        artifact_write_tools: &[],
        forbidden_tools: &["run_command", "tavily_search"],
        write_scope: "the_cave_only",
        source_root_write: false,
        may_use_web_search: false,
        may_run_commands: false,
        deliverable_style: "structured_report",
        evidence_expectations: "cited sources or dependency artifact references",
    },
    SoulCapability {
        id: "RESEARCH",
        allowed_input_kinds: &[
            "file_read",
            "codebase_search",
            "dependency",
            "external_read",
        ],
        allowed_output_kinds: &["the_cave", "none"],
        // Base runtime grant (no write_file_chunked until WS4 task-scope enforces it).
        granted_tools: &["read_file", "read_json", "search_files"],
        // write_file_chunked is declared here for WS4 to consume; forbidden from prose as
        // an always-available claim until that grant is live.
        artifact_write_tools: &["write_file_chunked"],
        forbidden_tools: &["tavily_search", "run_command", "write_file"],
        write_scope: "the_cave_only",
        source_root_write: false,
        may_use_web_search: false,
        may_run_commands: false,
        deliverable_style: "research_brief",
        evidence_expectations: "every claim cited with file:line or search result",
    },
    SoulCapability {
        id: "GENERALIST",
        allowed_input_kinds: &[
            "file_read",
            "codebase_search",
            "dependency",
            "external_read",
        ],
        allowed_output_kinds: &["the_cave", "none"],
        // Explicit arm — was falling through to default ["read_file"] before WS2.
        granted_tools: &["read_file", "search_files"],
        artifact_write_tools: &["write_file_chunked"],
        forbidden_tools: &["tavily_search", "run_command", "write_file"],
        write_scope: "the_cave_only",
        source_root_write: false,
        may_use_web_search: false,
        may_run_commands: false,
        deliverable_style: "structured_summary",
        evidence_expectations: "concrete outputs listed in artifacts field",
    },
    // REVIEWER is not a worker soul (not in worker_soul_allowlist) but is represented
    // here so the matrix is complete and drift tests can cover its runtime grant.
    SoulCapability {
        id: "REVIEWER",
        allowed_input_kinds: &["file_read", "dependency", "external_read"],
        allowed_output_kinds: &["none"],
        granted_tools: &["read_file", "read_json"],
        artifact_write_tools: &[],
        forbidden_tools: &["write_file", "write_file_chunked", "run_command", "tavily_search"],
        write_scope: "none",
        source_root_write: false,
        may_use_web_search: false,
        may_run_commands: false,
        deliverable_style: "review_verdict",
        evidence_expectations: "per-criterion pass/fail with artifact reference",
    },
];

/// Look up a soul's capability entry by id.
pub fn soul_capability(id: &str) -> Option<&'static SoulCapability> {
    SOUL_CAPABILITY_MATRIX.iter().find(|s| s.id == id)
}

/// All tools a soul is ever permitted to use (granted + conditional artifact-write).
/// Used by drift tests to validate prose claims.
pub fn all_permitted_tools(id: &str) -> Vec<&'static str> {
    match soul_capability(id) {
        Some(cap) => cap
            .granted_tools
            .iter()
            .chain(cap.artifact_write_tools.iter())
            .copied()
            .collect(),
        None => vec![],
    }
}
