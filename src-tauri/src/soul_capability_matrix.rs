// ---------------------------------------------------------------------------
// Soul capability matrix - canonical source of truth (WS2).
//
// This module is the single owner of per-soul capability declarations.
// All downstream consumers are DERIVED from or DRIFT-TESTED against this:
//   - soul markdown/prose    (soul_defaults.rs constants)
//   - scoped_tools_for_soul  (sub_agents.rs)
//   - output write scoping   (sub_agents.rs / path_resolution.rs)
//
// WS2/WS4 INVARIANT: `granted_tools` is what scoped_tools_for_soul returns
// as the base grant. `artifact_write_tools` declares tools the soul MAY receive
// from the run's scoped tools when its output scope authorizes artifact
// writes. Do NOT move conditional artifact-write tools into the base grant.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
pub const BUNDLED_SOUL_CAPABILITY_JSON: &str =
    include_str!("../config/souls/capability_matrix.json");

const BROWSER_AND_DEBUG_TOOLS: &[&str] = &[
    "browser_navigate",
    "browser_open_local",
    "browser_scrape",
    "browser_read_page",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
    "browser_tabs",
    "browser_set_viewport",
    "debug_attach",
    "debug_dom",
    "debug_console",
    "debug_network",
    "debug_screenshot",
    "debug_eval",
    "debug_drive",
    "debug_detach",
];

const WEB_BROWSER_AND_DEBUG_TOOLS: &[&str] = &[
    "tavily_search",
    "brave_search",
    "browser_navigate",
    "browser_open_local",
    "browser_scrape",
    "browser_read_page",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
    "browser_tabs",
    "browser_set_viewport",
    "debug_attach",
    "debug_dom",
    "debug_console",
    "debug_network",
    "debug_screenshot",
    "debug_eval",
    "debug_drive",
    "debug_detach",
];

pub struct SoulCapability {
    pub id: &'static str,
    /// Closed input kinds this soul may be assigned in a plan task.
    pub allowed_input_kinds: &'static [&'static str],
    /// output.kind values this soul may be assigned.
    pub allowed_output_kinds: &'static [&'static str],
    /// Tools returned by scoped_tools_for_soul - always granted in agentic context.
    pub granted_tools: &'static [&'static str],
    /// Tools this soul may receive when task-scoped output permits artifact write.
    /// Never included in the soul's base grant.
    pub artifact_write_tools: &'static [&'static str],
    /// Tools explicitly forbidden for this soul - must not appear in prose or runtime grants.
    pub forbidden_tools: &'static [&'static str],
    pub write_scope: &'static str,
    pub source_root_write: bool,
    pub may_use_web_search: bool,
    pub may_run_commands: bool,
    pub deliverable_style: &'static str,
    pub evidence_expectations: &'static str,
}

/// Host-owned semantic authority classes used by delegation leases, workspace
/// routing, and runtime admission. These names are durable wire/state values;
/// tool strings are classified here once rather than reinterpreted by callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SemanticAuthority {
    ProjectRead,
    ProjectSearch,
    ArtifactWriteCave,
    SourceWrite,
    CommandExecute,
    ValidationExecute,
    WebSearch,
    BrowserControl,
    DebugControl,
}

impl SemanticAuthority {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectRead => "project_read",
            Self::ProjectSearch => "project_search",
            Self::ArtifactWriteCave => "artifact_write_cave",
            Self::SourceWrite => "source_write",
            Self::CommandExecute => "command_execute",
            Self::ValidationExecute => "validation_execute",
            Self::WebSearch => "web_search",
            Self::BrowserControl => "browser_control",
            Self::DebugControl => "debug_control",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "project_read" => Some(Self::ProjectRead),
            "project_search" => Some(Self::ProjectSearch),
            "artifact_write_cave" => Some(Self::ArtifactWriteCave),
            "source_write" => Some(Self::SourceWrite),
            "command_execute" => Some(Self::CommandExecute),
            "validation_execute" => Some(Self::ValidationExecute),
            "web_search" => Some(Self::WebSearch),
            "browser_control" => Some(Self::BrowserControl),
            "debug_control" => Some(Self::DebugControl),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SemanticAuthoritySet(BTreeSet<SemanticAuthority>);

impl SemanticAuthoritySet {
    fn new() -> Self {
        Self(BTreeSet::new())
    }

    fn insert(&mut self, authority: SemanticAuthority) {
        self.0.insert(authority);
    }

    pub(crate) fn contains(&self, authority: SemanticAuthority) -> bool {
        self.0.contains(&authority)
    }

    /// Semantic authority ONLY (four-mode plan §4.3, F2): whether this run
    /// possesses project-mutation or command/validation execution authority at
    /// all. This predicate must never decide filesystem placement by itself —
    /// placement is resolved from the captured session policy and the
    /// per-delegation isolation request (workspace_assignment::
    /// resolve_delegation_placement), with this predicate as one input.
    pub(crate) fn may_mutate_project_or_execute(&self) -> bool {
        self.contains(SemanticAuthority::SourceWrite)
            || self.contains(SemanticAuthority::CommandExecute)
            || self.contains(SemanticAuthority::ValidationExecute)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|authority| authority.as_str().to_string())
            .collect()
    }

    /// Whether a persisted authority summary (a lease's `authoritySummary`)
    /// names mutation/command authority. The summary is the durable projection
    /// of [`SemanticAuthoritySet`]; this keeps reconcile paths and assignment
    /// recording on the SAME semantic predicate as preflight.
    pub(crate) fn authority_summary_mutates(names: &[String]) -> bool {
        names
            .iter()
            .filter_map(|name| SemanticAuthority::parse(name))
            .any(|authority| {
                matches!(
                    authority,
                    SemanticAuthority::SourceWrite
                        | SemanticAuthority::CommandExecute
                        | SemanticAuthority::ValidationExecute
                )
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SemanticAuthorityError {
    UnknownSoul { soul_id: String },
    ToolOutsideCapabilityCeiling { soul_id: String, tool: String },
    UnknownToolEffect { soul_id: String, tool: String },
}

impl std::fmt::Display for SemanticAuthorityError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownSoul { soul_id } => write!(formatter, "unknown soul: {soul_id}"),
            Self::ToolOutsideCapabilityCeiling { soul_id, tool } => write!(
                formatter,
                "tool {tool} is outside the capability matrix ceiling for {soul_id}"
            ),
            Self::UnknownToolEffect { soul_id, tool } => write!(
                formatter,
                "tool {tool} has no audited semantic effect for {soul_id}"
            ),
        }
    }
}

impl std::error::Error for SemanticAuthorityError {}

fn mutation_authority(capability: &SoulCapability) -> Option<SemanticAuthority> {
    if capability.source_root_write || capability.write_scope == "source_root" {
        Some(SemanticAuthority::SourceWrite)
    } else if capability.write_scope == "the_cave_only" {
        Some(SemanticAuthority::ArtifactWriteCave)
    } else {
        None
    }
}

fn semantic_effect_for_tool(
    capability: &SoulCapability,
    tool: &str,
) -> Option<SemanticAuthority> {
    match tool {
        "skill_invoke"
        | "read_file"
        | "read_file_range"
        | "read_around_match"
        | "read_json"
        | "read_large_file_range"
        | "watch_file"
        | "git_status"
        | "git_diff"
        | "git_branches"
        | "get_symbols_overview" => Some(SemanticAuthority::ProjectRead),
        "search_files" | "list_directory" | "search_large_file" | "watch_directory" => {
            Some(SemanticAuthority::ProjectSearch)
        }
        "find_symbol" | "find_references" => Some(SemanticAuthority::ProjectSearch),
        "rename_symbol" => mutation_authority(capability),
        "write_file" | "write_file_chunked" | "edit_file" => mutation_authority(capability),
        "run_command"
        | "read_command_job"
        | "read_command_output"
        | "wait_command_job"
        | "stop_command_job"
        | "run_process_check" => Some(SemanticAuthority::CommandExecute),
        "validate_project" => Some(SemanticAuthority::ValidationExecute),
        "tavily_search" | "brave_search" | "http_request" => {
            Some(SemanticAuthority::WebSearch)
        }
        tool if tool.starts_with("browser_") => Some(SemanticAuthority::BrowserControl),
        tool if tool.starts_with("debug_") => Some(SemanticAuthority::DebugControl),
        _ => None,
    }
}

/// Derive the semantic authority of an already-attenuated tool set. The input
/// must still be beneath the soul's product matrix ceiling, and every retained
/// tool must have an audited effect before the lease can be created.
pub(crate) fn derive_semantic_authority(
    soul_id: &str,
    tools: &[String],
) -> Result<SemanticAuthoritySet, SemanticAuthorityError> {
    let capability = soul_capability(soul_id).ok_or_else(|| SemanticAuthorityError::UnknownSoul {
        soul_id: soul_id.to_string(),
    })?;
    let ceiling = all_permitted_tools(soul_id);
    let mut authority = SemanticAuthoritySet::new();
    for tool in tools {
        if !ceiling.iter().any(|allowed| *allowed == tool) {
            return Err(SemanticAuthorityError::ToolOutsideCapabilityCeiling {
                soul_id: soul_id.to_string(),
                tool: tool.clone(),
            });
        }
        let effect = semantic_effect_for_tool(capability, tool).ok_or_else(|| {
            SemanticAuthorityError::UnknownToolEffect {
                soul_id: soul_id.to_string(),
                tool: tool.clone(),
            }
        })?;
        authority.insert(effect);
    }
    Ok(authority)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DelegationProfile {
    Inspect,
    Artifact,
    Edit,
    Execute,
    Full,
}

impl DelegationProfile {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inspect" => Some(Self::Inspect),
            "artifact" => Some(Self::Artifact),
            "edit" => Some(Self::Edit),
            "execute" => Some(Self::Execute),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::Artifact => "artifact",
            Self::Edit => "edit",
            Self::Execute => "execute",
            Self::Full => "full",
        }
    }

    fn allows(self, authority: SemanticAuthority) -> bool {
        match self {
            Self::Inspect => matches!(
                authority,
                SemanticAuthority::ProjectRead
                    | SemanticAuthority::ProjectSearch
                    | SemanticAuthority::WebSearch
                    | SemanticAuthority::BrowserControl
                    | SemanticAuthority::DebugControl
            ),
            Self::Artifact => !matches!(
                authority,
                SemanticAuthority::SourceWrite
                    | SemanticAuthority::CommandExecute
                    | SemanticAuthority::ValidationExecute
            ),
            Self::Edit => !matches!(
                authority,
                SemanticAuthority::CommandExecute | SemanticAuthority::ValidationExecute
            ),
            Self::Execute | Self::Full => true,
        }
    }
}

/// Apply a host-defined delegation profile to a matrix/manifest-bounded tool
/// set. Profiles only remove tools; they never create authority.
pub(crate) fn attenuate_tools_for_profile(
    soul_id: &str,
    tools: &[String],
    profile: DelegationProfile,
) -> Result<Vec<String>, SemanticAuthorityError> {
    let capability = soul_capability(soul_id).ok_or_else(|| SemanticAuthorityError::UnknownSoul {
        soul_id: soul_id.to_string(),
    })?;
    let ceiling = all_permitted_tools(soul_id);
    let mut retained = Vec::new();
    for tool in tools {
        if !ceiling.iter().any(|allowed| *allowed == tool) {
            return Err(SemanticAuthorityError::ToolOutsideCapabilityCeiling {
                soul_id: soul_id.to_string(),
                tool: tool.clone(),
            });
        }
        let effect = semantic_effect_for_tool(capability, tool).ok_or_else(|| {
            SemanticAuthorityError::UnknownToolEffect {
                soul_id: soul_id.to_string(),
                tool: tool.clone(),
            }
        })?;
        if profile.allows(effect) {
            retained.push(tool.clone());
        }
    }
    retained.sort();
    retained.dedup();
    Ok(retained)
}

/// Fingerprint only the matrix fields that can change delegation authority.
/// Ordering is canonicalized so harmless declaration reordering does not
/// create a new lease identity.
pub(crate) fn capability_matrix_fingerprint(
    soul_id: &str,
) -> Result<String, SemanticAuthorityError> {
    let capability = soul_capability(soul_id).ok_or_else(|| SemanticAuthorityError::UnknownSoul {
        soul_id: soul_id.to_string(),
    })?;
    let mut granted = capability.granted_tools.to_vec();
    granted.sort_unstable();
    granted.dedup();
    let mut artifact = capability.artifact_write_tools.to_vec();
    artifact.sort_unstable();
    artifact.dedup();
    let canonical = serde_json::json!({
        "id": capability.id,
        "grantedTools": granted,
        "artifactWriteTools": artifact,
        "writeScope": capability.write_scope,
        "sourceRootWrite": capability.source_root_write,
        "mayUseWebSearch": capability.may_use_web_search,
        "mayRunCommands": capability.may_run_commands,
    });
    let bytes = serde_json::to_vec(&canonical)
        .expect("serializing capability-matrix authority cannot fail");
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub static SOUL_CAPABILITY_MATRIX: &[SoulCapability] = &[
    SoulCapability {
        id: "CODING",
        allowed_input_kinds: &[
            "file_read",
            "codebase_search",
            "dependency",
            "external_read",
            "user_instruction",
        ],
        allowed_output_kinds: &["the_cave", "source_root_write", "none"],
        granted_tools: &[
            "read_file",
            "skill_invoke",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
            "validate_project",
            "watch_file",
            "watch_directory",
            "search_large_file",
            "read_large_file_range",
            "get_symbols_overview",
            "find_symbol",
            "find_references",
            "rename_symbol",
            "git_status",
            "git_diff",
            "git_branches",
            // A soul granted `run_command` must be able to finish what it
            // starts. `disposition=background` exists for work that may not
            // exit on its own, and without these a run could launch a server
            // and then neither read its output, nor learn whether it came up,
            // nor stop it — a leaked process with no handle. `run_command`'s
            // own description names them, so the model was told to use tools
            // its scope refused.
            "read_command_job",
            "read_command_output",
            "wait_command_job",
            "stop_command_job",
            "run_process_check",
            "http_request",
        ],
        artifact_write_tools: &[],
        forbidden_tools: WEB_BROWSER_AND_DEBUG_TOOLS,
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
            "user_instruction",
        ],
        allowed_output_kinds: &["the_cave", "none"],
        granted_tools: &[
            "read_file",
            "skill_invoke",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "write_file",
            "write_file_chunked",
            // A rejected draft is usually a paragraph, not a document. Without
            // this, the only way to change one line of a finished artifact was
            // to regenerate the whole piece -- paying for every word again, and
            // risking the rest of the voice drifting on the rewrite.
            "edit_file",
            "search_large_file",
            "read_large_file_range",
            "get_symbols_overview",
            "find_symbol",
            "find_references",
        ],
        artifact_write_tools: &[],
        forbidden_tools: &[
            "run_command",
            "tavily_search",
            "brave_search",
            "browser_navigate",
            "browser_open_local",
            "browser_scrape",
            "browser_read_page",
            "browser_search",
            "browser_screenshot",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
            "browser_wait_for",
            "browser_tabs",
            "browser_set_viewport",
            "debug_attach",
            "debug_dom",
            "debug_console",
            "debug_network",
            "debug_screenshot",
            "debug_eval",
            "debug_drive",
            "debug_detach",
        ],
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
            "web_search",
            "user_instruction",
        ],
        allowed_output_kinds: &["the_cave", "none"],
        granted_tools: &[
            "read_file",
            "skill_invoke",
            "read_json",
            "search_files",
            "list_directory",
            "read_large_file_range",
            "search_large_file",
            "read_file_range",
            "read_around_match",
            "get_symbols_overview",
            "find_symbol",
            "find_references",
            "tavily_search",
        ],
        // Artifact writes are conditional on task output scope.
        artifact_write_tools: &["write_file", "write_file_chunked"],
        forbidden_tools: BROWSER_AND_DEBUG_TOOLS,
        write_scope: "the_cave_only",
        source_root_write: false,
        may_use_web_search: true,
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
            "user_instruction",
        ],
        allowed_output_kinds: &["the_cave", "source_root_write", "none"],
        granted_tools: &[
            "read_file",
            "skill_invoke",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
            "validate_project",
            "search_large_file",
            "read_large_file_range",
            "get_symbols_overview",
            "find_symbol",
            "find_references",
            "rename_symbol",
            // Same rule as CODING: `run_command` without these can start
            // background work it cannot poll, verify or stop.
            "read_command_job",
            "read_command_output",
            "wait_command_job",
            "stop_command_job",
            "run_process_check",
            "http_request",
        ],
        artifact_write_tools: &[],
        forbidden_tools: WEB_BROWSER_AND_DEBUG_TOOLS,
        write_scope: "source_root",
        source_root_write: true,
        may_use_web_search: false,
        may_run_commands: true,
        deliverable_style: "structured_summary",
        evidence_expectations: "concrete outputs listed in artifacts field",
    },
    SoulCapability {
        id: "GOALKEEPER",
        allowed_input_kinds: &["user_instruction"],
        allowed_output_kinds: &["none"],
        granted_tools: &[],
        artifact_write_tools: &[],
        forbidden_tools: &[
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
            "read_file",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "search_large_file",
            "read_large_file_range",
            "tavily_search",
            "brave_search",
            "browser_navigate",
            "browser_open_local",
            "browser_scrape",
            "browser_read_page",
            "browser_search",
            "browser_screenshot",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
            "browser_wait_for",
            "browser_tabs",
            "browser_set_viewport",
            "debug_attach",
            "debug_dom",
            "debug_console",
            "debug_network",
            "debug_screenshot",
            "debug_eval",
            "debug_drive",
            "debug_detach",
        ],
        write_scope: "none",
        source_root_write: false,
        may_use_web_search: false,
        may_run_commands: false,
        deliverable_style: "goal_verdict",
        evidence_expectations: "met/not-met with the missing delta named",
    },
    SoulCapability {
        id: "BROWSER",
        allowed_input_kinds: &["file_read", "dependency", "external_read", "user_instruction"],
        allowed_output_kinds: &["none"],
        granted_tools: &[
            "browser_navigate",
            "browser_open_local",
            "browser_scrape",
            "browser_read_page",
            "browser_search",
            "browser_screenshot",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
            "browser_wait_for",
            "browser_tabs",
            "browser_set_viewport",
            "debug_attach",
            "debug_dom",
            "debug_console",
            "debug_network",
            "debug_screenshot",
            "debug_eval",
            "debug_drive",
            "debug_detach",
            "read_file",
            "read_json",
        ],
        artifact_write_tools: &[],
        forbidden_tools: &[
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
        ],
        write_scope: "none",
        source_root_write: false,
        may_use_web_search: false,
        may_run_commands: false,
        deliverable_style: "browser_observation",
        evidence_expectations:
            "browser snapshots, screenshots, DOM, console, or network observations",
    },
];

/// Look up a soul's capability entry by id.
pub fn soul_capability(id: &str) -> Option<&'static SoulCapability> {
    debug_assert!(
        assert_json_matrix_matches_runtime(BUNDLED_SOUL_CAPABILITY_JSON).is_ok(),
        "canonical soul capability JSON drifted from the Rust-facing runtime mirror"
    );
    SOUL_CAPABILITY_MATRIX.iter().find(|s| s.id == id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonCapabilityMatrix {
    souls: Vec<JsonSoulCapability>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonSoulCapability {
    id: String,
    allowed_input_kinds: Vec<String>,
    allowed_output_kinds: Vec<String>,
    granted_tools: Vec<String>,
    artifact_write_tools: Vec<String>,
    forbidden_tools: Vec<String>,
    write_scope: String,
    source_root_write: bool,
    may_use_web_search: bool,
    may_run_commands: bool,
    deliverable_style: String,
    evidence_expectations: String,
}

pub fn assert_json_matrix_matches_runtime(json: &str) -> Result<(), String> {
    let parsed: JsonCapabilityMatrix =
        serde_json::from_str(json).map_err(|error| format!("parse capability JSON: {error}"))?;
    if parsed.souls.len() != SOUL_CAPABILITY_MATRIX.len() {
        return Err(format!(
            "soul count drift: JSON has {}, runtime has {}",
            parsed.souls.len(),
            SOUL_CAPABILITY_MATRIX.len()
        ));
    }
    for runtime in SOUL_CAPABILITY_MATRIX {
        let json_soul = parsed
            .souls
            .iter()
            .find(|soul| soul.id == runtime.id)
            .ok_or_else(|| format!("missing JSON soul {}", runtime.id))?;
        compare_list(
            runtime.id,
            "allowedInputKinds",
            &json_soul.allowed_input_kinds,
            runtime.allowed_input_kinds,
        )?;
        compare_list(
            runtime.id,
            "allowedOutputKinds",
            &json_soul.allowed_output_kinds,
            runtime.allowed_output_kinds,
        )?;
        compare_list(
            runtime.id,
            "grantedTools",
            &json_soul.granted_tools,
            runtime.granted_tools,
        )?;
        compare_list(
            runtime.id,
            "artifactWriteTools",
            &json_soul.artifact_write_tools,
            runtime.artifact_write_tools,
        )?;
        compare_list(
            runtime.id,
            "forbiddenTools",
            &json_soul.forbidden_tools,
            runtime.forbidden_tools,
        )?;
        compare_scalar(
            runtime.id,
            "writeScope",
            &json_soul.write_scope,
            runtime.write_scope,
        )?;
        compare_bool(
            runtime.id,
            "sourceRootWrite",
            json_soul.source_root_write,
            runtime.source_root_write,
        )?;
        compare_bool(
            runtime.id,
            "mayUseWebSearch",
            json_soul.may_use_web_search,
            runtime.may_use_web_search,
        )?;
        compare_bool(
            runtime.id,
            "mayRunCommands",
            json_soul.may_run_commands,
            runtime.may_run_commands,
        )?;
        compare_scalar(
            runtime.id,
            "deliverableStyle",
            &json_soul.deliverable_style,
            runtime.deliverable_style,
        )?;
        compare_scalar(
            runtime.id,
            "evidenceExpectations",
            &json_soul.evidence_expectations,
            runtime.evidence_expectations,
        )?;
    }
    Ok(())
}

fn compare_list(
    soul: &str,
    field: &str,
    json_values: &[String],
    runtime_values: &[&str],
) -> Result<(), String> {
    let runtime = runtime_values
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>();
    if json_values != runtime.as_slice() {
        return Err(format!(
            "{soul}.{field} drift: JSON {:?} != runtime {:?}",
            json_values, runtime
        ));
    }
    Ok(())
}

fn compare_scalar(
    soul: &str,
    field: &str,
    json_value: &str,
    runtime_value: &str,
) -> Result<(), String> {
    if json_value != runtime_value {
        return Err(format!(
            "{soul}.{field} drift: JSON {:?} != runtime {:?}",
            json_value, runtime_value
        ));
    }
    Ok(())
}

fn compare_bool(
    soul: &str,
    field: &str,
    json_value: bool,
    runtime_value: bool,
) -> Result<(), String> {
    if json_value != runtime_value {
        return Err(format!(
            "{soul}.{field} drift: JSON {:?} != runtime {:?}",
            json_value, runtime_value
        ));
    }
    Ok(())
}

/// All tools a soul is ever permitted to use (granted + conditional artifact-write).
/// The canonical permitted-tool set: a soul's runtime grant (base or task-scoped)
/// must never exceed this. Consumed by the run tool-scoping production
/// invariant (sub_agents.rs) and the positive prose-coverage drift test.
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

/// Can this soul write a file at all, by any route?
///
/// Write capability is declared in two different places depending on the soul:
/// CODING and WRITER carry their writers in `granted_tools`, while RESEARCH and
/// GENERALIST carry them in the conditional `artifact_write_tools`. Asking only
/// the conditional list — the obvious-looking `!artifact_write_tools.is_empty()`
/// — answers "no" for CODING, which is exactly backwards. Any caller deciding
/// whether a task's output scope should authorize a write must ask this, not
/// either list alone.
#[cfg(test)]
#[allow(dead_code)]
pub fn soul_can_write(id: &str) -> bool {
    all_permitted_tools(id)
        .iter()
        .any(|tool| matches!(*tool, "write_file" | "write_file_chunked" | "edit_file"))
}

/// WS2/9.1 consistency invariant: the soul's declared scalar capabilities must
/// agree with the canonical closed lists they summarize. These declarations are
/// design-required (9.1) AND derivable from the lists, so they are a redundant
/// cross-check: a mismatch means the matrix was authored inconsistently. Returns
/// the first inconsistency found, or `None` when the entry is internally
/// coherent. Pure; no I/O. Called as a production `debug_assert` on the WS3
/// preflight capability path so authoring drift is caught in dev builds.
#[cfg(test)]
pub fn soul_capability_consistency_error(cap: &SoulCapability) -> Option<String> {
    let contains = |list: &[&str], v: &str| list.iter().any(|x| *x == v);

    // source_root_write <=> "source_root_write" in allowed_output_kinds.
    if cap.source_root_write != contains(cap.allowed_output_kinds, "source_root_write") {
        return Some(format!(
            "{}: source_root_write={} disagrees with allowed_output_kinds {:?}",
            cap.id, cap.source_root_write, cap.allowed_output_kinds
        ));
    }
    // may_use_web_search <=> "web_search" in allowed_input_kinds.
    if cap.may_use_web_search != contains(cap.allowed_input_kinds, "web_search") {
        return Some(format!(
            "{}: may_use_web_search={} disagrees with allowed_input_kinds {:?}",
            cap.id, cap.may_use_web_search, cap.allowed_input_kinds
        ));
    }
    // may_run_commands <=> "run_command" in granted_tools.
    if cap.may_run_commands != contains(cap.granted_tools, "run_command") {
        return Some(format!(
            "{}: may_run_commands={} disagrees with granted_tools {:?}",
            cap.id, cap.may_run_commands, cap.granted_tools
        ));
    }
    // write_scope summarizes the broadest declared output mode:
    //   source_root_write present        -> "source_root"
    //   else the_cave present            -> "the_cave_only"
    //   else (none only)                 -> "none"
    let expected_write_scope = if contains(cap.allowed_output_kinds, "source_root_write") {
        "source_root"
    } else if contains(cap.allowed_output_kinds, "the_cave") {
        "the_cave_only"
    } else {
        "none"
    };
    if cap.write_scope != expected_write_scope {
        return Some(format!(
            "{}: write_scope={:?} disagrees with allowed_output_kinds {:?} (expected {:?})",
            cap.id, cap.write_scope, cap.allowed_output_kinds, expected_write_scope
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // Required test 3: every soul in the shipped matrix is internally consistent -
    // its declared scalar capabilities agree with the canonical closed lists. This
    // is the same invariant the WS3 preflight debug_assert enforces in production.
    #[test]
    fn matrix_scalar_declarations_are_consistent() {
        for cap in SOUL_CAPABILITY_MATRIX {
            assert_eq!(
                soul_capability_consistency_error(cap),
                None,
                "soul {} has inconsistent capability declarations",
                cap.id
            );
        }
    }

    // Guard the invariant itself: a deliberately inconsistent entry is detected.
    #[test]
    fn inconsistent_entry_is_detected() {
        let bad = SoulCapability {
            id: "BAD",
            allowed_input_kinds: &["file_read"],
            allowed_output_kinds: &["the_cave"],
            granted_tools: &["read_file"],
            artifact_write_tools: &[],
            forbidden_tools: &[],
            // Claims source write while allowed_output_kinds lacks source_root_write.
            write_scope: "source_root",
            source_root_write: true,
            may_use_web_search: false,
            may_run_commands: false,
            deliverable_style: "x",
            evidence_expectations: "y",
        };
        assert!(soul_capability_consistency_error(&bad).is_some());
    }

    #[test]
    fn bundled_json_matrix_matches_runtime_matrix() {
        assert_json_matrix_matches_runtime(BUNDLED_SOUL_CAPABILITY_JSON)
            .expect("canonical JSON and Rust-facing matrix must not drift");
    }

    #[test]
    fn coding_has_read_only_git_tools() {
        let coding = soul_capability("CODING").expect("CODING capability");
        for tool in ["git_status", "git_diff", "git_branches"] {
            assert!(coding.granted_tools.contains(&tool));
        }
    }

    /// A soul that can start a command can finish it.
    ///
    /// `run_command` takes `disposition=background` for work that may not exit
    /// on its own. CODING and GENERALIST had it and none of the follow-through
    /// tools, so a run could launch a server and then neither read its output,
    /// nor learn whether it came up, nor stop it — and `run_command`'s own
    /// description named those tools, so the model was told to call things its
    /// scope refused.
    ///
    /// This is the soul-side half of
    /// `a_default_tool_description_never_names_an_unreachable_tool`, which
    /// pins the same property for the main agent's set.
    #[test]
    fn a_soul_that_can_run_commands_can_poll_stop_and_verify_them() {
        const FOLLOW_THROUGH: &[&str] = &[
            "read_command_job",
            "read_command_output",
            "wait_command_job",
            "stop_command_job",
            "run_process_check",
            "http_request",
        ];
        let mut broken: Vec<String> = Vec::new();
        for cap in SOUL_CAPABILITY_MATRIX {
            if !cap.granted_tools.contains(&"run_command") {
                continue;
            }
            let missing: Vec<&str> = FOLLOW_THROUGH
                .iter()
                .copied()
                .filter(|tool| !cap.granted_tools.contains(tool))
                .collect();
            if !missing.is_empty() {
                broken.push(format!("{} lacks {missing:?}", cap.id));
            }
        }
        assert!(
            broken.is_empty(),
            "a soul can start background commands it cannot finish: {broken:?}",
        );
    }


    #[test]
    fn cave_only_writers_are_artifact_authority_not_source_write() {
        let tools = vec![
            "read_file".to_string(),
            "write_file".to_string(),
            "edit_file".to_string(),
        ];
        let authority = derive_semantic_authority("WRITER", &tools).unwrap();
        assert!(authority.contains(SemanticAuthority::ProjectRead));
        assert!(authority.contains(SemanticAuthority::ArtifactWriteCave));
        assert!(!authority.contains(SemanticAuthority::SourceWrite));
        assert!(!authority.may_mutate_project_or_execute());
    }

    #[test]
    fn coding_inspect_read_and_search_authority_never_mutates_or_executes() {
        let tools = vec![
            "read_file".to_string(),
            "read_file_range".to_string(),
            "search_files".to_string(),
            "list_directory".to_string(),
            "git_status".to_string(),
            "git_diff".to_string(),
        ];
        let authority = derive_semantic_authority("CODING", &tools).unwrap();
        assert!(authority.contains(SemanticAuthority::ProjectRead));
        assert!(authority.contains(SemanticAuthority::ProjectSearch));
        assert!(!authority.may_mutate_project_or_execute());
    }

    #[test]
    fn inspect_profile_exposes_semantic_reads_but_not_rename_or_shell() {
        let ceiling = all_permitted_tools("GENERALIST")
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let inspected = attenuate_tools_for_profile(
            "GENERALIST",
            &ceiling,
            DelegationProfile::Inspect,
        )
        .unwrap();
        for tool in ["get_symbols_overview", "find_symbol", "find_references"] {
            assert!(inspected.iter().any(|allowed| allowed == tool), "missing {tool}");
        }
        assert!(!inspected.iter().any(|tool| tool == "rename_symbol"));
        assert!(!inspected.iter().any(|tool| tool == "run_command"));
    }

    #[test]
    fn command_and_validation_authority_is_mutation_or_execution_authority() {
        let command = derive_semantic_authority("CODING", &["run_command".to_string()]).unwrap();
        assert!(command.contains(SemanticAuthority::CommandExecute));
        assert!(command.may_mutate_project_or_execute());

        let validation =
            derive_semantic_authority("CODING", &["validate_project".to_string()]).unwrap();
        assert!(validation.contains(SemanticAuthority::ValidationExecute));
        assert!(validation.may_mutate_project_or_execute());
    }

    #[test]
    fn unknown_retained_tool_effect_fails_closed() {
        let error = derive_semantic_authority(
            "CODING",
            &["future_project_mutator".to_string()],
        )
        .unwrap_err();
        assert!(matches!(
            error,
            SemanticAuthorityError::ToolOutsideCapabilityCeiling { tool, .. }
                | SemanticAuthorityError::UnknownToolEffect { tool, .. }
                if tool == "future_project_mutator"
        ));
    }

    #[test]
    fn every_canonical_tool_has_an_audited_semantic_effect() {
        for cap in SOUL_CAPABILITY_MATRIX {
            let tools: Vec<String> = all_permitted_tools(cap.id)
                .into_iter()
                .map(str::to_string)
                .collect();
            derive_semantic_authority(cap.id, &tools)
                .unwrap_or_else(|error| panic!("{} has unaudited authority: {error:?}", cap.id));
        }
    }
}
