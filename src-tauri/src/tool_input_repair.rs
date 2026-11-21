//! Schema-guided tool-input repair harness.
//!
//! Local/open models frequently emit *structurally* malformed native tool calls:
//! an optional field set to `null`, a JSON array smuggled inside a string, a bare
//! string where an array is expected, a singleton wrapper object, or a path field
//! polluted by a leaked markdown auto-link. None of these are model-capability
//! failures — they are narrow shape mistakes that can be repaired deterministically
//! once validation has already told us *which* field is wrong.
//!
//! This module implements a strict validate-then-repair pipeline:
//!
//! ```text
//! raw args -> validate exactly as-is
//!   -> valid:   return untouched (never mutate a valid call)
//!   -> invalid: inspect validator-reported issue paths
//!               -> apply narrow structural repairs only at those paths
//!               -> validate again
//!                  -> valid:   execute repaired call + record transparent metadata
//!                  -> invalid: return a model-readable retry message
//! ```
//!
//! Hard invariants enforced here:
//! * Valid calls are returned untouched (no normalization, no null stripping).
//! * Repairs only ever happen at a validator-reported issue path.
//! * `write_file.content`, `edit_file.old_string`, and `edit_file.new_string`
//!   (and any other non-path string payload) are never structurally repaired and
//!   never markdown-unwrapped.
//! * Relational defaults (read-range only) are applied transparently with a
//!   model-readable note — never silently, never error-styled.

use crate::tools::{matches_json_type, ToolArrayItems, ToolDefinition, ToolProperty};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Cap for every redacted value/argument summary stored in repair metadata.
const SUMMARY_MAX_CHARS: usize = 120;
/// Safe default line window used when only one bound of a read range is given.
const RELATIONAL_RANGE_WINDOW: i64 = 200;

/// Field names that are treated as filesystem paths for the (path-only) markdown
/// auto-link repair. This is a deliberate allowlist: we never infer that an
/// arbitrary string is a path, so content/payload fields are never affected.
const PATH_FIELDS: &[&str] = &[
    "path",
    "filePath",
    "absolutePath",
    "relativePath",
    "cwd",
    "root",
    "dir",
    "directory",
    "targetPath",
    "sourcePath",
];

/// Fields whose values are user/file payloads and must never appear (even
/// truncated) in repair telemetry, and which are never structurally repaired.
const SENSITIVE_FIELDS: &[&str] = &[
    "content",
    "old_string",
    "new_string",
    "oldText",
    "newText",
    "patches",
    "command",
    "body",
    "expression",
];

/// The narrow set of structural repairs this harness is allowed to perform.
/// Serialized as the snake_case names used throughout the spec/telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairKind {
    OmitOptionalNull,
    ParseJsonArrayString,
    WrapBareStringAsArray,
    WrapSingleObjectAsArray,
    UnwrapRedundantArrayWrapper,
    RenameKnownAlias,
    UnwrapSingletonPlaceholderObject,
    UnwrapDegenerateMarkdownPathLink,
    RelationalDefault,
    NormalizeIntegralNumber,
}

/// One repair applied at exactly one argument path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInputRepair {
    pub path: String,
    pub repair_kind: RepairKind,
    pub reason: String,
    pub original_value_summary: String,
    pub final_value_summary: String,
}

/// Transparent, bounded record of everything the harness did to a single call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInputRepairReport {
    pub tool_name: String,
    pub repair_applied: bool,
    pub repairs: Vec<ToolInputRepair>,
    pub original_args_summary: String,
    pub final_args_summary: String,
    pub validation_errors_before: Vec<String>,
    pub validation_errors_after: Vec<String>,
    /// Model-readable notes (e.g. relational defaults) to surface in the result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl ToolInputRepairReport {
    /// Bounded, redacted telemetry projection. Carries only field paths, repair
    /// kinds and counts — never raw values, secrets, or file content.
    pub fn redacted_telemetry(&self) -> Value {
        json!({
            "toolName": self.tool_name,
            "repairApplied": self.repair_applied,
            "repairCount": self.repairs.len(),
            "repairKinds": self
                .repairs
                .iter()
                .map(|repair| repair.repair_kind)
                .collect::<Vec<_>>(),
            "repairPaths": self
                .repairs
                .iter()
                .map(|repair| repair.path.clone())
                .collect::<Vec<_>>(),
            "validationFailureKindsBefore": self.validation_errors_before.len(),
            "relationalNotes": self.notes.len(),
        })
    }
}

/// Why a single argument failed schema validation. The `path` is the
/// validator-reported issue path the repair layer is permitted to touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub path: String,
    pub kind: IssueKind,
    pub expected: String,
    pub actual: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    MissingRequired,
    TypeMismatch,
    OutOfRange,
    DegenerateMarkdownPath,
}

impl ValidationIssue {
    fn describe(&self) -> String {
        match self.kind {
            IssueKind::MissingRequired => {
                format!("{}: missing required {}", self.path, self.expected)
            }
            IssueKind::TypeMismatch => {
                format!(
                    "{}: expected {}, received {}",
                    self.path, self.expected, self.actual
                )
            }
            IssueKind::OutOfRange => {
                format!("{}: expected {}, received {}", self.path, self.expected, self.actual)
            }
            IssueKind::DegenerateMarkdownPath => {
                format!(
                    "{}: path contains a degenerate markdown auto-link",
                    self.path
                )
            }
        }
    }
}

/// Outcome of running the harness over one call's arguments.
#[derive(Debug)]
pub enum RepairOutcome {
    /// Raw args validated as-is; nothing was touched.
    Valid,
    /// Args were invalid (or had a relational gap) and are now valid.
    Repaired(ToolInputRepairReport),
    /// Args could not be made valid; carries the remaining validator issues used
    /// to build the model-readable retry message.
    Unrepairable { issues: Vec<ValidationIssue> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCommandSemanticRejection {
    pub original_command: String,
    pub active_runtime: String,
    pub reason: String,
    pub expected_correction: String,
    pub native_tool_alternatives: Vec<String>,
}

impl RunCommandSemanticRejection {
    pub fn message(&self) -> String {
        let alternatives = if self.native_tool_alternatives.is_empty() {
            String::new()
        } else {
            format!(
                "\nNative tool alternatives:\n{}",
                self.native_tool_alternatives
                    .iter()
                    .map(|tool| format!("- {tool}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        format!(
            "The requested run_command was not executed.\n\nReason: {}\n\nOriginal command:\n{}\n\nActive runtime/shell:\n{}\n\nExpected next step:\n{}{}\n\nEmit corrected tool calls. Do not resend this command unchanged.",
            self.reason,
            self.original_command,
            self.active_runtime,
            self.expected_correction,
            alternatives
        )
    }
}

pub fn validate_run_command_semantics(
    command: &str,
    runtime: &str,
) -> Option<RunCommandSemanticRejection> {
    let runtime_lower = runtime.trim().to_ascii_lowercase();
    let command_lower = command.to_ascii_lowercase();
    let is_powershell = runtime_lower.contains("powershell") || runtime_lower == "pwsh";
    if runtime_lower == "wsl2" { return None; }
    if runtime_lower == "flint" {
        if let Err(error) = crate::flint::validate(command) {
            return Some(run_command_rejection(
                command,
                runtime,
                &format!("Flint rejected the command before execution: {error}"),
                "Rewrite the command using the supported Flint batch-shell subset described by run_command.",
                native_alternatives_for_command(&command_lower),
            ));
        }
        return None;
    }
    if !is_powershell {
        return Some(run_command_rejection(
            command,
            runtime,
            "the selected command runtime is unsupported.",
            "Use Flint, or select the explicit PowerShell fallback through the user verbatim-shell surface.",
            Vec::new(),
        ));
    }

    if uses_posix_syntax_in_powershell(&command_lower) {
        // Post-Flint: "rewrite it for PowerShell" is a dead end for agent
        // calls — the agent lane hard-rejects runtime "powershell" without a
        // user-selected verbatim-shell action, and Flint already speaks the
        // POSIX subset the model just emitted. Steer to Flint, not dialect
        // translation (2026-07-13 incident: model self-repaired only by
        // guessing the flint lane).
        return Some(run_command_rejection(
            command,
            runtime,
            "the command uses POSIX/Bash syntax, but the requested runtime is Windows PowerShell.",
            "Resend the command with the runtime argument omitted (or set to \"flint\") — Flint, the agent shell, executes the Bash/POSIX-shaped subset directly. Reserve \"powershell\" for user-selected verbatim PowerShell-syntax commands. For basic file discovery/search/listing prefer native tools: list_directory for directory listing, search_files for code/text search, and read_file for file contents.",
            native_alternatives_for_command(&command_lower),
        ));
    }

    if command_lower.contains("get-childitem") && command_lower.contains("-maxdepth") {
        return Some(run_command_rejection(
            command,
            runtime,
            "the active PowerShell runtime does not support Get-ChildItem -MaxDepth.",
            "Use native list_directory/search_files tools, or emit a PowerShell-compatible command that does not use -MaxDepth.",
            vec!["list_directory".to_string(), "search_files".to_string()],
        ));
    }

    let alternatives = native_alternatives_for_command(&command_lower);
    if !alternatives.is_empty() && command_primary_purpose_is_file_inspection(&command_lower) {
        return Some(run_command_rejection(
            command,
            runtime,
            "the command is basic file discovery, directory listing, file reading, or text search that should use native tools.",
            "Use the native tool that matches the operation instead of run_command.",
            alternatives,
        ));
    }

    None
}

fn run_command_rejection(
    command: &str,
    runtime: &str,
    reason: &str,
    expected_correction: &str,
    native_tool_alternatives: Vec<String>,
) -> RunCommandSemanticRejection {
    RunCommandSemanticRejection {
        original_command: command.to_string(),
        active_runtime: runtime.to_string(),
        reason: reason.to_string(),
        expected_correction: expected_correction.to_string(),
        native_tool_alternatives,
    }
}

fn uses_posix_syntax_in_powershell(command_lower: &str) -> bool {
    // ` -name `/` -type `/` -o ` are `find(1)` predicates, but they are also
    // legal PowerShell parameters (`Get-ChildItem -Name`, `New-Item -Type`).
    // They only signal POSIX when the command is actually a POSIX binary —
    // matching them bare falsely rejects valid PowerShell (2026-07-09
    // incident: `Get-ChildItem -Name boot*.rs` classified as Bash).
    let posix_binary = starts_with_any_command(
        command_lower,
        &["find", "grep", "sed", "awk", "xargs", "cat", "ls"],
    );
    command_lower.contains(" && ")
        || command_lower.contains(" || ")
        || command_lower.contains("find . -maxdepth")
        || command_lower.contains(r"\(")
        || command_lower.contains(r"\)")
        || (posix_binary
            && (command_lower.contains(" -name ")
                || command_lower.contains(" -type ")
                || command_lower.contains(" -o ")))
        || starts_with_any_command(command_lower, &["grep", "sed", "awk", "xargs", "cat"])
}

fn command_primary_purpose_is_file_inspection(command_lower: &str) -> bool {
    starts_with_any_command(
        command_lower,
        &[
            "ls",
            "dir",
            "tree",
            "find",
            "grep",
            "rg",
            "cat",
            "type",
            "get-content",
            "gc",
            "get-childitem",
            "gci",
            "select-string",
            "sls",
        ],
    ) || git_command_is_read_only_inspection(command_lower)
}

fn native_alternatives_for_command(command_lower: &str) -> Vec<String> {
    // These are teaching hints, so advertise them only when they preserve the
    // requested operation. Composition and richer Flint grep/find semantics
    // are not faithfully represented by a single native inspection call.
    if command_uses_shell_composition(command_lower) {
        return Vec::new();
    }

    let mut tools = Vec::new();
    if starts_with_any_command(
        command_lower,
        &["ls", "dir", "tree", "get-childitem", "gci"],
    ) {
        tools.push("list_directory".to_string());
    }
    if (starts_with_any_command(command_lower, &["grep"])
        && !grep_requests_non_native_semantics(command_lower))
        || starts_with_any_command(command_lower, &["rg", "select-string", "sls"])
        || (command_lower.contains(" -name ")
            && !starts_with_any_command(command_lower, &["find"]))
    {
        tools.push("search_files".to_string());
    }
    if starts_with_any_command(command_lower, &["cat", "type", "get-content", "gc"]) {
        tools.push("read_file".to_string());
    }
    if git_command_subcommand_is(command_lower, &["status"]) {
        tools.push("git_status".to_string());
    }
    if git_command_subcommand_is(command_lower, &["diff"]) {
        tools.push("git_diff".to_string());
    }
    if git_command_subcommand_is(command_lower, &["branch"]) {
        tools.push("git_branches".to_string());
    }
    tools.sort();
    tools.dedup();
    tools
}

fn command_uses_shell_composition(command_lower: &str) -> bool {
    command_lower.contains('|')
        || command_lower.contains("&&")
        || command_lower.contains(';')
        || command_lower.contains("$(")
        || command_lower.contains(" >")
        || command_lower.contains("< ")
}

fn grep_requests_non_native_semantics(command_lower: &str) -> bool {
    if !starts_with_any_command(command_lower, &["grep"]) {
        return false;
    }

    command_lower.split_whitespace().skip(1).any(|token| {
        let token = token.trim_matches(|character| matches!(character, '\'' | '"'));
        if let Some(long) = token.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            return matches!(
                name,
                "after-context"
                    | "before-context"
                    | "context"
                    | "include"
                    | "exclude-dir"
                    | "only-matching"
                    | "text"
                    | "ignore-case"
                    | "invert-match"
                    | "count"
                    | "files-with-matches"
                    | "no-filename"
                    | "fixed-strings"
            );
        }

        let Some(short) = token.strip_prefix('-') else {
            return false;
        };
        if short.is_empty() || short.starts_with('-') || short.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        short
            .chars()
            .take_while(|character| !character.is_ascii_digit())
            .any(|flag| {
                matches!(
                    flag,
                    'a' | 'b' | 'c' | 'f' | 'h' | 'i' | 'l' | 'o' | 'v'
                )
            })
    })
}

/// Native inspection tools exposed for the one model turn after a blocked shell
/// call. Unknown inline commands get the small general-purpose read/hash set.
pub(crate) fn native_retry_tools_for_command(command: Option<&str>) -> Vec<String> {
    let mut tools = command
        .map(str::to_ascii_lowercase)
        .map(|command| native_alternatives_for_command(&command))
        .unwrap_or_default();
    if tools.is_empty() {
        tools = [
            "read_file",
            "list_directory",
            "search_files",
            "watch_file",
            "watch_directory",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
    }
    tools
}

fn git_command_is_read_only_inspection(command_lower: &str) -> bool {
    git_command_subcommand_is(command_lower, &["status", "diff", "branch"])
}

fn git_command_subcommand_is(command_lower: &str, subcommands: &[&str]) -> bool {
    let mut parts = command_lower.split_whitespace();
    let Some(executable) = parts.next() else {
        return false;
    };
    if !matches!(executable, "git" | "git.exe") {
        return false;
    }
    let Some(subcommand) = parts.next() else {
        return false;
    };
    subcommands.iter().any(|candidate| subcommand == *candidate)
}

fn starts_with_any_command(command_lower: &str, commands: &[&str]) -> bool {
    let trimmed = command_lower.trim_start();
    commands.iter().any(|command| {
        trimmed == *command
            || trimmed.starts_with(&format!("{command} "))
            || trimmed.starts_with(&format!("{command}.exe "))
    })
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn as_int(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|float| float as i64))
}

fn is_path_field(key: &str) -> bool {
    PATH_FIELDS.contains(&key)
}

fn is_sensitive_field(key: &str) -> bool {
    SENSITIVE_FIELDS.contains(&key)
}

fn truncate(text: &str) -> String {
    if text.chars().count() <= SUMMARY_MAX_CHARS {
        text.to_string()
    } else {
        let prefix: String = text.chars().take(SUMMARY_MAX_CHARS).collect();
        format!("{prefix}…")
    }
}

/// Redacted, truncated summary of a single value. Sensitive fields are never
/// summarized verbatim.
fn summarize_value(key: &str, value: &Value) -> String {
    if is_sensitive_field(key) {
        return format!("<{} omitted>", json_type_name(value));
    }
    let rendered = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    truncate(&rendered)
}

/// Redacted, truncated summary of an entire argument map.
fn summarize_args(args: &BTreeMap<String, Value>) -> String {
    let redacted: BTreeMap<String, Value> = args
        .iter()
        .map(|(key, value)| {
            if is_sensitive_field(key) {
                (
                    key.clone(),
                    json!(format!("<{} omitted>", json_type_name(value))),
                )
            } else {
                (key.clone(), value.clone())
            }
        })
        .collect();
    truncate(&serde_json::to_string(&redacted).unwrap_or_else(|_| "{}".to_string()))
}

/// Collect every validator-reported issue for the given arguments. This is the
/// authoritative "validator" the repair layer keys off: a type mismatch, a
/// missing required field, or a degenerate markdown auto-link in a path field.
pub fn collect_issues(
    args: &BTreeMap<String, Value>,
    definition: &ToolDefinition,
) -> Vec<ValidationIssue> {
    let schema = &definition.input_schema;
    let mut issues = Vec::new();
    collect_object_issues(
        args,
        &schema.properties,
        &schema.required,
        "",
        &mut issues,
    );
    issues
}

fn child_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}.{child}")
    }
}

fn collect_object_issues(
    object: &BTreeMap<String, Value>,
    properties: &BTreeMap<String, ToolProperty>,
    required: &[String],
    parent_path: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    for required_name in required {
        if !object.contains_key(required_name) {
            let expected = properties
                .get(required_name)
                .map(|property| property.property_type.clone())
                .unwrap_or_else(|| "value".to_string());
            issues.push(ValidationIssue {
                path: child_path(parent_path, required_name),
                kind: IssueKind::MissingRequired,
                expected,
                actual: "(absent)".to_string(),
            });
        }
    }

    for (key, value) in object {
        let Some(property) = properties.get(key) else {
            continue;
        };
        collect_property_issues(value, property, &child_path(parent_path, key), key, issues);
    }
}

fn collect_json_object_issues(
    object: &serde_json::Map<String, Value>,
    properties: &BTreeMap<String, ToolProperty>,
    required: &[String],
    parent_path: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    let mapped = object
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    collect_object_issues(&mapped, properties, required, parent_path, issues);
}

fn collect_property_issues(
    value: &Value,
    property: &ToolProperty,
    path: &str,
    field_name: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    if !matches_json_type(value, &property.property_type) {
        issues.push(ValidationIssue {
            path: path.to_string(),
            kind: IssueKind::TypeMismatch,
            expected: property.property_type.clone(),
            actual: json_type_name(value).to_string(),
        });
        return;
    }

    // The published numeric bounds are also checked locally, before command
    // preflight and permission resolution. A range error is never clamped.
    if let Some(number) = value.as_f64() {
        if let Some(minimum) = property.minimum {
            if number < minimum as f64 {
                issues.push(ValidationIssue {
                    path: path.to_string(),
                    kind: IssueKind::OutOfRange,
                    expected: format!("at least {minimum}"),
                    actual: number.to_string(),
                });
            }
        }
        if let Some(maximum) = property.maximum {
            if number > maximum as f64 {
                issues.push(ValidationIssue {
                    path: path.to_string(),
                    kind: IssueKind::OutOfRange,
                    expected: format!("at most {maximum}"),
                    actual: number.to_string(),
                });
            }
        }
    }

    if is_path_field(field_name) {
        if let Value::String(text) = value {
            if unwrap_degenerate_markdown_path_link(text).is_some() {
                issues.push(ValidationIssue {
                    path: path.to_string(),
                    kind: IssueKind::DegenerateMarkdownPath,
                    expected: "plain path".to_string(),
                    actual: "markdown auto-link".to_string(),
                });
            }
        }
    }

    if let (Value::Object(object), Some(properties)) = (value, property.properties.as_ref()) {
        collect_json_object_issues(
            object,
            properties,
            property.required.as_deref().unwrap_or(&[]),
            path,
            issues,
        );
    }

    if let (Value::Array(values), Some(items)) = (value, property.items.as_ref()) {
        for (index, item) in values.iter().enumerate() {
            collect_array_item_issues(item, items, &format!("{path}[{index}]"), issues);
        }
    }
}

fn collect_array_item_issues(
    value: &Value,
    schema: &ToolArrayItems,
    path: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    if !matches_json_type(value, &schema.property_type) {
        issues.push(ValidationIssue {
            path: path.to_string(),
            kind: IssueKind::TypeMismatch,
            expected: schema.property_type.clone(),
            actual: json_type_name(value).to_string(),
        });
        return;
    }

    if let (Value::Object(object), Some(properties)) = (value, schema.properties.as_ref()) {
        collect_json_object_issues(
            object,
            properties,
            schema.required.as_deref().unwrap_or(&[]),
            path,
            issues,
        );
    }
    if let (Value::Array(values), Some(items)) = (value, schema.items.as_deref()) {
        for (index, item) in values.iter().enumerate() {
            collect_array_item_issues(item, items, &format!("{path}[{index}]"), issues);
        }
    }
}

/// Repair a single tool call's arguments in place following the strict
/// validate-then-repair pipeline. `definition` is the schema for `tool_name`.
pub fn repair_tool_call(
    tool_name: &str,
    args: &mut BTreeMap<String, Value>,
    definition: &ToolDefinition,
) -> RepairOutcome {
    let original_args_summary = summarize_args(args);
    let issues_before = collect_issues(args, definition);
    let validation_errors_before: Vec<String> = issues_before
        .iter()
        .map(ValidationIssue::describe)
        .collect();

    let mut repairs: Vec<ToolInputRepair> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    if issues_before.is_empty() {
        // Schema-valid: never touch shape. Relational invariants (read range)
        // are the one documented exception and are applied transparently.
        apply_relational_defaults(tool_name, args, &mut repairs, &mut notes);
        if repairs.is_empty() {
            return RepairOutcome::Valid;
        }
        return RepairOutcome::Repaired(ToolInputRepairReport {
            tool_name: tool_name.to_string(),
            repair_applied: true,
            repairs,
            original_args_summary,
            final_args_summary: summarize_args(args),
            validation_errors_before,
            validation_errors_after: Vec::new(),
            notes,
        });
    }

    // A structural correction can expose the next nested validator issue
    // (patches object -> array -> hunks object -> array -> missing oldText).
    // Iterate a small bounded number of times, revalidating between each pass;
    // every mutation still requires a validator-reported issue from that pass.
    let mut current_issues = issues_before.clone();
    for _ in 0..6 {
        let repair_count_before = repairs.len();
        if tool_name == "apply_patch" {
            apply_apply_patch_repairs(&current_issues, args, &mut repairs);
        }
        apply_shape_repairs(&current_issues, args, definition, &mut repairs);
        if repairs.len() == repair_count_before {
            break;
        }
        current_issues = collect_issues(args, definition);
        if current_issues.is_empty() {
            break;
        }
    }

    // Relational defaults can resolve a missing-required range bound.
    apply_relational_defaults(tool_name, args, &mut repairs, &mut notes);

    let issues_after = collect_issues(args, definition);
    if issues_after.is_empty() {
        RepairOutcome::Repaired(ToolInputRepairReport {
            tool_name: tool_name.to_string(),
            repair_applied: !repairs.is_empty(),
            repairs,
            original_args_summary,
            final_args_summary: summarize_args(args),
            validation_errors_before,
            validation_errors_after: Vec::new(),
            notes,
        })
    } else {
        RepairOutcome::Unrepairable {
            issues: issues_after,
        }
    }
}

fn issue_at(issues: &[ValidationIssue], path: &str, kind: IssueKind) -> bool {
    issues
        .iter()
        .any(|issue| issue.path == path && issue.kind == kind)
}

/// Deterministic repairs for the nested apply_patch contract. These are all
/// lossless shape corrections: no path or edit content is ever invented.
fn apply_apply_patch_repairs(
    issues: &[ValidationIssue],
    args: &mut BTreeMap<String, Value>,
    repairs: &mut Vec<ToolInputRepair>,
) {
    if issue_at(issues, "patches", IssueKind::TypeMismatch) {
        if let Some(Value::Object(object)) = args.get("patches").cloned() {
            if object.len() == 1 {
                if let Some(Value::Array(inner)) = object.get("patches") {
                    let final_value = Value::Array(inner.clone());
                    args.insert("patches".to_string(), final_value);
                    repairs.push(ToolInputRepair {
                        path: "patches".to_string(),
                        repair_kind: RepairKind::UnwrapRedundantArrayWrapper,
                        reason:
                            "Removed a redundant patches wrapper around the patches array."
                                .to_string(),
                        original_value_summary: "<object omitted>".to_string(),
                        final_value_summary: "<array omitted>".to_string(),
                    });
                } else if object.contains_key("path") || object.contains_key("hunks") {
                    args.insert(
                        "patches".to_string(),
                        Value::Array(vec![Value::Object(object)]),
                    );
                    repairs.push(ToolInputRepair {
                        path: "patches".to_string(),
                        repair_kind: RepairKind::WrapSingleObjectAsArray,
                        reason: "A single file patch object was supplied where the schema requires an array; wrapped it as one array item.".to_string(),
                        original_value_summary: "<object omitted>".to_string(),
                        final_value_summary: "<array omitted>".to_string(),
                    });
                }
            } else if object.contains_key("path") || object.contains_key("hunks") {
                args.insert(
                    "patches".to_string(),
                    Value::Array(vec![Value::Object(object)]),
                );
                repairs.push(ToolInputRepair {
                    path: "patches".to_string(),
                    repair_kind: RepairKind::WrapSingleObjectAsArray,
                    reason: "A single file patch object was supplied where the schema requires an array; wrapped it as one array item.".to_string(),
                    original_value_summary: "<object omitted>".to_string(),
                    final_value_summary: "<array omitted>".to_string(),
                });
            }
        }
    }

    let Some(Value::Array(patches)) = args.get_mut("patches") else {
        return;
    };
    for (patch_index, patch) in patches.iter_mut().enumerate() {
        let Value::Object(patch_object) = patch else {
            continue;
        };
        let hunks_path = format!("patches[{patch_index}].hunks");
        if issue_at(issues, &hunks_path, IssueKind::TypeMismatch) {
            if let Some(Value::Object(hunk)) = patch_object.get("hunks").cloned() {
                patch_object.insert(
                    "hunks".to_string(),
                    Value::Array(vec![Value::Object(hunk)]),
                );
                repairs.push(ToolInputRepair {
                    path: hunks_path,
                    repair_kind: RepairKind::WrapSingleObjectAsArray,
                    reason: "A single hunk object was supplied where the schema requires an array; wrapped it as one array item.".to_string(),
                    original_value_summary: "<object omitted>".to_string(),
                    final_value_summary: "<array omitted>".to_string(),
                });
            }
        }

        let Some(Value::Array(hunks)) = patch_object.get_mut("hunks") else {
            continue;
        };
        for (hunk_index, hunk) in hunks.iter_mut().enumerate() {
            let Value::Object(hunk_object) = hunk else {
                continue;
            };
            for (alias, canonical) in [("old_string", "oldText"), ("new_string", "newText")] {
                let canonical_path =
                    format!("patches[{patch_index}].hunks[{hunk_index}].{canonical}");
                if !issue_at(issues, &canonical_path, IssueKind::MissingRequired)
                    || hunk_object.contains_key(canonical)
                {
                    continue;
                }
                if let Some(value) = hunk_object.remove(alias) {
                    hunk_object.insert(canonical.to_string(), value);
                    repairs.push(ToolInputRepair {
                        path: canonical_path,
                        repair_kind: RepairKind::RenameKnownAlias,
                        reason: format!(
                            "Renamed the known apply_patch field alias {alias} to {canonical}."
                        ),
                        original_value_summary: "<string omitted>".to_string(),
                        final_value_summary: "<string omitted>".to_string(),
                    });
                }
            }
        }
    }
}

/// Apply structural repairs in the required global order:
/// 1. optional null -> omit
/// 2. JSON array string -> parse
/// 3. singleton placeholder object -> unwrap (schema-proven only)
/// 4. bare string -> wrap as single-element array
/// 5. degenerate markdown path link -> unwrap (path fields only)
fn apply_shape_repairs(
    issues: &[ValidationIssue],
    args: &mut BTreeMap<String, Value>,
    definition: &ToolDefinition,
    repairs: &mut Vec<ToolInputRepair>,
) {
    let schema = &definition.input_schema;

    // Lossless representation fix: 300.0 (JSON floating-point) -> 300
    // (JSON integer). Do not round fractional values, clamp out-of-range
    // values, or alter arbitrary numeric fields.
    for issue in issues {
        if issue.kind != IssueKind::TypeMismatch || issue.expected != "integer" {
            continue;
        }
        let Some(property) = schema.properties.get(&issue.path) else {
            continue;
        };
        let Some(Value::Number(original)) = args.get(&issue.path) else {
            continue;
        };
        let Some(number) = original.as_f64() else { continue };
        // Restrict conversions to exactly representable JSON-safe integers.
        if !number.is_finite() || number.fract() != 0.0
            || number.abs() > 9_007_199_254_740_991.0
            || property.minimum.is_some_and(|min| number < min as f64)
            || property.maximum.is_some_and(|max| number > max as f64)
        {
            continue;
        }
        let final_value = json!(number as i64);
        let original_summary = summarize_value(&issue.path, &Value::Number(original.clone()));
        let final_summary = summarize_value(&issue.path, &final_value);
        args.insert(issue.path.clone(), final_value);
        repairs.push(ToolInputRepair {
            path: issue.path.clone(),
            repair_kind: RepairKind::NormalizeIntegralNumber,
            reason: "Converted an exact whole-number JSON float into integer form.".to_string(),
            original_value_summary: original_summary,
            final_value_summary: final_summary,
        });
    }

    // 1. optional null -> omit
    for issue in issues {
        if issue.kind != IssueKind::TypeMismatch {
            continue;
        }
        let Some(value) = args.get(&issue.path) else {
            continue;
        };
        if !value.is_null() {
            continue;
        }
        // Never omit a required field; required-null stays an error.
        if schema.required.iter().any(|name| name == &issue.path) {
            continue;
        }
        let original = summarize_value(&issue.path, value);
        args.remove(&issue.path);
        repairs.push(ToolInputRepair {
            path: issue.path.clone(),
            repair_kind: RepairKind::OmitOptionalNull,
            reason: "Optional field was null; omitted so the schema default applies.".to_string(),
            original_value_summary: original,
            final_value_summary: "(omitted)".to_string(),
        });
    }

    // 2-4. array-shaped repairs (parse string array, unwrap singleton object,
    // wrap bare string). Only at array-typed issue paths.
    for issue in issues {
        if issue.kind != IssueKind::TypeMismatch {
            continue;
        }
        let Some(property) = schema.properties.get(&issue.path) else {
            continue;
        };
        if property.property_type != "array" {
            continue;
        }
        let Some(value) = args.get(&issue.path).cloned() else {
            continue;
        };
        match &value {
            // 2. JSON array encoded as a string -> parse the real array.
            Value::String(text) => {
                if let Some(parsed) = parse_json_array_string(text) {
                    let original = summarize_value(&issue.path, &value);
                    let final_summary = summarize_value(&issue.path, &parsed);
                    args.insert(issue.path.clone(), parsed);
                    repairs.push(ToolInputRepair {
                        path: issue.path.clone(),
                        repair_kind: RepairKind::ParseJsonArrayString,
                        reason:
                            "Argument was a JSON array encoded as a string; parsed to a real array."
                                .to_string(),
                        original_value_summary: original,
                        final_value_summary: final_summary,
                    });
                } else {
                    // 4. bare string -> single-element array.
                    let original = summarize_value(&issue.path, &value);
                    let wrapped = Value::Array(vec![value.clone()]);
                    let final_summary = summarize_value(&issue.path, &wrapped);
                    args.insert(issue.path.clone(), wrapped);
                    repairs.push(ToolInputRepair {
                        path: issue.path.clone(),
                        repair_kind: RepairKind::WrapBareStringAsArray,
                        reason: "Argument was a bare string where an array is expected; wrapped as a single-element array.".to_string(),
                        original_value_summary: original,
                        final_value_summary: final_summary,
                    });
                }
            }
            // 3. singleton placeholder object -> unwrap, only when unambiguous.
            Value::Object(object) => {
                if let Some(unwrapped) = unwrap_singleton_placeholder_object(object) {
                    let original = summarize_value(&issue.path, &value);
                    let final_summary = summarize_value(&issue.path, &unwrapped);
                    args.insert(issue.path.clone(), unwrapped);
                    repairs.push(ToolInputRepair {
                        path: issue.path.clone(),
                        repair_kind: RepairKind::UnwrapSingletonPlaceholderObject,
                        reason: "Argument was a singleton placeholder object where an array is expected; unwrapped to the array.".to_string(),
                        original_value_summary: original,
                        final_value_summary: final_summary,
                    });
                }
            }
            _ => {}
        }
    }

    // 5. degenerate markdown path link -> plain path (path fields only).
    for issue in issues {
        if issue.kind != IssueKind::DegenerateMarkdownPath {
            continue;
        }
        let Some(Value::String(text)) = args.get(&issue.path) else {
            continue;
        };
        let Some(plain) = unwrap_degenerate_markdown_path_link(text) else {
            continue;
        };
        let original = summarize_value(&issue.path, &Value::String(text.clone()));
        let final_value = Value::String(plain);
        let final_summary = summarize_value(&issue.path, &final_value);
        args.insert(issue.path.clone(), final_value);
        repairs.push(ToolInputRepair {
            path: issue.path.clone(),
            repair_kind: RepairKind::UnwrapDegenerateMarkdownPathLink,
            reason:
                "Path field contained a degenerate markdown auto-link; unwrapped to the plain path."
                    .to_string(),
            original_value_summary: original,
            final_value_summary: final_summary,
        });
    }
}

/// Parse a string that *is* a JSON array literal into that array. Returns `None`
/// for anything that is not a JSON array (so callers can fall back to wrapping).
fn parse_json_array_string(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if !trimmed.starts_with('[') {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value @ Value::Array(_)) => Some(value),
        _ => None,
    }
}

/// Unwrap a singleton placeholder object into the array it clearly intends.
/// Only repairs the unambiguous single-key case; multi-key or nested-object
/// wrappers are left untouched (the caller then reports an unrepairable error).
fn unwrap_singleton_placeholder_object(object: &serde_json::Map<String, Value>) -> Option<Value> {
    if object.len() != 1 {
        return None;
    }
    let (_, inner) = object.iter().next()?;
    match inner {
        Value::Array(_) => Some(inner.clone()),
        Value::String(_) | Value::Number(_) | Value::Bool(_) => {
            Some(Value::Array(vec![inner.clone()]))
        }
        // Nested objects / nulls are ambiguous: do not guess.
        _ => None,
    }
}

fn strip_protocol(url: &str) -> &str {
    for protocol in ["https://", "http://", "file://"] {
        if let Some(rest) = url.strip_prefix(protocol) {
            return rest;
        }
    }
    url
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Repair a single degenerate markdown auto-link embedded in a path string.
///
/// A degenerate link is `[text](url)` where `text` equals the basename of `url`
/// after stripping a harmless protocol artifact (e.g. `notes.md` /
/// `http://notes.md`). Real markdown links such as `[click](https://x.com)` —
/// where the text does not match the URL basename — are left untouched.
fn unwrap_degenerate_markdown_path_link(value: &str) -> Option<String> {
    let open_bracket = value.find('[')?;
    let close_bracket_rel = value[open_bracket..].find("](")?;
    let close_bracket = open_bracket + close_bracket_rel;
    let text = &value[open_bracket + 1..close_bracket];
    let url_start = close_bracket + 2;
    let close_paren_rel = value[url_start..].find(')')?;
    let url = &value[url_start..url_start + close_paren_rel];

    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    let stripped = strip_protocol(url);
    if basename(stripped) != text {
        return None;
    }

    let prefix = &value[..open_bracket];
    let suffix = &value[url_start + close_paren_rel + 1..];
    let repaired = format!("{prefix}{text}{suffix}");
    // The repaired value must be a plain path with no markdown remnants.
    if repaired.contains("](") || repaired.contains('[') || repaired.contains(']') {
        return None;
    }
    if repaired == value {
        return None;
    }
    Some(repaired)
}

/// Apply safe relational defaults for read-range tools. A relational invariant
/// (one range bound provided without the other) cannot be expressed structurally,
/// so it is handled here — transparently, with a model-readable note, and only
/// for read tools. Never broadened to write/edit tools.
fn apply_relational_defaults(
    tool_name: &str,
    args: &mut BTreeMap<String, Value>,
    repairs: &mut Vec<ToolInputRepair>,
    notes: &mut Vec<String>,
) {
    if !matches!(tool_name, "read_file_range" | "read_large_file_range") {
        return;
    }
    let start = args.get("startLine").and_then(as_int);
    let end = args.get("endLine").and_then(as_int);

    match (start, end) {
        (Some(start_line), None) => {
            let end_line = start_line.saturating_add(RELATIONAL_RANGE_WINDOW);
            args.insert("endLine".to_string(), json!(end_line));
            repairs.push(ToolInputRepair {
                path: "endLine".to_string(),
                repair_kind: RepairKind::RelationalDefault,
                reason: format!(
                    "endLine missing; defaulted to startLine + {RELATIONAL_RANGE_WINDOW}."
                ),
                original_value_summary: "(absent)".to_string(),
                final_value_summary: end_line.to_string(),
            });
            notes.push(format!(
                "Note: startLine was provided without endLine, so endLine defaulted to {end_line} (startLine + {RELATIONAL_RANGE_WINDOW}). To change the range, retry with both startLine and endLine."
            ));
        }
        (None, Some(_)) => {
            args.insert("startLine".to_string(), json!(1));
            repairs.push(ToolInputRepair {
                path: "startLine".to_string(),
                repair_kind: RepairKind::RelationalDefault,
                reason: "startLine missing; defaulted to 1.".to_string(),
                original_value_summary: "(absent)".to_string(),
                final_value_summary: "1".to_string(),
            });
            notes.push(
                "Note: endLine was provided without startLine, so startLine defaulted to 1. To change the range, retry with both startLine and endLine.".to_string(),
            );
        }
        _ => {}
    }
}

/// Build the compact, model-readable retry message used when repair fails. This
/// is deliberately *not* a raw serde/validator blob — those stay in telemetry.
pub fn model_readable_failure(tool_name: &str, issues: &[ValidationIssue]) -> String {
    let mut lines = vec![format!("Tool input invalid for {tool_name}.")];
    lines.push("Invalid fields:".to_string());
    for issue in issues {
        match issue.kind {
            IssueKind::MissingRequired => {
                lines.push(format!("- {}: required field is missing", issue.path));
            }
            IssueKind::DegenerateMarkdownPath => {
                lines.push(format!(
                    "- {}: path must be a plain string, not a markdown link",
                    issue.path
                ));
            }
            IssueKind::TypeMismatch => {
                lines.push(format!(
                    "- {}: expected {}, received {}",
                    issue.path, issue.expected, issue.actual
                ));
            }
            IssueKind::OutOfRange => {
                lines.push(format!("- {}: expected {}, received {}", issue.path, issue.expected, issue.actual));
            }
        }
    }
    lines.push("Possible correction:".to_string());
    for issue in issues {
        lines.push(format!("- {}", correction_hint(issue)));
    }
    lines.push("Retry the same tool call with corrected JSON.".to_string());
    lines.join("\n")
}

fn correction_hint(issue: &ValidationIssue) -> String {
    match issue.kind {
        IssueKind::MissingRequired => {
            format!("include the required field \"{}\".", issue.path)
        }
        IssueKind::DegenerateMarkdownPath => {
            format!("send \"{}\" as a plain path with no markdown.", issue.path)
        }
        IssueKind::TypeMismatch => match issue.expected.as_str() {
            "array" => format!("send \"{}\" as a JSON array, e.g. [\"value\"].", issue.path),
            "string" => format!("send \"{}\" as a JSON string.", issue.path),
            "number" => format!("send \"{}\" as a JSON number.", issue.path),
            "integer" => format!("send \"{}\" as a JSON integer without a fractional part.", issue.path),
            "boolean" => format!("send \"{}\" as true or false.", issue.path),
            "object" => format!("send \"{}\" as a JSON object.", issue.path),
            other => format!("send \"{}\" as a {other}.", issue.path),
        },
        IssueKind::OutOfRange => format!("send \"{}\" within the declared numeric range.", issue.path),
    }
}

/// Recovery guidance returned to the model when `run_command` is denied, blocked,
/// waiting, or otherwise unavailable due to permission policy. Blocked shell does
/// not mean the task is impossible: native tools can usually continue. This is
/// *guidance only* — it never auto-executes a native replacement and never
/// reintroduces Router->Redirect semantic mappings.
pub fn shell_blocked_recovery_guidance(command: Option<&str>) -> String {
    let mut message = String::from(
        "Shell command was not available for this step. Continue using native tools instead. \
Prefer read_file, list_directory, and search_files for repository inspection. \
Do not stop the task unless the required files cannot be accessed with native tools.",
    );
    if command.is_some_and(command_resembles_file_inspection) {
        message.push_str(
            "\nFor file reading, use read_file.\nFor directory listing, use list_directory.\nFor repository text search, use search_files.",
        );
    }
    message
}

fn command_resembles_file_inspection(command: &str) -> bool {
    let first = command
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches("./");
    // Strip a leading path so `/bin/cat` / `C:\\Windows\\type` still match.
    let executable = basename(first).to_ascii_lowercase();
    matches!(
        executable.as_str(),
        "cat"
            | "less"
            | "more"
            | "head"
            | "tail"
            | "type"
            | "ls"
            | "dir"
            | "tree"
            | "grep"
            | "rg"
            | "find"
            | "findstr"
            | "ag"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::registry;

    fn definition(name: &str) -> ToolDefinition {
        registry()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("missing tool definition for {name}"))
    }

    fn args(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        let mut args = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect::<BTreeMap<_, _>>();
        args.entry(crate::tools::AGENT_INTENT_PROPERTY.to_string())
            .or_insert_with(|| json!("Run the requested tool operation."));
        args
    }

    #[test]
    fn valid_input_is_not_mutated() {
        let mut input = args(&[("path", json!("src/main.rs"))]);
        let before = input.clone();
        let outcome = repair_tool_call("read_file", &mut input, &definition("read_file"));
        assert!(matches!(outcome, RepairOutcome::Valid));
        assert_eq!(input, before, "valid args must be left untouched");
    }

    #[test]
    fn gramm_y_incident_repairs_exact_timeout_float_before_execution() {
        for seconds in [30.0, 300.0] {
            let mut input = args(&[
                ("command", json!("bun install --ignore-scripts")),
                ("foreground_timeout_seconds", json!(seconds)),
            ]);
            let definition = definition("run_command");
            assert!(collect_issues(&input, &definition).iter().any(|issue|
                issue.path == "foreground_timeout_seconds" && issue.kind == IssueKind::TypeMismatch));
            match repair_tool_call("run_command", &mut input, &definition) {
                RepairOutcome::Repaired(report) => {
                    assert!(report.repairs.iter().any(|repair|
                        repair.path == "foreground_timeout_seconds"
                            && repair.repair_kind == RepairKind::NormalizeIntegralNumber));
                    assert_eq!(input["foreground_timeout_seconds"], json!(seconds as i64));
                    assert!(collect_issues(&input, &definition).is_empty());
                }
                other => panic!("expected exact integer repair: {other:?}"),
            }
        }
    }

    #[test]
    fn command_timeout_never_rounds_clamps_or_silently_accepts_invalid_values() {
        for value in [json!(30.5), json!(0), json!(601), json!("300")] {
            let mut input = args(&[("command", json!("bun --version")),
                ("foreground_timeout_seconds", value.clone())]);
            let result = repair_tool_call("run_command", &mut input, &definition("run_command"));
            assert!(matches!(result, RepairOutcome::Unrepairable { .. }), "accepted {value}");
            assert_eq!(input["foreground_timeout_seconds"], value);
        }
    }

    #[test]
    fn optional_null_field_is_omitted_only_when_optional() {
        // run_command.cwd is optional; null -> omitted.
        let mut input = args(&[("command", json!("ls")), ("cwd", Value::Null)]);
        let outcome = repair_tool_call("run_command", &mut input, &definition("run_command"));
        match outcome {
            RepairOutcome::Repaired(report) => {
                assert!(!input.contains_key("cwd"), "optional null must be omitted");
                assert!(report
                    .repairs
                    .iter()
                    .any(|r| r.repair_kind == RepairKind::OmitOptionalNull && r.path == "cwd"));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn required_null_is_not_repaired() {
        // read_file.path is required; null must NOT be omitted or coerced.
        let mut input = args(&[("path", Value::Null)]);
        let outcome = repair_tool_call("read_file", &mut input, &definition("read_file"));
        match outcome {
            RepairOutcome::Unrepairable { issues, .. } => {
                assert!(
                    input.contains_key("path"),
                    "required null must not be omitted"
                );
                assert!(issues.iter().any(|issue| issue.path == "path"));
            }
            other => panic!("expected unrepairable, got {other:?}"),
        }
    }

    #[test]
    fn json_array_string_parses_before_bare_string_wrapping() {
        // knowledge_write.edges is the array field. A JSON-array-encoded string
        // must parse to the real array, NOT be wrapped as ["[...]"].
        let mut input = args(&[
            ("nodeId", json!("n1")),
            ("type", json!("note")),
            ("title", json!("t")),
            ("summary", json!("s")),
            ("content", json!("c")),
            ("edges", json!("[\"a\",\"b\"]")),
        ]);
        let outcome = repair_tool_call(
            "knowledge_write",
            &mut input,
            &definition("knowledge_write"),
        );
        match outcome {
            RepairOutcome::Repaired(report) => {
                assert_eq!(input.get("edges"), Some(&json!(["a", "b"])));
                assert!(report.repairs.iter().any(|r| r.repair_kind
                    == RepairKind::ParseJsonArrayString
                    && r.path == "edges"));
                assert!(!report
                    .repairs
                    .iter()
                    .any(|r| r.repair_kind == RepairKind::WrapBareStringAsArray));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn bare_string_wraps_only_for_array_fields() {
        // A non-JSON-array string on an array field is wrapped.
        let mut input = args(&[
            ("nodeId", json!("n1")),
            ("type", json!("note")),
            ("title", json!("t")),
            ("summary", json!("s")),
            ("content", json!("c")),
            ("edges", json!("just-one")),
        ]);
        let outcome = repair_tool_call(
            "knowledge_write",
            &mut input,
            &definition("knowledge_write"),
        );
        match outcome {
            RepairOutcome::Repaired(_) => {
                assert_eq!(input.get("edges"), Some(&json!(["just-one"])));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn bare_string_on_string_field_is_not_wrapped() {
        // read_file.path is a string field: a string is valid, never wrapped.
        let mut input = args(&[("path", json!("src/main.rs"))]);
        let outcome = repair_tool_call("read_file", &mut input, &definition("read_file"));
        assert!(matches!(outcome, RepairOutcome::Valid));
        assert_eq!(input.get("path"), Some(&json!("src/main.rs")));
    }

    #[test]
    fn singleton_placeholder_object_repairs_only_when_unambiguous() {
        let mut input = args(&[
            ("nodeId", json!("n1")),
            ("type", json!("note")),
            ("title", json!("t")),
            ("summary", json!("s")),
            ("content", json!("c")),
            ("edges", json!({ "items": ["a", "b"] })),
        ]);
        let outcome = repair_tool_call(
            "knowledge_write",
            &mut input,
            &definition("knowledge_write"),
        );
        match outcome {
            RepairOutcome::Repaired(report) => {
                assert_eq!(input.get("edges"), Some(&json!(["a", "b"])));
                assert!(report
                    .repairs
                    .iter()
                    .any(|r| r.repair_kind == RepairKind::UnwrapSingletonPlaceholderObject));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn singleton_scalar_object_wraps_to_single_element_array() {
        let mut input = args(&[
            ("nodeId", json!("n1")),
            ("type", json!("note")),
            ("title", json!("t")),
            ("summary", json!("s")),
            ("content", json!("c")),
            ("edges", json!({ "value": "a" })),
        ]);
        let outcome = repair_tool_call(
            "knowledge_write",
            &mut input,
            &definition("knowledge_write"),
        );
        assert!(matches!(outcome, RepairOutcome::Repaired(_)));
        assert_eq!(input.get("edges"), Some(&json!(["a"])));
    }

    #[test]
    fn ambiguous_object_does_not_repair() {
        // Multi-key object: ambiguous mapping -> not repaired.
        let mut input = args(&[
            ("nodeId", json!("n1")),
            ("type", json!("note")),
            ("title", json!("t")),
            ("summary", json!("s")),
            ("content", json!("c")),
            ("edges", json!({ "a": 1, "b": 2 })),
        ]);
        let outcome = repair_tool_call(
            "knowledge_write",
            &mut input,
            &definition("knowledge_write"),
        );
        match outcome {
            RepairOutcome::Unrepairable { issues, .. } => {
                assert!(input.get("edges").unwrap().is_object());
                assert!(issues.iter().any(|issue| issue.path == "edges"));
            }
            other => panic!("expected unrepairable, got {other:?}"),
        }
    }

    #[test]
    fn path_markdown_auto_link_unwraps_only_degenerate_path_case() {
        let mut input = args(&[("path", json!("/Users/x/proj/[notes.md](http://notes.md)"))]);
        let outcome = repair_tool_call("read_file", &mut input, &definition("read_file"));
        match outcome {
            RepairOutcome::Repaired(report) => {
                assert_eq!(input.get("path"), Some(&json!("/Users/x/proj/notes.md")));
                assert!(report
                    .repairs
                    .iter()
                    .any(|r| r.repair_kind == RepairKind::UnwrapDegenerateMarkdownPathLink));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn real_markdown_link_in_path_is_not_touched() {
        // A genuine link whose text != url basename is not a degenerate path.
        let mut input = args(&[("path", json!("[click](https://x.com)"))]);
        let outcome = repair_tool_call("read_file", &mut input, &definition("read_file"));
        assert!(matches!(outcome, RepairOutcome::Valid));
        assert_eq!(input.get("path"), Some(&json!("[click](https://x.com)")));
    }

    #[test]
    fn real_markdown_link_in_content_is_not_touched() {
        // content is not a path field: even a degenerate-looking link stays.
        let mut input = args(&[
            ("path", json!("notes.md")),
            (
                "content",
                json!("see [notes.md](http://notes.md) for details"),
            ),
        ]);
        let outcome = repair_tool_call("write_file", &mut input, &definition("write_file"));
        assert!(matches!(outcome, RepairOutcome::Valid));
        assert_eq!(
            input.get("content"),
            Some(&json!("see [notes.md](http://notes.md) for details"))
        );
    }

    #[test]
    fn write_file_content_is_never_repaired_as_json_or_markdown() {
        // content that *looks* like a JSON array string stays a string.
        let mut input = args(&[
            ("path", json!("data.json")),
            ("content", json!("[\"a\",\"b\"]")),
        ]);
        let outcome = repair_tool_call("write_file", &mut input, &definition("write_file"));
        assert!(matches!(outcome, RepairOutcome::Valid));
        assert_eq!(input.get("content"), Some(&json!("[\"a\",\"b\"]")));
    }

    #[test]
    fn edit_file_old_new_strings_are_never_repaired() {
        let mut input = args(&[
            ("path", json!("a.rs")),
            ("old_string", json!("[\"x\"]")),
            ("new_string", json!("[notes.md](http://notes.md)")),
            ("baseToken", json!("base:fixture")),
        ]);
        let before = input.clone();
        let outcome = repair_tool_call("edit_file", &mut input, &definition("edit_file"));
        assert!(matches!(outcome, RepairOutcome::Valid));
        assert_eq!(input, before, "edit_file old/new strings must be untouched");
    }

    #[test]
    fn apply_patch_repairs_single_patch_and_known_hunk_aliases() {
        let mut input = args(&[(
            "patches",
            json!({
                "path": "src/a.rs",
                "baseToken": "base:fixture",
                "hunks": {
                    "old_string": "before",
                    "new_string": "after"
                }
            }),
        )]);

        let outcome = repair_tool_call("apply_patch", &mut input, &definition("apply_patch"));
        let RepairOutcome::Repaired(report) = outcome else {
            panic!("expected repaired apply_patch");
        };
        assert_eq!(input["patches"][0]["path"], "src/a.rs");
        assert_eq!(input["patches"][0]["baseToken"], "base:fixture");
        assert_eq!(input["patches"][0]["hunks"][0]["oldText"], "before");
        assert_eq!(input["patches"][0]["hunks"][0]["newText"], "after");
        assert!(report
            .repairs
            .iter()
            .any(|repair| repair.repair_kind == RepairKind::WrapSingleObjectAsArray));
        assert!(report
            .repairs
            .iter()
            .any(|repair| repair.repair_kind == RepairKind::RenameKnownAlias));
    }

    #[test]
    fn apply_patch_unwraps_redundant_patches_wrapper() {
        let mut input = args(&[(
            "patches",
            json!({
                "patches": [{
                    "path": "src/a.rs",
                    "baseToken": "base:fixture",
                    "hunks": [{ "oldText": "before", "newText": "after" }]
                }]
            }),
        )]);

        let outcome = repair_tool_call("apply_patch", &mut input, &definition("apply_patch"));
        let RepairOutcome::Repaired(report) = outcome else {
            panic!("expected redundant wrapper repair");
        };
        assert_eq!(input["patches"][0]["path"], "src/a.rs");
        assert!(report
            .repairs
            .iter()
            .any(|repair| repair.repair_kind == RepairKind::UnwrapRedundantArrayWrapper));
    }

    #[test]
    fn apply_patch_missing_edit_content_is_not_invented() {
        let mut input = args(&[(
            "patches",
            json!([{
                "path": "src/a.rs",
                "baseToken": "base:fixture",
                "hunks": [{ "newText": "after" }]
            }]),
        )]);

        let outcome = repair_tool_call("apply_patch", &mut input, &definition("apply_patch"));
        let RepairOutcome::Unrepairable { issues } = outcome else {
            panic!("missing oldText must stay unrepairable");
        };
        assert!(issues.iter().any(|issue| {
            issue.path == "patches[0].hunks[0].oldText"
                && issue.kind == IssueKind::MissingRequired
        }));
        assert!(input["patches"][0]["hunks"][0].get("oldText").is_none());
        let message = model_readable_failure("apply_patch", &issues);
        assert!(message.contains("patches[0].hunks[0].oldText"));
    }

    #[test]
    fn read_range_relational_default_is_surfaced_as_non_error_note() {
        // read_large_file_range: startLine without endLine -> endLine defaulted.
        let mut input = args(&[("path", json!("big.log")), ("startLine", json!(10))]);
        let outcome = repair_tool_call(
            "read_large_file_range",
            &mut input,
            &definition("read_large_file_range"),
        );
        match outcome {
            RepairOutcome::Repaired(report) => {
                assert_eq!(input.get("endLine"), Some(&json!(210)));
                assert!(report
                    .repairs
                    .iter()
                    .any(|r| r.repair_kind == RepairKind::RelationalDefault));
                assert_eq!(report.notes.len(), 1);
                let note = &report.notes[0];
                assert!(!note.starts_with("ERROR"), "note must not be error-styled");
                assert!(note.contains("endLine defaulted"));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn read_file_range_missing_required_bound_is_filled_by_relational_default() {
        // read_file_range requires startLine AND endLine; providing only one
        // is resolved by the relational default rather than rejected.
        let mut input = args(&[("path", json!("a.rs")), ("startLine", json!(5))]);
        let outcome = repair_tool_call(
            "read_file_range",
            &mut input,
            &definition("read_file_range"),
        );
        match outcome {
            RepairOutcome::Repaired(_) => {
                assert_eq!(input.get("endLine"), Some(&json!(205)));
            }
            other => panic!("expected repaired, got {other:?}"),
        }
    }

    #[test]
    fn blocked_shell_returns_native_tool_recovery_guidance() {
        let generic = shell_blocked_recovery_guidance(None);
        assert!(generic.contains("Continue using native tools"));
        assert!(generic.contains("read_file"));

        let file_like = shell_blocked_recovery_guidance(Some("cat src/main.rs"));
        assert!(file_like.contains("For file reading, use read_file."));
        assert!(file_like.contains("For directory listing, use list_directory."));

        let non_file = shell_blocked_recovery_guidance(Some("python build.py"));
        assert!(!non_file.contains("For file reading, use read_file."));
    }

    #[test]
    fn powershell_rejects_posix_file_discovery_before_execution() {
        let command = r#"pwd && find . -maxdepth 2 -type f \( -name 'package.json' \)"#;
        let rejection = validate_run_command_semantics(command, "powershell").expect("must reject");

        assert_eq!(rejection.original_command, command);
        assert_eq!(rejection.active_runtime, "powershell");
        assert!(rejection.reason.contains("POSIX/Bash syntax"));
        assert!(rejection.expected_correction.contains("list_directory"));
        assert!(rejection.expected_correction.contains("search_files"));
        // Post-Flint steering: the correction must point at the flint lane
        // and never suggest translating the command into PowerShell dialect.
        assert!(rejection.expected_correction.contains("\"flint\""));
        assert!(!rejection.expected_correction.contains("PowerShell-compatible"));
        assert!(rejection
            .message()
            .contains("The requested run_command was not executed."));
    }

    #[test]
    fn grep_native_steer_requires_faithful_semantics() {
        let basic = validate_run_command_semantics("grep -rn pattern .", "powershell")
            .expect("PowerShell lane must redirect POSIX grep");
        assert!(basic
            .native_tool_alternatives
            .contains(&"search_files".to_string()));

        for command in [
            "grep -C 5 pattern file",
            "grep -B 2 pattern file",
            "grep -nA3 pattern file",
            "grep --include='*.rs' -rn pattern .",
            "grep -o pattern file",
            "grep -rn pattern . | wc -l",
        ] {
            let rejection = validate_run_command_semantics(command, "powershell")
                .expect("PowerShell lane must redirect POSIX grep");
            assert!(rejection.expected_correction.contains("\"flint\""));
            assert!(
                !rejection
                    .native_tool_alternatives
                    .contains(&"search_files".to_string()),
                "search_files cannot preserve semantics for: {command}"
            );
            assert!(
                validate_run_command_semantics(command, "flint").is_none(),
                "current Flint must accept: {command}"
            );
        }
    }

    #[test]
    fn supported_find_expressions_are_kept_in_flint() {
        let command = "find . -type f -mtime -7 -o -path '*/generated/*' -print";
        assert!(validate_run_command_semantics(command, "flint").is_none());
        let rejection = validate_run_command_semantics(command, "powershell")
            .expect("PowerShell lane must redirect POSIX find");
        assert!(rejection.expected_correction.contains("\"flint\""));
        assert!(rejection.native_tool_alternatives.is_empty());
    }

    #[test]
    fn powershell_parameters_are_not_posix_predicates() {
        // Regression (2026-07-09): `Get-ChildItem -Name`/`New-Item -Type` are
        // valid PowerShell; the bare ` -name `/` -type ` substrings must not
        // classify them as POSIX. (They may still be redirected to native
        // tools by the file-inspection policy — but never as "Bash syntax".)
        for command in [
            r"Get-ChildItem -Name src-tauri\src\boot*.rs -ErrorAction SilentlyContinue",
            "New-Item -Type Directory build-output",
            "Get-ChildItem -Name src -Filter *.rs; Select-String -Path package.json -Pattern test",
        ] {
            if let Some(rejection) = validate_run_command_semantics(command, "powershell") {
                assert!(
                    !rejection.reason.contains("POSIX/Bash syntax"),
                    "falsely classified as POSIX: {command}"
                );
            }
        }
        // The real thing must still be caught.
        let posix = validate_run_command_semantics("find . -name '*.rs' -type f", "powershell")
            .expect("find -name must be rejected");
        assert!(posix.reason.contains("POSIX/Bash syntax"));
    }

    #[test]
    fn powershell_rejects_unsupported_get_child_item_max_depth() {
        let rejection = validate_run_command_semantics(
            "Get-ChildItem -Recurse -MaxDepth 2 -File",
            "powershell",
        )
        .expect("must reject");

        assert!(rejection.reason.contains("Get-ChildItem -MaxDepth"));
        assert!(rejection
            .expected_correction
            .contains("does not use -MaxDepth"));
    }

    #[test]
    fn powershell_recommends_native_tools_for_obvious_file_inspection() {
        let rejection = validate_run_command_semantics("dir src", "powershell").expect("reject");

        assert!(rejection.reason.contains("native tools"));
        assert!(rejection
            .native_tool_alternatives
            .contains(&"list_directory".to_string()));
    }

    #[test]
    fn powershell_recommends_native_git_tools_for_read_only_git_inspection() {
        for (command, expected) in [
            ("git status", "git_status"),
            ("git diff", "git_diff"),
            ("git branch", "git_branches"),
        ] {
            let rejection = validate_run_command_semantics(command, "powershell").expect("reject");

            assert!(rejection.reason.contains("native tools"));
            assert_eq!(rejection.original_command, command);
            assert!(rejection
                .native_tool_alternatives
                .contains(&expected.to_string()));
            assert!(rejection.message().contains("not executed"));
        }
    }

    #[test]
    fn powershell_aliases_require_exact_command_prefixes() {
        assert!(validate_run_command_semantics("gc src/main.rs", "powershell").is_some());
        assert!(validate_run_command_semantics("gc.exe src/main.rs", "powershell").is_some());
        assert!(validate_run_command_semantics("gcov src/main.rs", "powershell").is_none());
        assert!(validate_run_command_semantics("gcloud config list", "powershell").is_none());
    }

    #[test]
    fn valid_powershell_command_is_not_semantically_rejected() {
        assert!(validate_run_command_semantics("Get-Location", "powershell").is_none());
    }

    #[test]
    fn model_readable_failure_is_not_a_raw_validator_blob() {
        let mut input = args(&[
            ("nodeId", json!("n1")),
            ("type", json!("note")),
            ("title", json!("t")),
            ("summary", json!("s")),
            ("content", json!("c")),
            ("edges", json!({ "a": 1, "b": 2 })),
        ]);
        let outcome = repair_tool_call(
            "knowledge_write",
            &mut input,
            &definition("knowledge_write"),
        );
        let RepairOutcome::Unrepairable { issues, .. } = outcome else {
            panic!("expected unrepairable");
        };
        let message = model_readable_failure("knowledge_write", &issues);
        assert!(message.contains("Tool input invalid for knowledge_write."));
        assert!(message.contains("Invalid fields:"));
        assert!(message.contains("Possible correction:"));
        assert!(message.contains("Retry the same tool call with corrected JSON."));
        // Must not leak raw serde/validator internals.
        assert!(!message.to_lowercase().contains("serde"));
        assert!(!message.contains("BTreeMap"));
    }

    #[test]
    fn telemetry_is_redacted_and_truncated() {
        // A repaired command with a long, sensitive value: telemetry must not
        // carry the raw value and summaries must be bounded.
        let long_command = "x".repeat(5_000);
        let mut input = args(&[("command", json!(long_command)), ("cwd", Value::Null)]);
        let outcome = repair_tool_call("run_command", &mut input, &definition("run_command"));
        let RepairOutcome::Repaired(report) = outcome else {
            panic!("expected repaired");
        };
        // Sensitive arg never appears verbatim in the redacted summary.
        assert!(!report.original_args_summary.contains(&"x".repeat(200)));
        assert!(report.original_args_summary.chars().count() <= SUMMARY_MAX_CHARS + 1);
        let telemetry = report.redacted_telemetry();
        let serialized = serde_json::to_string(&telemetry).unwrap();
        assert!(!serialized.contains(&"x".repeat(200)));
        assert!(serialized.contains("repairCount"));
    }
}
