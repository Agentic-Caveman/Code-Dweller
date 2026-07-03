// ---------------------------------------------------------------------------
// Soul capability matrix - canonical source of truth (WS2).
//
// This module is the single owner of per-soul capability declarations.
// All downstream consumers are DERIVED from or DRIFT-TESTED against this:
//   - soul markdown/prose    (soul_defaults.rs constants)
//   - scoped_tools_for_soul  (sub_agents.rs)
//   - plan preflight         (agentic_plan.rs)
//   - output write scoping   (sub_agents.rs / path_resolution.rs)
//
// WS2/WS4 INVARIANT: `granted_tools` is what scoped_tools_for_soul returns
// as the base grant. `artifact_write_tools` declares tools the soul MAY receive
// from scoped_tools_for_task when the resolved output scope authorizes artifact
// writes. Do NOT move conditional artifact-write tools into the base grant.
// ---------------------------------------------------------------------------

use serde::Deserialize;

pub const BUNDLED_SOUL_CAPABILITY_JSON: &str =
    include_str!("../config/souls/capability_matrix.json");

const BROWSER_AND_DEBUG_TOOLS: &[&str] = &[
    "browser_navigate",
    "browser_scrape",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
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
    "duckduckgo_search",
    "browser_navigate",
    "browser_scrape",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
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
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
            "watch_file",
            "watch_directory",
            "search_large_file",
            "read_large_file_range",
            "git_status",
            "git_diff",
            "git_branches",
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
        ],
        allowed_output_kinds: &["the_cave", "none"],
        granted_tools: &[
            "read_file",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "write_file",
            "write_file_chunked",
            "search_large_file",
            "read_large_file_range",
        ],
        artifact_write_tools: &[],
        forbidden_tools: &[
            "edit_file",
            "run_command",
            "tavily_search",
            "brave_search",
            "duckduckgo_search",
            "browser_navigate",
            "browser_scrape",
            "browser_search",
            "browser_screenshot",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
            "browser_wait_for",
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
        ],
        allowed_output_kinds: &["the_cave", "none"],
        granted_tools: &[
            "read_file",
            "read_json",
            "search_files",
            "list_directory",
            "read_large_file_range",
            "search_large_file",
            "read_file_range",
            "read_around_match",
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
        ],
        allowed_output_kinds: &["the_cave", "source_root_write", "none"],
        granted_tools: &[
            "read_file",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
            "search_large_file",
            "read_large_file_range",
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
    // REVIEWER is not a worker soul (not in worker_soul_allowlist) but is represented
    // here so the matrix is complete and drift tests can cover its runtime grant.
    SoulCapability {
        id: "REVIEWER",
        allowed_input_kinds: &[
            "file_read",
            "codebase_search",
            "dependency",
            "external_read",
        ],
        allowed_output_kinds: &["none"],
        granted_tools: &[
            "read_file",
            "read_file_range",
            "read_around_match",
            "read_json",
            "search_files",
            "list_directory",
            "search_large_file",
            "read_large_file_range",
            "git_status",
            "git_diff",
            "git_branches",
        ],
        artifact_write_tools: &[],
        forbidden_tools: &[
            "write_file",
            "write_file_chunked",
            "edit_file",
            "run_command",
            "tavily_search",
            "brave_search",
            "duckduckgo_search",
            "browser_navigate",
            "browser_scrape",
            "browser_search",
            "browser_screenshot",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
            "browser_wait_for",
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
        deliverable_style: "review_verdict",
        evidence_expectations: "per-criterion pass/fail with artifact reference",
    },
    SoulCapability {
        id: "BROWSER",
        allowed_input_kinds: &["file_read", "dependency", "external_read"],
        allowed_output_kinds: &["none"],
        granted_tools: &[
            "browser_navigate",
            "browser_scrape",
            "browser_search",
            "browser_screenshot",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
            "browser_wait_for",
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
/// must never exceed this. Consumed by the `scoped_tools_for_task` production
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

/// WS2/9.1 consistency invariant: the soul's declared scalar capabilities must
/// agree with the canonical closed lists they summarize. These declarations are
/// design-required (9.1) AND derivable from the lists, so they are a redundant
/// cross-check: a mismatch means the matrix was authored inconsistently. Returns
/// the first inconsistency found, or `None` when the entry is internally
/// coherent. Pure; no I/O. Called as a production `debug_assert` on the WS3
/// preflight capability path so authoring drift is caught in dev builds.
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
    fn coding_and_reviewer_have_read_only_git_tools() {
        let coding = soul_capability("CODING").expect("CODING capability");
        for tool in ["git_status", "git_diff", "git_branches"] {
            assert!(coding.granted_tools.contains(&tool));
        }

        let reviewer = soul_capability("REVIEWER").expect("REVIEWER capability");
        for tool in ["git_status", "git_diff", "git_branches"] {
            assert!(reviewer.granted_tools.contains(&tool));
        }
    }

    #[test]
    fn intentional_json_matrix_mismatch_fails_drift_detection() {
        let mismatched = BUNDLED_SOUL_CAPABILITY_JSON
            .replace("\"mayRunCommands\": true", "\"mayRunCommands\": false");
        let error = assert_json_matrix_matches_runtime(&mismatched)
            .expect_err("intentional mismatch must fail the hard drift test");
        assert!(error.contains("mayRunCommands"), "{error}");
    }
}
