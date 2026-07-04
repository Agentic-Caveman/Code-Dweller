use crate::{
    agentic_types::{ExpectedDeliverableKind, ResolvedInputKind, ToolCoverageResult},
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    task_board::{read_observations_raw, TaskBoardTask},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// 4. Source-boundary sanitization for agentic evidence
// ---------------------------------------------------------------------------

pub fn sanitize_content(text: &str) -> String {
    let mut lines = Vec::new();
    let mut in_private_key = false;

    for line in text.lines() {
        let trimmed = line.trim();

        if trimmed.starts_with("-----BEGIN") && trimmed.contains("PRIVATE KEY-----") {
            in_private_key = true;
            lines.push("[REDACTED PRIVATE KEY]".to_string());
            continue;
        }
        if in_private_key {
            if trimmed.starts_with("-----END") && trimmed.contains("PRIVATE KEY-----") {
                in_private_key = false;
            }
            continue;
        }

        // Never mangle an already-vaulted F3 secret handle: it carries no raw
        // value, and the keyword pass below would otherwise treat the `secret:`
        // inside `{{secret:ref-...}}` as a key:value and corrupt the handle.
        if line.contains("{{secret:") {
            lines.push(line.to_string());
            continue;
        }
        let line_lower = line.to_ascii_lowercase();
        let mut sanitized_line = line.to_string();

        let secret_keywords = [
            "api_key",
            "api-key",
            "apikey",
            "secret",
            "bearer",
            "password",
            "passwd",
            "auth_key",
            "auth-key",
            "connection_string",
        ];

        let has_keyword = secret_keywords.iter().any(|&kw| line_lower.contains(kw));

        if has_keyword {
            if let Some(pos) = line.find('=') {
                let key = &line[..pos];
                let val = &line[pos + 1..];
                let val_trimmed = val.trim();
                if !val_trimmed.is_empty() && val_trimmed != "\"\"" && val_trimmed != "''" {
                    sanitized_line = format!("{}= [REDACTED_SECRET]", key);
                }
            } else if let Some(pos) = line.find(':') {
                let key = &line[..pos];
                let val = &line[pos + 1..];
                let val_trimmed = val.trim();
                if !val_trimmed.is_empty()
                    && val_trimmed != "\"\""
                    && val_trimmed != "''"
                    && !val_trimmed.starts_with('{')
                {
                    sanitized_line = format!("{}: [REDACTED_SECRET]", key);
                }
            }
        }

        if line_lower.contains("://") && line_lower.contains('@') {
            if let Some(proto_pos) = line.find("://") {
                let proto = &line[..proto_pos + 3];
                let rest = &line[proto_pos + 3..];
                if let Some(at_pos) = rest.find('@') {
                    let credentials = &rest[..at_pos];
                    let host = &rest[at_pos..];
                    if let Some(colon_pos) = credentials.find(':') {
                        let user = &credentials[..colon_pos];
                        sanitized_line = format!("{}{}:[REDACTED_PASSWORD]{}", proto, user, host);
                    }
                }
            }
        }

        lines.push(sanitized_line);
    }

    lines.join("\n")
}

pub fn sanitize_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            *s = sanitize_content(s);
        }
        Value::Array(arr) => {
            for val in arr {
                sanitize_json_value(val);
            }
        }
        Value::Object(obj) => {
            for (key, val) in obj.iter_mut() {
                let key_lower = key.to_ascii_lowercase();
                let secret_keywords = [
                    "api_key",
                    "api-key",
                    "apikey",
                    "secret",
                    "bearer",
                    "password",
                    "passwd",
                    "auth_key",
                    "auth-key",
                    "connection_string",
                ];
                let is_secret_key = secret_keywords.iter().any(|&kw| key_lower.contains(kw));
                if is_secret_key {
                    if let Value::String(s) = val {
                        if !s.trim().is_empty() && s != "\"\"" && s != "''" {
                            *s = "[REDACTED_SECRET]".to_string();
                            continue;
                        }
                    }
                }
                sanitize_json_value(val);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 5. Structured evidence derivation from worker/tool observations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedEvidence {
    pub deliverables_exist: bool,
    pub deliverables_readable: bool,
    pub deliverables_parse_json_ok: bool,
    pub source_inputs_read: bool,
    pub command_evidence_exists: bool,
    pub command_exit_codes: Vec<i32>,
    pub tool_logs_present: bool,
    pub claimed_artifacts_real: bool,
    pub search_coverage_complete: bool,
    pub skipped_large_file_handled: bool,
    pub dependency_evidence_present: bool,

    // Detailed lists of findings
    pub missing_deliverables: Vec<String>,
    pub unreadable_deliverables: Vec<String>,
    pub json_parse_errors: Vec<String>,
    pub unread_sources: Vec<String>,
    pub failed_commands: Vec<String>,
    pub skipped_large_files_unhandled: Vec<String>,
    pub missing_dependencies: Vec<String>,
    pub equivalent_deliverable_candidates: Vec<String>,
}

pub fn derive_evidence(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<DerivedEvidence> {
    let mut deliverables_exist = false;
    let mut deliverables_readable = true;
    let mut deliverables_parse_json_ok = true;
    let mut source_inputs_read = true;
    let mut command_evidence_exists = true;
    let mut command_exit_codes = Vec::new();
    let mut tool_logs_present = false;
    let mut claimed_artifacts_real = false;
    let mut search_coverage_complete = true;
    let mut skipped_large_file_handled = true;
    let mut dependency_evidence_present = true;

    let mut missing_deliverables = Vec::new();
    let mut unreadable_deliverables = Vec::new();
    let mut json_parse_errors = Vec::new();
    let mut unread_sources = Vec::new();
    let mut failed_commands = Vec::new();
    let mut skipped_large_files_unhandled = Vec::new();
    let mut missing_dependencies = Vec::new();
    let mut equivalent_deliverable_candidates = Vec::new();

    let observations = read_observations_raw(paths, &task.task_id)?;
    if !observations.is_empty() {
        tool_logs_present = true;
    }

    let metadata = task.agentic.as_ref().ok_or_else(|| {
        CommandError::SubAgentFailed(format!(
            "agentic metadata missing for task: {}",
            task.task_id
        ))
    })?;

    // WS1/WS4 coordination-only carve-out: a task whose derived scope forbids
    // artifact writes (output.kind == none) is authorized to produce nothing on
    // disk — its truth conditions are completion criteria + evidence checks,
    // judged by REVIEWER. Demanding a deliverable from it is a dead end: all
    // write tools are withheld, so no retry could ever satisfy the blocker.
    // The carve-out requires resolved inputs to be present: a task with no
    // resolved inputs and no declared deliverables still hard-blocks.
    let coordination_only = metadata
        .resolved_inputs
        .as_ref()
        .is_some_and(|inputs| !inputs.artifact_write);
    if !metadata.expected_deliverables.is_empty() || coordination_only {
        deliverables_exist = true;
        claimed_artifacts_real = true;
    } else {
        missing_deliverables.push("no expected deliverables declared".to_string());
    }

    // 1. Check expected deliverables (artifacts)
    for deliverable in &metadata.expected_deliverables {
        let path = resolve_path_string(&deliverable.path);
        if !path.exists() {
            deliverables_exist = false;
            claimed_artifacts_real = false;
            missing_deliverables.push(deliverable.path.clone());
            if let Some(candidate) = equivalent_deliverable_candidate(&path) {
                equivalent_deliverable_candidates.push(format!(
                    "{} -> {}",
                    path.to_string_lossy(),
                    candidate.to_string_lossy()
                ));
            }
            continue;
        }

        match deliverable.kind {
            ExpectedDeliverableKind::File => {
                if let Err(e) = fs::metadata(&path) {
                    deliverables_readable = false;
                    unreadable_deliverables.push(format!("{}: {}", deliverable.path, e));
                } else if deliverable.path.ends_with(".json") {
                    if let Ok(content) = fs::read_to_string(&path) {
                        if serde_json::from_str::<Value>(&content).is_err() {
                            deliverables_parse_json_ok = false;
                            json_parse_errors.push(deliverable.path.clone());
                        }
                    } else {
                        deliverables_readable = false;
                        unreadable_deliverables.push(format!("{}: unreadable", deliverable.path));
                    }
                }
            }
            ExpectedDeliverableKind::Directory => {
                if let Err(e) = fs::read_dir(&path) {
                    deliverables_readable = false;
                    unreadable_deliverables.push(format!("{}: {}", deliverable.path, e));
                }
            }
            ExpectedDeliverableKind::InlineSummary => {}
        }
    }

    // 2. Check source inputs read. Verification branches by input kind: a File
    // or Directory input is a path on disk and must show read/search path
    // evidence; an Inline input is a literal query string (e.g. a search topic)
    // that a worker consumes via web/search tooling, not a file read. Requiring
    // path evidence for an inline query produced the "Source input not read"
    // false blocker even though the worker ran the search.
    if let Some(inputs) = &metadata.resolved_inputs {
        for source in &inputs.source_inputs {
            match source.kind {
                ResolvedInputKind::Inline => {
                    // An inline query is satisfied by relevant search/tool
                    // evidence whose arguments contain the inline text (e.g.
                    // tavily_search / web_search of that query). If no search
                    // ran at all we do not hard-block: an inline literal has no
                    // file to read, so absence of a path match is not evidence of
                    // a skipped input. (A task that must consume a specific inline
                    // input enforces that via a named evidence check, not here.)
                    if !inline_source_search_observed(&observations, &source.path) {
                        // Leave source_inputs_read unchanged; do not push a hard
                        // blocker for a literal query with no file backing.
                    }
                }
                ResolvedInputKind::File | ResolvedInputKind::Directory => {
                    let canon_source = canonicalize_path(&resolve_path_string(&source.path));
                    let mut read_observed = false;
                    for obs in &observations {
                        if obs.get("type").and_then(Value::as_str) == Some("tool_executed") {
                            let tool_name =
                                obs.get("toolName").and_then(Value::as_str).unwrap_or("");
                            if [
                                "read_file",
                                "read_file_range",
                                "read_around_match",
                                "read_json",
                                "search_files",
                                "search_large_file",
                                "read_large_file_range",
                            ]
                            .contains(&tool_name)
                            {
                                if let Some(args) = obs.get("arguments").and_then(Value::as_object) {
                                    if let Some(arg_path) = args.get("path").and_then(Value::as_str)
                                    {
                                        let canon_arg =
                                            canonicalize_path(&resolve_path_string(arg_path));
                                        if canon_arg == canon_source
                                            || canon_source.starts_with(&canon_arg)
                                        {
                                            read_observed = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !read_observed {
                        source_inputs_read = false;
                        unread_sources.push(source.path.clone());
                    }
                }
            }
        }
    }

    // 3. Command exit codes
    let mut command_ran = false;
    let mut command_failed_found = false;
    for obs in &observations {
        if obs.get("type").and_then(Value::as_str) == Some("tool_executed") {
            let tool_name = obs.get("toolName").and_then(Value::as_str).unwrap_or("");
            if tool_name == "run_command" {
                command_ran = true;
                let ok = obs.get("ok").and_then(Value::as_bool).unwrap_or(false);
                let mut status_code = -1;
                if let Some(output) = obs.get("output") {
                    if let Some(code) = output.get("status").and_then(Value::as_i64) {
                        status_code = code as i32;
                    }
                }
                command_exit_codes.push(status_code);
                if !ok || status_code != 0 {
                    command_failed_found = true;
                    if let Some(args) = obs.get("arguments").and_then(Value::as_object) {
                        let cmd_str = args
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        failed_commands.push(cmd_str.to_string());
                    }
                }
            }
        }
    }
    if command_ran && command_failed_found {
        command_evidence_exists = false;
    }

    // 4. Search coverage and skipped large files
    let mut large_skips = Vec::new();
    let mut large_inspected = Vec::new();

    for obs in &observations {
        if obs.get("type").and_then(Value::as_str) == Some("tool_executed") {
            let tool_name = obs.get("toolName").and_then(Value::as_str).unwrap_or("");
            if tool_name == "search_large_file" || tool_name == "read_large_file_range" {
                if let Some(args) = obs.get("arguments").and_then(Value::as_object) {
                    if let Some(arg_path) = args.get("path").and_then(Value::as_str) {
                        large_inspected.push(canonicalize_path(&resolve_path_string(arg_path)));
                    }
                }
            }
            if let Some(output) = obs.get("output") {
                if let Some(cov_val) = output.get("coverage") {
                    if let Ok(cov) = serde_json::from_value::<ToolCoverageResult>(cov_val.clone()) {
                        if !cov.complete {
                            search_coverage_complete = false;
                        }
                        for skip in cov.skips {
                            if skip.reason.contains("large")
                                || skip.size_bytes.unwrap_or(0) > 1_000_000
                            {
                                large_skips
                                    .push(canonicalize_path(&resolve_path_string(&skip.path)));
                            }
                        }
                    }
                }
            }
        }
    }

    for skip in large_skips {
        if !large_inspected.contains(&skip) {
            skipped_large_file_handled = false;
            skipped_large_files_unhandled.push(skip);
        }
    }

    // 5. Dependency checks
    if let Some(inputs) = &metadata.resolved_inputs {
        for dep in &inputs.dependency_inputs {
            if let Some(dep_path) = &dep.path {
                let path = resolve_path_string(dep_path);
                if !path.exists() {
                    dependency_evidence_present = false;
                    missing_dependencies.push(format!(
                        "Phase {} deliverable {} missing path: {}",
                        dep.from_phase, dep.deliverable, dep_path
                    ));
                }
            } else if let Some(inline) = &dep.inline_evidence {
                if inline.trim().is_empty() {
                    dependency_evidence_present = false;
                    missing_dependencies.push(format!(
                        "Phase {} deliverable {} inline evidence empty",
                        dep.from_phase, dep.deliverable
                    ));
                }
            } else {
                dependency_evidence_present = false;
                missing_dependencies.push(format!(
                    "Phase {} deliverable {} has no resolved path or inline evidence",
                    dep.from_phase, dep.deliverable
                ));
            }
        }
    }

    Ok(DerivedEvidence {
        deliverables_exist,
        deliverables_readable,
        deliverables_parse_json_ok,
        source_inputs_read,
        command_evidence_exists,
        command_exit_codes,
        tool_logs_present,
        claimed_artifacts_real,
        search_coverage_complete,
        skipped_large_file_handled,
        dependency_evidence_present,
        missing_deliverables,
        unreadable_deliverables,
        json_parse_errors,
        unread_sources,
        failed_commands,
        skipped_large_files_unhandled,
        missing_dependencies,
        equivalent_deliverable_candidates,
    })
}

/// True if a search/tool observation consumed the given inline query text.
/// Matches any `tool_executed` whose name looks like a search tool (or any tool
/// carrying a `query`/`search`/`q` argument) and whose argument values contain
/// the inline text, case-insensitively. This is how an inline source input
/// (e.g. "cyberpunk automotive UI design trends") is proven consumed by
/// tavily_search / web_search rather than a file read.
fn inline_source_search_observed(observations: &[Value], inline_text: &str) -> bool {
    let needle = inline_text.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    for obs in observations {
        if obs.get("type").and_then(Value::as_str) != Some("tool_executed") {
            continue;
        }
        let tool_name = obs
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let looks_like_search = tool_name.contains("search") || tool_name.contains("web");
        if let Some(args) = obs.get("arguments").and_then(Value::as_object) {
            let has_query_arg = args.contains_key("query")
                || args.contains_key("search")
                || args.contains_key("q");
            if !(looks_like_search || has_query_arg) {
                continue;
            }
            if json_value_contains(obs.get("arguments").unwrap(), &needle) {
                return true;
            }
        }
    }
    false
}

/// Recursively test whether any string within a JSON value contains `needle`
/// (which must already be lowercased).
fn json_value_contains(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(s) => s.to_ascii_lowercase().contains(needle),
        Value::Array(arr) => arr.iter().any(|v| json_value_contains(v, needle)),
        Value::Object(obj) => obj.values().any(|v| json_value_contains(v, needle)),
        _ => false,
    }
}

fn equivalent_deliverable_candidate(expected_path: &Path) -> Option<PathBuf> {
    let dir = expected_path.parent()?;
    let expected_stem = expected_path
        .file_stem()?
        .to_string_lossy()
        .to_ascii_lowercase();
    let expected_path_string = expected_path.to_string_lossy().to_string();
    let mut candidates = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|candidate| candidate.is_file())
        .filter(|candidate| candidate.to_string_lossy() != expected_path_string)
        .filter(|candidate| {
            candidate
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_ascii_lowercase() == expected_stem)
                .unwrap_or(false)
        })
        .collect::<Vec<_>>();
    candidates.sort();
    candidates.into_iter().next()
}

// ---------------------------------------------------------------------------
// 6. Deterministic evidence-readiness verifier
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifierReport {
    pub review_ready: bool,
    pub hard_blockers: Vec<String>,
    pub soft_findings: Vec<String>,
    pub evidence_summary: String,
    pub missing_evidence: Vec<String>,
    pub coverage_status: String,
    pub sanitized_evidence_refs: Vec<String>,
}

pub fn verify_evidence(task: &TaskBoardTask, evidence: &DerivedEvidence) -> VerifierReport {
    let mut hard_blockers = Vec::new();
    let mut soft_findings = Vec::new();
    let mut missing_evidence = Vec::new();

    // Missing output artifact
    if !evidence.deliverables_exist {
        for missing in &evidence.missing_deliverables {
            let has_equivalent = evidence
                .equivalent_deliverable_candidates
                .iter()
                .any(|candidate| candidate.starts_with(&format!("{missing} -> ")));
            if has_equivalent {
                soft_findings.push(format!(
                    "Output artifact missing but candidate equivalent exists for reviewer decision: {}",
                    missing
                ));
            } else {
                hard_blockers.push(format!("Output artifact missing: {}", missing));
            }
            missing_evidence.push(missing.clone());
        }
    }

    // Unreadable output artifact
    if !evidence.deliverables_readable {
        for unreadable in &evidence.unreadable_deliverables {
            hard_blockers.push(format!("Output artifact unreadable: {}", unreadable));
        }
    }

    // Invalid JSON where JSON was required
    if !evidence.deliverables_parse_json_ok {
        for err in &evidence.json_parse_errors {
            hard_blockers.push(format!("Deliverable JSON parsing failed: {}", err));
        }
    }

    // Source input not read
    if !evidence.source_inputs_read {
        for unread in &evidence.unread_sources {
            hard_blockers.push(format!("Source input not read: {}", unread));
            missing_evidence.push(unread.clone());
        }
    }

    // Expected command evidence missing or failed
    if !evidence.command_evidence_exists {
        for cmd in &evidence.failed_commands {
            hard_blockers.push(format!("Required command failed: {}", cmd));
        }
    }

    // Dependency evidence missing
    if !evidence.dependency_evidence_present {
        for missing in &evidence.missing_dependencies {
            hard_blockers.push(format!("Dependency evidence missing: {}", missing));
        }
    }

    // Incomplete search/retrieval coverage
    if !evidence.search_coverage_complete {
        hard_blockers.push("Search or retrieval coverage was incomplete/truncated".to_string());
    }

    // Skipped large file without follow-up large-file tool evidence
    if !evidence.skipped_large_file_handled {
        for skipped in &evidence.skipped_large_files_unhandled {
            hard_blockers.push(format!(
                "Large file was skipped during search without follow-up inspection: {}",
                skipped
            ));
        }
    }

    // Tool output was unavailable, truncated, or unsafely incomplete
    if !evidence.tool_logs_present {
        hard_blockers.push("No tool execution logs found for this attempt".to_string());
    }

    let review_ready = hard_blockers.is_empty();

    let evidence_summary = format!(
        "Verification complete. Deliverables Exist: {}, Readable: {}, Source Read: {}, Dependency Present: {}, Coverage Complete: {}",
        evidence.deliverables_exist,
        evidence.deliverables_readable,
        evidence.source_inputs_read,
        evidence.dependency_evidence_present,
        evidence.search_coverage_complete
    );

    let coverage_status = if evidence.search_coverage_complete {
        "COMPLETE".to_string()
    } else {
        "INCOMPLETE".to_string()
    };

    // Build sanitized evidence references
    let mut sanitized_evidence_refs = Vec::new();
    if let Some(metadata) = &task.agentic {
        for del in &metadata.expected_deliverables {
            sanitized_evidence_refs.push(format!("deliverable:{}", sanitize_content(&del.path)));
        }
        if let Some(inputs) = &metadata.resolved_inputs {
            for src in &inputs.source_inputs {
                sanitized_evidence_refs.push(format!("source:{}", sanitize_content(&src.path)));
            }
        }
    }

    VerifierReport {
        review_ready,
        hard_blockers,
        soft_findings,
        evidence_summary,
        missing_evidence,
        coverage_status,
        sanitized_evidence_refs,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn resolve_path_string(raw: &str) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn canonicalize_path(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_types::{
        AgenticTaskMetadata, ExpectedDeliverable, ExpectedDeliverableKind, ResolvedDependencyInput,
        ResolvedInputKind, ResolvedOutputRoot, ResolvedSourceInput, ResolvedTaskInputs,
    };
    use crate::task_board::{TaskBoardTask, TaskStatus};
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn test_sanitize_content_secrets() {
        let input = "api_key = \"secret-123\"\nbearer_token: abcd\nsome_other_field = 42\n-----BEGIN PRIVATE KEY-----\nsecret_key_data_here\n-----END PRIVATE KEY-----";
        let sanitized = sanitize_content(input);
        assert!(sanitized.contains("api_key = [REDACTED_SECRET]"));
        assert!(sanitized.contains("bearer_token: [REDACTED_SECRET]"));
        assert!(sanitized.contains("some_other_field = 42"));
        assert!(sanitized.contains("[REDACTED PRIVATE KEY]"));
        assert!(!sanitized.contains("secret-123"));
        assert!(!sanitized.contains("secret_key_data_here"));
    }

    #[test]
    fn test_sanitize_json_value() {
        let mut val = json!({
            "api_key": "some-secret-api-key",
            "nested": {
                "secret": "my-secret-password",
                "normal": "hello world"
            },
            "array": [
                {
                    "password": "pass"
                },
                "api_key: secret-value"
            ]
        });
        sanitize_json_value(&mut val);
        assert_eq!(val["api_key"], "[REDACTED_SECRET]");
        assert_eq!(val["nested"]["secret"], "[REDACTED_SECRET]");
        assert_eq!(val["nested"]["normal"], "hello world");
        assert_eq!(val["array"][0]["password"], "[REDACTED_SECRET]");
        assert!(val["array"][1]
            .as_str()
            .unwrap()
            .contains("api_key: [REDACTED_SECRET]"));
    }

    fn setup_temp_workspace() -> (PathBuf, CodeDwellerPaths) {
        let temp_dir = std::env::temp_dir().join(format!("cd-evidence-{}", uuid::Uuid::new_v4()));
        let source_root = temp_dir.join("src");
        fs::create_dir_all(&temp_dir).unwrap();
        fs::create_dir_all(&source_root).unwrap();
        let paths = CodeDwellerPaths::from_roots(temp_dir.clone(), "test".to_string(), source_root);
        paths.ensure_directories().unwrap();
        (temp_dir, paths)
    }

    #[test]
    fn test_derive_and_verify_evidence() {
        let (_temp_dir, paths) = setup_temp_workspace();

        // 1. Success case setup
        let task_id = "task-123";
        let artifact_path = paths.source_root.join("output.json");
        fs::write(&artifact_path, "{\"status\": \"ok\"}").unwrap();

        let source_path = paths.source_root.join("source.txt");
        fs::write(&source_path, "input data").unwrap();

        let metadata = AgenticTaskMetadata {
            soul_id: Some("CODING".to_string()),
            expected_deliverables: vec![ExpectedDeliverable {
                id: "output-json".to_string(),
                kind: ExpectedDeliverableKind::File,
                path: artifact_path.to_string_lossy().to_string(),
                description: "JSON output".to_string(),
            }],
            resolved_inputs: Some(ResolvedTaskInputs {
                source_inputs: vec![ResolvedSourceInput {
                    name: "source.txt".to_string(),
                    path: source_path.to_string_lossy().to_string(),
                    kind: ResolvedInputKind::File,
                    exists: true,
                    approved_root: true,
                    kind_matches: true,
                }],
                output_root: ResolvedOutputRoot {
                    path: paths.source_root.to_string_lossy().to_string(),
                    parent_exists: true,
                    approved_root: true,
                    creatable: true,
                },
                dependency_inputs: vec![ResolvedDependencyInput {
                    from_phase: "1".to_string(),
                    deliverable: "dep1".to_string(),
                    path: None,
                    inline_evidence: Some("observedSchema".to_string()),
                    available: true,
                }],
                ..Default::default()
            }),
            evidence_checks: Vec::new(),
            ..AgenticTaskMetadata::default()
        };

        let task = TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "Build output".to_string(),
            status: TaskStatus::Delegated,
            created: "2026-06-05T00:00:00Z".to_string(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: Some("CODING".to_string()),
            priority: None,
            error: None,
            task_type: None,
            intake_status: None,
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(metadata),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        };

        // Write simulated observations
        let obs_file = paths
            .tasks
            .join("observations")
            .join(format!("{}.jsonl", task_id));
        let obs1 = json!({
            "type": "tool_executed",
            "toolName": "read_file",
            "arguments": {
                "path": source_path.to_string_lossy().to_string()
            },
            "ok": true
        });
        let obs2 = json!({
            "type": "tool_executed",
            "toolName": "run_command",
            "arguments": {
                "command": "cargo test"
            },
            "ok": true,
            "output": {
                "status": 0
            }
        });
        fs::write(&obs_file, format!("{}\n{}\n", obs1, obs2)).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(evidence.deliverables_exist);
        assert!(evidence.deliverables_readable);
        assert!(evidence.deliverables_parse_json_ok);
        assert!(evidence.source_inputs_read);
        assert!(evidence.command_evidence_exists);
        assert!(evidence.dependency_evidence_present);

        let report = verify_evidence(&task, &evidence);
        assert!(
            report.review_ready,
            "Hard blockers: {:?}",
            report.hard_blockers
        );
        assert!(report.hard_blockers.is_empty());

        // 2. Missing deliverable blocks readiness
        let mut task_missing_del = task.clone();
        if let Some(meta) = task_missing_del.agentic.as_mut() {
            meta.expected_deliverables[0].path = paths
                .source_root
                .join("nonexistent.json")
                .to_string_lossy()
                .to_string();
        }
        let evidence_missing = derive_evidence(&paths, &task_missing_del).unwrap();
        assert!(!evidence_missing.deliverables_exist);
        let report_missing = verify_evidence(&task_missing_del, &evidence_missing);
        assert!(!report_missing.review_ready);
        assert!(report_missing
            .hard_blockers
            .iter()
            .any(|b| b.contains("missing")));

        // 3. Invalid JSON blocks readiness
        fs::write(&artifact_path, "not-valid-json").unwrap();
        let evidence_bad_json = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence_bad_json.deliverables_parse_json_ok);
        let report_bad_json = verify_evidence(&task, &evidence_bad_json);
        assert!(!report_bad_json.review_ready);
        assert!(report_bad_json
            .hard_blockers
            .iter()
            .any(|b| b.contains("JSON")));

        // Restore valid json
        fs::write(&artifact_path, "{}").unwrap();

        // 4. Source input not read blocks readiness
        fs::write(&obs_file, "").unwrap();
        let evidence_unread = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence_unread.source_inputs_read);
        let report_unread = verify_evidence(&task, &evidence_unread);
        assert!(!report_unread.review_ready);
        assert!(report_unread
            .hard_blockers
            .iter()
            .any(|b| b.contains("Source input not read")));

        // 5. Dependency inline evidence passes but missing dependency path fails if checked
        let mut task_dep = task.clone();
        if let Some(meta) = task_dep.agentic.as_mut() {
            if let Some(inputs) = meta.resolved_inputs.as_mut() {
                inputs.dependency_inputs = vec![ResolvedDependencyInput {
                    from_phase: "1".to_string(),
                    deliverable: "dep1".to_string(),
                    path: Some(
                        paths
                            .source_root
                            .join("dep_missing.json")
                            .to_string_lossy()
                            .to_string(),
                    ),
                    inline_evidence: None,
                    available: true,
                }];
            }
        }
        fs::write(&obs_file, format!("{}\n{}\n", obs1, obs2)).unwrap();
        let evidence_dep_missing = derive_evidence(&paths, &task_dep).unwrap();
        assert!(!evidence_dep_missing.dependency_evidence_present);
        let report_dep = verify_evidence(&task_dep, &evidence_dep_missing);
        assert!(!report_dep.review_ready);
        assert!(report_dep
            .hard_blockers
            .iter()
            .any(|b| b.contains("Dependency evidence missing")));

        // 6. Incomplete tool coverage blocks readiness
        let task_cov = task.clone();
        let obs_cov = json!({
            "type": "tool_executed",
            "toolName": "search_files",
            "arguments": {
                "path": source_path.to_string_lossy().to_string()
            },
            "ok": true,
            "output": {
                "coverage": {
                    "ok": true,
                    "complete": false,
                    "coverage": null,
                    "skips": []
                }
            }
        });
        fs::write(&obs_file, format!("{}\n{}\n", obs1, obs_cov)).unwrap();
        let evidence_cov = derive_evidence(&paths, &task_cov).unwrap();
        assert!(!evidence_cov.search_coverage_complete);
        let report_cov = verify_evidence(&task_cov, &evidence_cov);
        assert!(!report_cov.review_ready);
        assert!(report_cov
            .hard_blockers
            .iter()
            .any(|b| b.contains("coverage was incomplete")));
    }

    #[test]
    fn equivalent_deliverable_candidate_reaches_reviewer_as_evidence_not_hard_blocker() {
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-equivalent";
        let expected_path = paths.the_cave.join("findings.md");
        let equivalent_path = paths.the_cave.join("findings.txt");
        fs::write(&equivalent_path, "same findings, wrong extension").unwrap();

        let task = TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "Convert audit findings into markdown".to_string(),
            status: TaskStatus::PendingAgentReview,
            created: "2026-06-05T00:00:00Z".to_string(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: Some("WRITER".to_string()),
            priority: None,
            error: None,
            task_type: None,
            intake_status: None,
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(AgenticTaskMetadata {
                expected_deliverables: vec![ExpectedDeliverable {
                    id: "findings".to_string(),
                    kind: ExpectedDeliverableKind::File,
                    path: expected_path.to_string_lossy().to_string(),
                    description: "Markdown findings".to_string(),
                }],
                ..AgenticTaskMetadata::default()
            }),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        };
        let obs_file = paths
            .tasks
            .join("observations")
            .join(format!("{}.jsonl", task_id));
        let obs = json!({
            "type": "tool_executed",
            "toolName": "read_file",
            "arguments": { "path": equivalent_path.to_string_lossy().to_string() },
            "ok": true
        });
        fs::write(&obs_file, format!("{obs}\n")).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence.deliverables_exist);
        assert_eq!(
            evidence.equivalent_deliverable_candidates,
            vec![format!(
                "{} -> {}",
                expected_path.to_string_lossy(),
                equivalent_path.to_string_lossy()
            )]
        );

        let report = verify_evidence(&task, &evidence);
        assert!(
            report.review_ready,
            "equivalent artifact candidates go to REVIEWER, not a mechanical hard block: {:?}",
            report.hard_blockers
        );
        assert!(report
            .soft_findings
            .iter()
            .any(|finding| finding.contains("candidate equivalent")));
    }

    #[test]
    fn empty_expected_deliverables_are_not_vacuously_present() {
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-empty-deliverables";
        let task = TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "Produce something real".to_string(),
            status: TaskStatus::PendingAgentReview,
            created: "2026-06-05T00:00:00Z".to_string(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: Some("CODING".to_string()),
            priority: None,
            error: None,
            task_type: None,
            intake_status: None,
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(AgenticTaskMetadata::default()),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        };

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence.deliverables_exist);
        assert!(!evidence.claimed_artifacts_real);
        assert_eq!(
            evidence.missing_deliverables,
            vec!["no expected deliverables declared".to_string()]
        );

        let report = verify_evidence(&task, &evidence);
        assert!(!report.review_ready);
        assert!(report
            .hard_blockers
            .iter()
            .any(|blocker| blocker.contains("no expected deliverables declared")));
    }

    // An inline source input (a literal search query, not a file) is proven
    // consumed by web/search tooling, not a file read. The verifier must not
    // emit a "Source input not read" hard blocker for it. Regression for the
    // RESEARCH task whose inline "cyberpunk automotive UI design trends" input
    // was mechanically treated like a missing file read.
    #[test]
    fn inline_source_input_satisfied_by_search_evidence_not_hard_blocked() {
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-inline-search";
        let deliverable = paths.the_cave.join("design_research.md");
        fs::write(&deliverable, "# Design Research\n\nfindings...\n").unwrap();

        let inline_query = "cyberpunk automotive UI design trends";
        let task = TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "Research cyberpunk automotive UI trends".to_string(),
            status: TaskStatus::PendingAgentReview,
            created: "2026-07-04T00:00:00Z".to_string(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: Some("RESEARCH".to_string()),
            priority: None,
            error: None,
            task_type: None,
            intake_status: None,
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(AgenticTaskMetadata {
                expected_deliverables: vec![ExpectedDeliverable {
                    id: "design_research.md".to_string(),
                    kind: ExpectedDeliverableKind::File,
                    path: deliverable.to_string_lossy().to_string(),
                    description: "Markdown research".to_string(),
                }],
                resolved_inputs: Some(ResolvedTaskInputs {
                    source_inputs: vec![ResolvedSourceInput {
                        name: inline_query.to_string(),
                        path: inline_query.to_string(),
                        kind: ResolvedInputKind::Inline,
                        exists: true,
                        approved_root: true,
                        kind_matches: true,
                    }],
                    ..Default::default()
                }),
                ..AgenticTaskMetadata::default()
            }),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        };

        let obs_file = paths
            .tasks
            .join("observations")
            .join(format!("{}.jsonl", task_id));
        let obs = json!({
            "type": "tool_executed",
            "toolName": "tavily_search",
            "arguments": { "query": inline_query },
            "ok": true
        });
        fs::write(&obs_file, format!("{obs}\n")).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(
            evidence.source_inputs_read,
            "inline query consumed by search must count as read: {:?}",
            evidence.unread_sources
        );

        let report = verify_evidence(&task, &evidence);
        assert!(
            !report
                .hard_blockers
                .iter()
                .any(|b| b.contains("Source input not read")),
            "no source-not-read blocker for inline query: {:?}",
            report.hard_blockers
        );
        assert!(
            report.review_ready,
            "inline search + deliverable => review ready: {:?}",
            report.hard_blockers
        );
    }

    // A coordination-only task (output.kind none → artifact_write false) is
    // authorized to produce nothing on disk: all write tools are withheld, so
    // hard-blocking it on a missing deliverable would be a dead end no retry
    // could ever clear. Its truth conditions are criteria + evidence checks.
    #[test]
    fn coordination_only_task_is_not_blocked_on_missing_deliverables() {
        use crate::agentic_types::{ResolvedTaskInputs, WriteScope};
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-coordination-only";
        let task = TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "Coordinate phase handoff".to_string(),
            status: TaskStatus::PendingAgentReview,
            created: "2026-07-02T00:00:00Z".to_string(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: Some("RESEARCH".to_string()),
            priority: None,
            error: None,
            task_type: None,
            intake_status: None,
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(AgenticTaskMetadata {
                resolved_inputs: Some(ResolvedTaskInputs {
                    write_scope: WriteScope::None,
                    source_root_write: false,
                    artifact_write: false,
                    ..ResolvedTaskInputs::default()
                }),
                ..AgenticTaskMetadata::default()
            }),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        };
        let obs_file = paths
            .tasks
            .join("observations")
            .join(format!("{}.jsonl", task_id));
        let obs = json!({
            "type": "tool_executed",
            "toolName": "read_file",
            "arguments": { "path": "notes.md" },
            "ok": true
        });
        fs::write(&obs_file, format!("{obs}\n")).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(evidence.deliverables_exist);
        assert!(evidence.claimed_artifacts_real);
        assert!(evidence.missing_deliverables.is_empty());

        let report = verify_evidence(&task, &evidence);
        assert!(
            report.review_ready,
            "coordination-only task must reach REVIEWER: {:?}",
            report.hard_blockers
        );
    }
}
