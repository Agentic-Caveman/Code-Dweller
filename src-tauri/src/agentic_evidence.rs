use crate::{
    agentic_types::{ExpectedDeliverableKind, ResolvedInputKind, ToolCoverageResult},
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    task_board::TaskBoardTask,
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
                    // URL userinfo can only appear in the authority, i.e. before
                    // the first `/`, `?`, or `#`. An `@` past any of those (or
                    // past whitespace) is not a credential — e.g. the Google
                    // Fonts query `css2?family=Orbitron:wght@400` must survive.
                    let in_authority = !credentials
                        .chars()
                        .any(|c| matches!(c, '/' | '?' | '#') || c.is_whitespace());
                    if in_authority {
                        if let Some(colon_pos) = credentials.find(':') {
                            let user = &credentials[..colon_pos];
                            let password = &credentials[colon_pos + 1..];
                            if !user.is_empty() && !password.is_empty() {
                                sanitized_line =
                                    format!("{}{}:[REDACTED_PASSWORD]{}", proto, user, host);
                            }
                        }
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
    /// Commands whose LATEST disposition is "ran and exited nonzero" (spec A2).
    /// Gate-rejected or never-spawned commands are NOT here — they are
    /// `commands_not_executed`.
    pub failed_commands: Vec<String>,
    /// Commands whose LATEST disposition is "no exit code recorded" (input-gate
    /// rejection, permission denial, spawn failure, killed before exit).
    /// Factual disposition, not a failure. A command that eventually ran
    /// erases its earlier not-executed attempts (spec A3 latest-wins).
    #[serde(default)]
    pub commands_not_executed: Vec<String>,
    /// Compact per-command disposition progression across attempts (spec A3),
    /// e.g. `bun test x.ts :: no exit code recorded @01:05; exit 0 @01:07`.
    /// Lets the reviewer see progression without duplicate findings piling up.
    #[serde(default)]
    pub command_disposition_history: Vec<String>,
    /// True when the task declares no expected deliverables at all (spec B3).
    /// A task-SHAPE fact, deliberately separate from `missing_deliverables`
    /// (which holds declared-but-absent paths).
    #[serde(default)]
    pub no_deliverables_declared: bool,
    /// Observation-log lines that could not be parsed and were skipped
    /// (spec A5). Non-zero means evidence below may be incomplete.
    #[serde(default)]
    pub unreadable_observation_lines: usize,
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
    let mut commands_not_executed = Vec::new();
    let mut command_disposition_history = Vec::new();
    let mut no_deliverables_declared = false;
    let mut skipped_large_files_unhandled = Vec::new();
    let mut missing_dependencies = Vec::new();
    let mut equivalent_deliverable_candidates = Vec::new();

    // A5: a torn/corrupt JSONL line is skipped and counted, never fatal —
    // evidence derivation must survive log corruption or the reviewer can
    // never run for this task again.
    let (observations, unreadable_observation_lines) =
        crate::task_board::read_observations_with_skips(paths, &task.task_id)?;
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
        // B3: a task that declares nothing is a task-SHAPE fact, not a
        // missing-evidence path. The old sentinel string in
        // `missing_deliverables` made healthy deliverable-less tasks (e.g.
        // when intake drops output.deliverables) read as "artifact missing".
        no_deliverables_declared = true;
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
                                if let Some(args) = obs.get("arguments").and_then(Value::as_object)
                                {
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

    // 3. Command dispositions (spec A1/A2/A6). Three honest outcomes per
    // command, derived from `commandRan` observations — the ONLY records that
    // persist exit codes (the `tool_executed` observation compacts its output
    // away at write time and NEVER carries one):
    //   executed_ok      — commandRan status "succeeded" (exitCode, default 0)
    //   executed_failed  — commandRan status "failed" with an integer exitCode
    //   not_executed     — commandRan status "failed" with a null exitCode
    //                      (spawn failure / killed), OR a run_command
    //                      tool_executed with no paired commandRan at all
    //                      (input-gate rejection before spawn); "never ran"
    //                      must be indistinguishable from "exited -1" NOWHERE.
    // Pairing is by toolCallId, with timestamp equality as the fallback for
    // legacy logs — NEVER by command string (spec D5: the two records pass
    // through different sanitizers and can diverge on secret-looking tokens).
    // Latest-wins (spec A3): the observation log spans every attempt, so
    // dispositions are grouped per command and only the latest one counts —
    // a command that eventually ran erases its earlier blocked attempts. The
    // full progression is kept in `command_disposition_history`.
    // Relevance (spec A2/A3): command outcomes only affect readiness when the
    // task declares `command_output` evidence — an incidental command on a
    // findings task is noise. The declaration is the structured evidence-kind
    // tag; criteria prose is never sniffed.
    let declares_command_evidence = metadata
        .evidence_checks
        .iter()
        .any(|check| check.kind == crate::agentic_types::EvidenceKind::CommandOutput);

    #[derive(Clone, Copy, PartialEq)]
    enum CommandDisposition {
        ExecutedOk(i32),
        ExecutedFailed(i32),
        NotExecuted,
    }
    struct CommandAttempt {
        // Observation-log position: the authoritative chronological order for
        // latest-wins folding (gate rejections found in the second pass must
        // interleave with execution records from the first).
        log_index: usize,
        command: String,
        disposition: CommandDisposition,
        timestamp: String,
    }

    // First pass: every commandRan is an authoritative execution record.
    let mut command_ran_keys: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut attempts: Vec<CommandAttempt> = Vec::new();
    for (obs_index, obs) in observations.iter().enumerate() {
        if obs.get("type").and_then(Value::as_str) != Some("commandRan") {
            continue;
        }
        let command = obs
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let status = obs.get("status").and_then(Value::as_str).unwrap_or("");
        let exit_code = obs
            .get("exitCode")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok());
        let timestamp = obs
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // A6: classify by status first, exitCode second — a killed process is
        // status "failed" with a null exitCode and is a real (non-)run, not a
        // gate rejection.
        let disposition = match (status, exit_code) {
            ("succeeded", code) => CommandDisposition::ExecutedOk(code.unwrap_or(0)),
            ("failed", Some(code)) => CommandDisposition::ExecutedFailed(code),
            ("failed", None) => CommandDisposition::NotExecuted,
            // Unknown status string: trust the exit code if one exists.
            (_, Some(code)) if code == 0 => CommandDisposition::ExecutedOk(code),
            (_, Some(code)) => CommandDisposition::ExecutedFailed(code),
            (_, None) => CommandDisposition::NotExecuted,
        };
        command_ran_keys.push((
            obs.get("toolCallId")
                .and_then(Value::as_str)
                .map(str::to_string),
            obs.get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_string),
        ));
        attempts.push(CommandAttempt {
            log_index: obs_index,
            command,
            disposition,
            timestamp,
        });
    }

    // Second pass: a run_command tool_executed with no paired commandRan is a
    // gate rejection before spawn — the request existed, no execution record
    // does.
    for (obs_index, obs) in observations.iter().enumerate() {
        if obs.get("type").and_then(Value::as_str) != Some("tool_executed") {
            continue;
        }
        if obs.get("toolName").and_then(Value::as_str) != Some("run_command") {
            continue;
        }
        let tool_call_id = obs.get("toolCallId").and_then(Value::as_str);
        let timestamp = obs.get("timestamp").and_then(Value::as_str);
        let paired = command_ran_keys.iter().any(|(ran_call_id, ran_ts)| {
            match (tool_call_id, ran_call_id.as_deref()) {
                (Some(exec_id), Some(ran_id)) => exec_id == ran_id,
                // Legacy fallback: both observations of one run share the
                // same timestamp string at write time.
                _ => matches!((timestamp, ran_ts.as_deref()), (Some(a), Some(b)) if a == b),
            }
        });
        if paired {
            continue;
        }
        let command = obs
            .get("arguments")
            .and_then(Value::as_object)
            .and_then(|args| args.get("command"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        attempts.push(CommandAttempt {
            log_index: obs_index,
            command,
            disposition: CommandDisposition::NotExecuted,
            timestamp: obs
                .get("timestamp")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    }
    // Restore observation-log chronology across the two passes.
    attempts.sort_by_key(|attempt| attempt.log_index);

    // Fold per command, log order preserved: latest disposition decides,
    // history records the progression.
    let mut command_order: Vec<String> = Vec::new();
    let mut per_command: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (index, attempt) in attempts.iter().enumerate() {
        if !per_command.contains_key(&attempt.command) {
            command_order.push(attempt.command.clone());
        }
        per_command
            .entry(attempt.command.clone())
            .or_default()
            .push(index);
    }
    for command in &command_order {
        let indices = &per_command[command];
        let latest = &attempts[*indices.last().expect("non-empty attempt group")];
        match latest.disposition {
            CommandDisposition::ExecutedOk(code) => command_exit_codes.push(code),
            CommandDisposition::ExecutedFailed(code) => {
                command_exit_codes.push(code);
                failed_commands.push(command.clone());
            }
            CommandDisposition::NotExecuted => commands_not_executed.push(command.clone()),
        }
        let progression = indices
            .iter()
            .map(|index| {
                let attempt = &attempts[*index];
                let label = match attempt.disposition {
                    CommandDisposition::ExecutedOk(code) => format!("exit {code}"),
                    CommandDisposition::ExecutedFailed(code) => format!("exit {code}"),
                    CommandDisposition::NotExecuted => "no exit code recorded".to_string(),
                };
                if attempt.timestamp.is_empty() {
                    label
                } else {
                    format!("{label} @ {}", attempt.timestamp)
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        let display_command: String = command.chars().take(160).collect();
        command_disposition_history.push(format!("{display_command} :: {progression}"));
    }
    if declares_command_evidence && !failed_commands.is_empty() {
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
            // A4: coverage lives as a compact TOP-LEVEL field on the persisted
            // observation — the raw `output` object is compacted away at write
            // time and never reaches this file. (Reading `output.coverage`
            // here was dead code that silently failed open.)
            let coverage_value = obs
                .get("coverage")
                .or_else(|| obs.get("output").and_then(|output| output.get("coverage")));
            if let Some(cov_val) = coverage_value {
                if let Ok(cov) = serde_json::from_value::<ToolCoverageResult>(cov_val.clone()) {
                    if !cov.complete {
                        search_coverage_complete = false;
                    }
                    for skip in cov.skips {
                        if skip.reason.contains("large") || skip.size_bytes.unwrap_or(0) > 1_000_000
                        {
                            large_skips.push(canonicalize_path(&resolve_path_string(&skip.path)));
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
        commands_not_executed,
        command_disposition_history,
        no_deliverables_declared,
        unreadable_observation_lines,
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
            let has_query_arg =
                args.contains_key("query") || args.contains_key("search") || args.contains_key("q");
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

/// Deterministic scanner output. ADVISORY ONLY (spec A1): nothing in this
/// report may mandate a verdict or bind REVIEWER's judgment. `observations`
/// are factual descriptions of what the scanner saw; the reviewer is told the
/// scanner can be wrong and to verify claims itself. The only decision this
/// report drives is `review_ready == false` — the A4 economizer gate, which
/// fires solely when every declared file deliverable is missing (nothing to
/// review), never on quality of evidence.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifierReport {
    pub review_ready: bool,
    pub observations: Vec<String>,
    pub soft_findings: Vec<String>,
    pub evidence_summary: String,
    pub missing_evidence: Vec<String>,
    pub coverage_status: String,
    pub sanitized_evidence_refs: Vec<String>,
}

pub fn verify_evidence(task: &TaskBoardTask, evidence: &DerivedEvidence) -> VerifierReport {
    let mut observations = Vec::new();
    let mut soft_findings = Vec::new();
    let mut missing_evidence = Vec::new();

    // Missing output artifact. Also drives the A4 economizer gate below —
    // the ONLY thing in this report that short-circuits anything.
    let mut any_file_deliverable_present_or_equivalent = false;
    let mut file_deliverables_declared = 0usize;
    if let Some(metadata) = &task.agentic {
        for deliverable in &metadata.expected_deliverables {
            if matches!(deliverable.kind, ExpectedDeliverableKind::File) {
                file_deliverables_declared += 1;
                let missing = evidence
                    .missing_deliverables
                    .iter()
                    .any(|entry| entry == &deliverable.path);
                let has_equivalent = evidence
                    .equivalent_deliverable_candidates
                    .iter()
                    .any(|candidate| candidate.starts_with(&format!("{} -> ", deliverable.path)));
                if !missing || has_equivalent {
                    any_file_deliverable_present_or_equivalent = true;
                }
            }
        }
    }
    if !evidence.deliverables_exist {
        for missing in &evidence.missing_deliverables {
            let has_equivalent = evidence
                .equivalent_deliverable_candidates
                .iter()
                .any(|candidate| candidate.starts_with(&format!("{missing} -> ")));
            if has_equivalent {
                soft_findings.push(format!(
                    "Declared artifact missing but a candidate equivalent exists: {}",
                    missing
                ));
            } else {
                observations.push(format!("Declared artifact not found on disk: {}", missing));
            }
            missing_evidence.push(missing.clone());
        }
    }

    // Unreadable output artifact
    if !evidence.deliverables_readable {
        for unreadable in &evidence.unreadable_deliverables {
            observations.push(format!(
                "Declared artifact was not readable: {}",
                unreadable
            ));
        }
    }

    // Invalid JSON where JSON was expected
    if !evidence.deliverables_parse_json_ok {
        for err in &evidence.json_parse_errors {
            observations.push(format!("Artifact did not parse as JSON: {}", err));
        }
    }

    // Source input not read
    if !evidence.source_inputs_read {
        for unread in &evidence.unread_sources {
            observations.push(format!(
                "No read of declared source input was observed: {}",
                unread
            ));
            missing_evidence.push(unread.clone());
        }
    }

    // Command dispositions (spec A2/A3/B1/B2). Factual wording only — this
    // scanner reports what the log shows and NEVER asserts a cause it cannot
    // observe (the old "blocked before spawn; redirected to native tools"
    // phrasing invented an explanation and poisoned reviewer verdicts).
    // Dispositions are already deduped latest-wins upstream; the progression
    // suffix gives the reviewer recency without duplicate findings.
    let history_for = |cmd: &str| {
        evidence
            .command_disposition_history
            .iter()
            .find(|entry| {
                entry
                    .split(" :: ")
                    .next()
                    .is_some_and(|head| cmd.starts_with(head) || head.starts_with(cmd))
            })
            .and_then(|entry| entry.split(" :: ").nth(1))
            .map(str::to_string)
    };
    if !evidence.command_evidence_exists {
        for cmd in &evidence.failed_commands {
            observations.push(format!(
                "A command this task declared as evidence ran and exited nonzero: {}",
                cmd
            ));
        }
    }
    for cmd in &evidence.commands_not_executed {
        let finding = match history_for(cmd) {
            Some(progression) => format!(
                "No exit code was recorded for a requested command: {} (dispositions: {})",
                cmd, progression
            ),
            None => format!("No exit code was recorded for a requested command: {}", cmd),
        };
        soft_findings.push(finding);
    }

    // B3: task-shape note, distinct from missing evidence — the reviewer
    // judges a deliverable-less task against its completion criteria alone.
    if evidence.no_deliverables_declared {
        observations.push(
            "Task declares no expected deliverables — review against completion criteria only"
                .to_string(),
        );
    }

    // A5: torn/corrupt observation lines were skipped, so evidence above may
    // be incomplete. Factual disclosure, never a gate.
    if evidence.unreadable_observation_lines > 0 {
        observations.push(format!(
            "{} observation log line(s) were unreadable and skipped; derived evidence may be incomplete",
            evidence.unreadable_observation_lines
        ));
    }

    // Dependency evidence missing
    if !evidence.dependency_evidence_present {
        for missing in &evidence.missing_dependencies {
            observations.push(format!("Dependency evidence not found: {}", missing));
        }
    }

    // Incomplete search/retrieval coverage
    if !evidence.search_coverage_complete {
        observations.push(
            "A search/retrieval result reported incomplete or truncated coverage".to_string(),
        );
    }

    // Skipped large file without follow-up large-file tool evidence
    if !evidence.skipped_large_file_handled {
        for skipped in &evidence.skipped_large_files_unhandled {
            observations.push(format!(
                "A large file was skipped during search without follow-up inspection: {}",
                skipped
            ));
        }
    }

    // Tool output was unavailable entirely
    if !evidence.tool_logs_present {
        observations.push("No tool execution logs found for this attempt".to_string());
    }

    // A4: the one gate. False ONLY when the task declared file deliverables
    // and none of them (nor an equivalent candidate) exists — there is no
    // artifact to review, so reviewer inference would be wasted. Inline
    // summaries and coordination-only tasks always review.
    let review_ready =
        file_deliverables_declared == 0 || any_file_deliverable_present_or_equivalent;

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
        observations,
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
    fn test_sanitize_content_url_userinfo_is_authority_aware() {
        // An `@` in the query/path is not a credential: harmless CSS/code
        // syntax must pass through byte-for-byte.
        let css = "@import url('https://fonts.googleapis.com/css2?family=Orbitron:wght@400;700&display=swap');";
        assert_eq!(sanitize_content(css), css);

        // Real userinfo in the authority is still redacted.
        assert_eq!(
            sanitize_content("https://user:pass@example.com/path"),
            "https://user:[REDACTED_PASSWORD]@example.com/path"
        );

        // Quoted URLs in code without authority userinfo stay unchanged.
        let code = r#"    _ => format!("https://{}/v1/chat?user=a:b@c", host),"#;
        assert_eq!(sanitize_content(code), code);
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
                    approved_root: true,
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
        // Contract-shaped command records: built by the REAL writers, never
        // hand-rolled (evidence-pipeline spec, testing strategy).
        let mut cmd_args = std::collections::BTreeMap::new();
        cmd_args.insert("command".to_string(), json!("cargo test"));
        let cmd_output = json!({
            "command": "cargo test",
            "cwd": "E:\\repo",
            "runtime": "powershell",
            "exitCode": 0,
            "stdout": "test result: ok",
            "stderr": "",
        });
        let obs2 = crate::tools::build_tool_observation(
            "run_command",
            "call-ok-1",
            &cmd_args,
            true,
            Some(cmd_output.clone()),
            None,
            "2026-07-11T01:00:00Z",
        );
        let obs2_ran = crate::tools::build_command_observation(
            "call-ok-1",
            &cmd_args,
            Some(&cmd_output),
            true,
            "2026-07-11T01:00:00Z",
        )
        .expect("command observation");
        fs::write(&obs_file, format!("{}\n{}\n{}\n", obs1, obs2, obs2_ran)).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(evidence.deliverables_exist);
        assert!(evidence.deliverables_readable);
        assert!(evidence.deliverables_parse_json_ok);
        assert!(evidence.source_inputs_read);
        assert!(evidence.command_evidence_exists);
        // A1: the exit code comes from the commandRan record — the executed
        // command must NEVER read as not-executed (the incident regression).
        assert_eq!(evidence.command_exit_codes, vec![0]);
        assert!(evidence.commands_not_executed.is_empty());
        assert!(evidence.failed_commands.is_empty());
        assert!(evidence.dependency_evidence_present);

        let report = verify_evidence(&task, &evidence);
        assert!(
            report.review_ready,
            "Observations: {:?}",
            report.observations
        );
        assert!(report.observations.is_empty());

        // 2. All declared file deliverables missing (no equivalent) is the ONE
        // condition that gates review (A4): nothing exists to review.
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
            .observations
            .iter()
            .any(|b| b.contains("not found on disk")));

        // 3. Invalid JSON is an observation for the reviewer — it never gates
        // review (A1: the artifact exists; judging it is REVIEWER's job).
        fs::write(&artifact_path, "not-valid-json").unwrap();
        let evidence_bad_json = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence_bad_json.deliverables_parse_json_ok);
        let report_bad_json = verify_evidence(&task, &evidence_bad_json);
        assert!(report_bad_json.review_ready);
        assert!(report_bad_json
            .observations
            .iter()
            .any(|b| b.contains("JSON")));

        // Restore valid json
        fs::write(&artifact_path, "{}").unwrap();

        // 4. Unread source input is an observation, not a gate.
        fs::write(&obs_file, "").unwrap();
        let evidence_unread = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence_unread.source_inputs_read);
        let report_unread = verify_evidence(&task, &evidence_unread);
        assert!(report_unread.review_ready);
        assert!(report_unread
            .observations
            .iter()
            .any(|b| b.contains("No read of declared source input")));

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
        assert!(report_dep.review_ready);
        assert!(report_dep
            .observations
            .iter()
            .any(|b| b.contains("Dependency evidence not found")));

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
        assert!(report_cov.review_ready);
        assert!(report_cov
            .observations
            .iter()
            .any(|b| b.contains("incomplete or truncated coverage")));
    }

    #[test]
    fn gate_blocked_command_is_disposition_not_failure() {
        // Regression (2026-07-09): a run_command refused by the input gate
        // (ok:false, no status) must never surface as a failed command or an
        // exit code, and must never affect readiness — even when the task
        // declares no command evidence at all.
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-gate-blocked";
        let artifact_path = paths.the_cave.join("findings.md");
        fs::write(&artifact_path, "# findings").unwrap();
        let mut task = minimal_task(task_id, &artifact_path);
        // A gate rejection is a run_command tool_executed with NO paired
        // commandRan record — the exact shape the real writer produces when
        // the input gate refuses the spawn. Built by the real writer.
        let mut blocked_args = std::collections::BTreeMap::new();
        blocked_args.insert("command".to_string(), json!("Get-ChildItem -Name boot*.rs"));
        let obs_blocked = crate::tools::build_tool_observation(
            "run_command",
            "call-blocked-1",
            &blocked_args,
            false,
            None,
            Some("The requested run_command was not executed.".to_string()),
            "2026-07-11T01:00:00Z",
        );
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(
            obs_dir.join(format!("{task_id}.jsonl")),
            format!("{obs_blocked}\n"),
        )
        .unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(evidence.command_evidence_exists);
        assert!(evidence.failed_commands.is_empty());
        assert!(evidence.command_exit_codes.is_empty());
        assert_eq!(evidence.commands_not_executed.len(), 1);

        let report = verify_evidence(&task, &evidence);
        assert!(report.review_ready);
        assert!(report
            .observations
            .iter()
            .all(|entry| !entry.contains("command")));
        // B1: factual wording only — the scanner may not invent a cause.
        assert!(report
            .soft_findings
            .iter()
            .any(|entry| entry.contains("No exit code was recorded")));
        assert!(report
            .soft_findings
            .iter()
            .all(|entry| !entry.contains("blocked before spawn")));

        // Even when command evidence IS declared, a gate-blocked command is
        // not an executed failure.
        if let Some(meta) = task.agentic.as_mut() {
            meta.evidence_checks
                .push(crate::agentic_types::EvidenceCheck {
                    id: "cmd".to_string(),
                    description: "verification command output".to_string(),
                    severity: crate::agentic_types::EvidenceSeverity::ReviewNote,
                    satisfied: false,
                    kind: crate::agentic_types::EvidenceKind::CommandOutput,
                });
        }
        let evidence_declared = derive_evidence(&paths, &task).unwrap();
        assert!(evidence_declared.command_evidence_exists);
        assert!(evidence_declared.failed_commands.is_empty());
    }

    fn minimal_task(task_id: &str, artifact_path: &std::path::Path) -> TaskBoardTask {
        TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "test task".to_string(),
            status: TaskStatus::PendingAgentReview,
            created: "2026-07-10T00:00:00Z".to_string(),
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
            agentic: Some(AgenticTaskMetadata {
                expected_deliverables: vec![ExpectedDeliverable {
                    id: "findings".to_string(),
                    kind: ExpectedDeliverableKind::File,
                    path: artifact_path.to_string_lossy().to_string(),
                    description: "findings".to_string(),
                }],
                ..AgenticTaskMetadata::default()
            }),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        }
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
            report.observations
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
        // B3: a task-SHAPE fact, not missing evidence — the sentinel string
        // no longer pollutes the path-valued missing_deliverables list.
        assert!(evidence.no_deliverables_declared);
        assert!(evidence.missing_deliverables.is_empty());

        // No FILE deliverables are declared, so the A4 economizer gate has
        // nothing to gate on — the task reaches REVIEWER, who judges the
        // absence with the observation in hand.
        let report = verify_evidence(&task, &evidence);
        assert!(report.review_ready);
        assert!(report
            .observations
            .iter()
            .any(|entry| entry.contains("declares no expected deliverables")));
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
                .observations
                .iter()
                .any(|b| b.contains("Source input not read")),
            "no source-not-read blocker for inline query: {:?}",
            report.observations
        );
        assert!(
            report.review_ready,
            "inline search + deliverable => review ready: {:?}",
            report.observations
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
            report.observations
        );
    }

    // -----------------------------------------------------------------------
    // Evidence-pipeline spec contract tests: observations below are produced
    // by the REAL writers (build_tool_observation / build_command_observation)
    // so writer/reader schema drift fails here first, never in production.
    // -----------------------------------------------------------------------

    fn writer_command_pair(
        tool_call_id: &str,
        command: &str,
        exit_code: Option<i64>,
        ok: bool,
        timestamp: &str,
    ) -> (Value, Value) {
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), json!(command));
        let mut output = json!({
            "command": command,
            "cwd": "E:\\repo",
            "runtime": "powershell",
            "stdout": "out",
            "stderr": "",
        });
        if let (Some(code), Some(object)) = (exit_code, output.as_object_mut()) {
            object.insert("exitCode".to_string(), json!(code));
        }
        let tool_obs = crate::tools::build_tool_observation(
            "run_command",
            tool_call_id,
            &args,
            ok,
            Some(output.clone()),
            None,
            timestamp,
        );
        let command_obs = crate::tools::build_command_observation(
            tool_call_id,
            &args,
            Some(&output),
            ok,
            timestamp,
        )
        .expect("command observation");
        (tool_obs, command_obs)
    }

    fn command_task(task_id: &str, artifact_path: &std::path::Path) -> TaskBoardTask {
        let mut task = minimal_task(task_id, artifact_path);
        if let Some(meta) = task.agentic.as_mut() {
            meta.evidence_checks
                .push(crate::agentic_types::EvidenceCheck {
                    id: "cmd".to_string(),
                    description: "verification command output".to_string(),
                    severity: crate::agentic_types::EvidenceSeverity::HardBlocker,
                    satisfied: false,
                    kind: crate::agentic_types::EvidenceKind::CommandOutput,
                });
        }
        task
    }

    #[test]
    fn executed_command_reads_as_executed_incident_regression() {
        // THE incident (task-prereq-b15c65e7): `bun test`, exit 0, three runs —
        // every one classified "not executed" because the extractor read a
        // field the writer never persists. With writer-shaped records the
        // exit code must land.
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-incident";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = command_task(task_id, &artifact_path);

        let (tool_obs, command_obs) = writer_command_pair(
            "call-1",
            "bun test tests/gitDiffModel.test.ts",
            Some(0),
            true,
            "2026-07-11T01:07:41Z",
        );
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(
            obs_dir.join(format!("{task_id}.jsonl")),
            format!("{tool_obs}\n{command_obs}\n"),
        )
        .unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert_eq!(evidence.command_exit_codes, vec![0]);
        assert!(evidence.commands_not_executed.is_empty());
        assert!(evidence.failed_commands.is_empty());
        assert!(evidence.command_evidence_exists);
        assert_eq!(evidence.command_disposition_history.len(), 1);
        assert!(evidence.command_disposition_history[0].contains("exit 0"));

        let report = verify_evidence(&task, &evidence);
        assert!(
            report.soft_findings.is_empty(),
            "{:?}",
            report.soft_findings
        );
    }

    #[test]
    fn incident_fixture_replays_clean_legacy_timestamp_pairing() {
        // Checked-in trimmed copy of the REAL incident log
        // (task-prereq-b15c65e7, 2026-07-11): `bun test`, exit 0, wrongly
        // reported "not executed" for three straight reviews. The fixture's
        // commandRan predates the toolCallId field, so this also pins the
        // legacy timestamp-equality pairing fallback.
        let fixture = include_str!("../tests/fixtures/observations/command-run-incident.jsonl");
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-incident-fixture";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = command_task(task_id, &artifact_path);
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(obs_dir.join(format!("{task_id}.jsonl")), fixture).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert_eq!(evidence.command_exit_codes, vec![0]);
        assert!(
            evidence.commands_not_executed.is_empty(),
            "the incident: a passing test run must never read as not-executed"
        );
        assert!(evidence.command_evidence_exists);

        let report = verify_evidence(&task, &evidence);
        assert!(
            report.soft_findings.is_empty(),
            "no perjury: {:?}",
            report.soft_findings
        );
    }

    #[test]
    fn nonzero_exit_is_a_failed_command_silent_accept_regression() {
        // A2: the same schema bug also hid REAL failures — a nonzero exit must
        // surface as a failed command and flip command_evidence_exists when
        // the task declares command_output evidence.
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-failed-cmd";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = command_task(task_id, &artifact_path);

        let (tool_obs, command_obs) =
            writer_command_pair("call-1", "bun test", Some(1), false, "2026-07-11T01:00:00Z");
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(
            obs_dir.join(format!("{task_id}.jsonl")),
            format!("{tool_obs}\n{command_obs}\n"),
        )
        .unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert_eq!(evidence.command_exit_codes, vec![1]);
        assert_eq!(evidence.failed_commands, vec!["bun test".to_string()]);
        assert!(evidence.commands_not_executed.is_empty());
        assert!(!evidence.command_evidence_exists);
    }

    #[test]
    fn null_exit_code_on_failed_run_is_not_executed() {
        // A6: killed/spawn-failed — commandRan status "failed" with a null
        // exitCode. Classified by status first: not executed, never "exit -1".
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-null-exit";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = command_task(task_id, &artifact_path);

        let (tool_obs, command_obs) =
            writer_command_pair("call-1", "bun test", None, false, "2026-07-11T01:00:00Z");
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(
            obs_dir.join(format!("{task_id}.jsonl")),
            format!("{tool_obs}\n{command_obs}\n"),
        )
        .unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(evidence.command_exit_codes.is_empty());
        assert!(evidence.failed_commands.is_empty());
        assert_eq!(evidence.commands_not_executed, vec!["bun test".to_string()]);
    }

    #[test]
    fn latest_disposition_wins_and_findings_do_not_snowball() {
        // A3: a blocked attempt followed by a successful run of the same
        // command reads as executed — one disposition, full history, no
        // accumulating duplicate findings across derivations.
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-latest-wins";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = command_task(task_id, &artifact_path);

        // Attempt 1: gate rejection — tool_executed only, no commandRan.
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), json!("bun test"));
        let blocked = crate::tools::build_tool_observation(
            "run_command",
            "call-1",
            &args,
            false,
            None,
            Some("not executed".to_string()),
            "2026-07-11T01:05:00Z",
        );
        // Attempt 2: the same command runs and passes.
        let (tool_obs, command_obs) =
            writer_command_pair("call-2", "bun test", Some(0), true, "2026-07-11T01:07:00Z");
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(
            obs_dir.join(format!("{task_id}.jsonl")),
            format!("{blocked}\n{tool_obs}\n{command_obs}\n"),
        )
        .unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert_eq!(evidence.command_exit_codes, vec![0]);
        assert!(
            evidence.commands_not_executed.is_empty(),
            "a command that eventually ran must erase its blocked attempts"
        );
        assert_eq!(evidence.command_disposition_history.len(), 1);
        let history = &evidence.command_disposition_history[0];
        assert!(history.contains("no exit code recorded"), "{history}");
        assert!(history.contains("exit 0"), "{history}");

        // Deriving twice yields identical dispositions — no snowballing.
        let evidence_again = derive_evidence(&paths, &task).unwrap();
        assert_eq!(
            evidence.commands_not_executed,
            evidence_again.commands_not_executed
        );
        assert_eq!(
            evidence.command_disposition_history,
            evidence_again.command_disposition_history
        );
    }

    #[test]
    fn corrupt_observation_line_is_skipped_and_disclosed() {
        // A5: a torn JSONL line must not kill evidence derivation; it is
        // skipped, counted, and disclosed in the verifier report.
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-corrupt-line";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = minimal_task(task_id, &artifact_path);

        let (tool_obs, command_obs) =
            writer_command_pair("call-1", "bun test", Some(0), true, "2026-07-11T01:00:00Z");
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(
            obs_dir.join(format!("{task_id}.jsonl")),
            format!("{tool_obs}\n{{\"type\":\"commandRan\",\"trunc\n{command_obs}\n"),
        )
        .unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert_eq!(evidence.unreadable_observation_lines, 1);
        // The intact records still parse and count.
        assert_eq!(evidence.command_exit_codes, vec![0]);

        let report = verify_evidence(&task, &evidence);
        assert!(report
            .observations
            .iter()
            .any(|entry| entry.contains("unreadable and skipped")));
        assert!(report.review_ready);
    }

    #[test]
    fn coverage_round_trips_through_the_persisted_observation() {
        // A4: incomplete retrieval coverage must survive the writer's output
        // compaction and reach the extractor via the top-level coverage field.
        let (_temp_dir, paths) = setup_temp_workspace();
        let task_id = "task-coverage";
        let artifact_path = paths.the_cave.join("out.md");
        fs::write(&artifact_path, "# out").unwrap();
        let task = minimal_task(task_id, &artifact_path);

        let mut args = std::collections::BTreeMap::new();
        args.insert("path".to_string(), json!("src"));
        args.insert("keyword".to_string(), json!("needle"));
        let output = json!({
            "matches": [],
            "coverage": {
                "ok": true,
                "complete": false,
                "skips": [{
                    "path": "src/huge_generated.ts",
                    "reason": "large file skipped",
                    "sizeBytes": 2_000_000,
                }],
            },
        });
        let obs = crate::tools::build_tool_observation(
            "search_files",
            "call-1",
            &args,
            true,
            Some(output),
            None,
            "2026-07-11T01:00:00Z",
        );
        assert!(
            obs.get("coverage").is_some(),
            "writer must persist compact coverage"
        );
        let obs_dir = paths.tasks.join("observations");
        fs::create_dir_all(&obs_dir).unwrap();
        fs::write(obs_dir.join(format!("{task_id}.jsonl")), format!("{obs}\n")).unwrap();

        let evidence = derive_evidence(&paths, &task).unwrap();
        assert!(!evidence.search_coverage_complete);
        assert!(!evidence.skipped_large_file_handled);
        assert_eq!(evidence.skipped_large_files_unhandled.len(), 1);
    }
}
