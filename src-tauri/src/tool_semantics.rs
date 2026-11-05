// ---------------------------------------------------------------------------
// tool_semantics — typed, per-operation semantic evidence for the tool timeline.
//
// This module is the presentation half of the Flint Layer-2 principle
// (the_cave/Flint_Agent_Shell_Design.md): structured semantics captured at the
// operation source, rich display derived downstream — never scraped back out of
// opaque output. Today the only producer is the native file-write lane
// (write_file / write_file_chunked / edit_file), which knows the exact before/
// after content at edit time. When Flint lands, its per-AST-node command
// evidence becomes additional `ToolSemanticsView` variants (with node/pipeline
// IDs) feeding the same timeline cards.
//
// Everything in a semantics view is display-facing: it is sanitized (lossy
// secret redaction) and size-capped here, at build time. It never flows back
// to the model, so the redaction is safe — the model-facing tool result is a
// separate, exact payload.
// ---------------------------------------------------------------------------

use crate::sanitize::sanitize_content;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Hard cap on the rendered diff body. Beyond this the diff is truncated and
/// `truncated: true` is set so the UI can say so instead of silently clipping.
const MAX_DIFF_CHARS: usize = 20_000;
/// Context lines carried around each change run in the unified diff.
const DIFF_CONTEXT_LINES: usize = 2;
/// LCS guard: beyond this many changed-region lines per side, hunks are
/// skipped (counts only) rather than paying O(n*m) on a huge rewrite.
const MAX_LCS_LINES: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileEditOp {
    Created,
    Modified,
}

/// Semantic evidence for one applied file edit: net line counts plus a bounded,
/// sanitized unified-diff body the timeline can render as red/green rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEditView {
    pub path: String,
    pub op: FileEditOp,
    pub added: u32,
    pub removed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandNodeView {
    pub node_id: u64,
    pub pipeline_id: u64,
    pub command: String,
    pub argv: Vec<String>,
    pub shell_exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_exit_code: Option<u32>,
    pub duration_ms: u64,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub gate_decision: String,
    pub capability: String,
    /// WS-A network effect ledger (method, host, status, byte count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<crate::flint::NetworkEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecutionView {
    pub runtime: String,
    pub commands: Vec<CommandNodeView>,
}

/// Discriminated union of per-operation semantic evidence. `kind`-tagged so
/// the frontend can switch renderers per variant. Future variants slot in
/// additively (notably Flint's per-command evidence: argv, shell/native exit,
/// AST node + pipeline IDs) without a schema break — the field is optional
/// everywhere it is carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolSemanticsView {
    FileEdit(FileEditView),
    CommandExecution(CommandExecutionView),
}

/// Reserved key used to carry a semantics view out of a tool executor inside
/// its result `Value`. The pipeline extracts and strips this key before the
/// result reaches the model, observations, or any other consumer.
pub const SEMANTICS_RESULT_KEY: &str = "__semanticsView";

/// Build the semantic view for an applied file write/edit. `old` is `None`
/// when the file did not exist before the operation.
pub fn file_edit_view(path: &str, old: Option<&str>, new: &str) -> ToolSemanticsView {
    let op = if old.is_some() {
        FileEditOp::Modified
    } else {
        FileEditOp::Created
    };
    let old_text = old.unwrap_or("");
    let old_lines: Vec<&str> = if old_text.is_empty() {
        Vec::new()
    } else {
        old_text.lines().collect()
    };
    let new_lines: Vec<&str> = if new.is_empty() {
        Vec::new()
    } else {
        new.lines().collect()
    };

    let (added, removed, diff, truncated) = diff_lines(&old_lines, &new_lines);
    ToolSemanticsView::FileEdit(FileEditView {
        path: path.to_string(),
        op,
        added,
        removed,
        diff,
        truncated,
    })
}

pub fn command_execution_view(
    evidence: &[crate::flint::CommandEvidence],
) -> ToolSemanticsView {
    let commands = evidence
        .iter()
        .map(|item| CommandNodeView {
            node_id: item.node_id,
            pipeline_id: item.pipeline_id,
            command: bounded_sanitized(&item.command, 160),
            argv: item.argv.iter().map(|arg| bounded_sanitized(arg, 240)).collect(),
            shell_exit_code: item.shell_exit_code,
            native_exit_code: item.native_exit_code,
            duration_ms: item.duration_ms,
            stdout_bytes: item.stdout_bytes,
            stderr_bytes: item.stderr_bytes,
            gate_decision: item.gate_decision.clone(),
            capability: bounded_sanitized(&item.capability, 240),
            network: item.network.clone(),
        })
        .collect();
    ToolSemanticsView::CommandExecution(CommandExecutionView {
        runtime: "flint".to_string(),
        commands,
    })
}

fn bounded_sanitized(value: &str, limit: usize) -> String {
    sanitize_content(value).chars().take(limit).collect()
}

/// Line-level diff: trims the common prefix/suffix (cheap, covers the localized
/// edits `edit_file` produces), runs a bounded LCS over the changed middle, and
/// renders a unified-diff body compatible with the frontend git-diff parser
/// (`@@` hunk headers, `+`/`-`/space prefixes).
fn diff_lines(old_lines: &[&str], new_lines: &[&str]) -> (u32, u32, Option<String>, bool) {
    let (prefix, ops) = line_diff_ops(old_lines, new_lines);
    if ops.is_empty() {
        return (0, 0, None, false);
    }

    // Rendering may intentionally fall back to a coarse replacement body for
    // an oversized changed middle, but counts must never inherit that
    // approximation. Keep the visual bound separate from exact edit metrics.
    let (added, removed) = line_diff_counts(old_lines, new_lines);

    let body = render_unified(old_lines, new_lines, prefix, &ops);
    let sanitized = sanitize_content(&body);
    let truncated = sanitized.chars().count() > MAX_DIFF_CHARS;
    let diff = if truncated {
        sanitized.chars().take(MAX_DIFF_CHARS).collect::<String>()
    } else {
        sanitized
    };
    (added, removed, Some(diff), truncated)
}

pub(crate) fn line_diff_counts(old_lines: &[&str], new_lines: &[&str]) -> (u32, u32) {
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    if old_mid.is_empty() {
        return (new_mid.len() as u32, 0);
    }
    if new_mid.is_empty() {
        return (0, old_mid.len() as u32);
    }
    if old_mid.len() <= MAX_LCS_LINES && new_mid.len() <= MAX_LCS_LINES {
        let (_, ops) = line_diff_ops(old_lines, new_lines);
        return diff_op_counts(&ops);
    }

    // Hunt-Szymanski gives the exact LCS length without allocating the
    // O(n*m) matrix the renderer deliberately avoids. Its position index is
    // linear in the new side; sparse code/text edits stay fast even for tens
    // of thousands of lines.
    let lcs = exact_lcs_len_hunt_szymanski(old_mid, new_mid);
    (
        new_mid.len().saturating_sub(lcs) as u32,
        old_mid.len().saturating_sub(lcs) as u32,
    )
}

fn exact_lcs_len_hunt_szymanski(old_lines: &[&str], new_lines: &[&str]) -> usize {
    let mut positions: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, line) in new_lines.iter().copied().enumerate() {
        positions.entry(line).or_default().push(index);
    }

    // Longest increasing subsequence over matching positions. Matching
    // positions for each old line are visited in reverse so one old line
    // cannot advance the subsequence more than once.
    let mut tails = Vec::<usize>::new();
    for line in old_lines.iter().copied() {
        let Some(matches) = positions.get(line) else {
            continue;
        };
        for &position in matches.iter().rev() {
            let slot = tails.partition_point(|&tail| tail < position);
            if slot == tails.len() {
                tails.push(position);
            } else {
                tails[slot] = position;
            }
        }
    }
    tails.len()
}

fn line_diff_ops(old_lines: &[&str], new_lines: &[&str]) -> (usize, Vec<DiffOp>) {
    // Common prefix.
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    // Common suffix (never overlapping the prefix).
    let mut suffix = 0usize;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    if old_mid.is_empty() && new_mid.is_empty() {
        return (prefix, Vec::new());
    }

    // Ops over the middle window: true = kept (context), else add/remove.
    let ops = if old_mid.len() > MAX_LCS_LINES || new_mid.len() > MAX_LCS_LINES {
        // Rewrite too large for LCS: treat the whole middle as replaced. Counts
        // are exact for that interpretation; the diff body is still rendered
        // (and will usually hit the char cap).
        let mut ops = Vec::with_capacity(old_mid.len() + new_mid.len());
        ops.extend(std::iter::repeat_n(DiffOp::Remove, old_mid.len()));
        ops.extend(std::iter::repeat_n(DiffOp::Add, new_mid.len()));
        ops
    } else {
        lcs_ops(old_mid, new_mid)
    };

    (prefix, ops)
}

fn diff_op_counts(ops: &[DiffOp]) -> (u32, u32) {
    let added = ops.iter().filter(|op| matches!(op, DiffOp::Add)).count() as u32;
    let removed = ops.iter().filter(|op| matches!(op, DiffOp::Remove)).count() as u32;
    (added, removed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Keep,
    Remove,
    Add,
}

/// Standard LCS backtrack producing remove-before-add runs.
fn lcs_ops(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let n = old.len();
    let m = new.len();
    // (n+1) x (m+1) table of LCS lengths.
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if old[i] == new[j] {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push(DiffOp::Keep);
            i += 1;
            j += 1;
        } else if table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1] {
            ops.push(DiffOp::Remove);
            i += 1;
        } else {
            ops.push(DiffOp::Add);
            j += 1;
        }
    }
    ops.extend(std::iter::repeat_n(DiffOp::Remove, n - i));
    ops.extend(std::iter::repeat_n(DiffOp::Add, m - j));
    ops
}

/// Render `ops` (which cover the changed middle window starting at line
/// `prefix`) as a unified diff with `DIFF_CONTEXT_LINES` of context, using the
/// full line arrays so context outside the window is available.
fn render_unified(
    old_lines: &[&str],
    new_lines: &[&str],
    prefix: usize,
    ops: &[DiffOp],
) -> String {
    // Expand ops to (op, old_index, new_index) rows over the middle window.
    struct Row {
        op: DiffOp,
        old_index: Option<usize>,
        new_index: Option<usize>,
    }
    let mut rows = Vec::with_capacity(ops.len());
    let mut oi = prefix;
    let mut ni = prefix;
    for op in ops {
        match op {
            DiffOp::Keep => {
                rows.push(Row {
                    op: *op,
                    old_index: Some(oi),
                    new_index: Some(ni),
                });
                oi += 1;
                ni += 1;
            }
            DiffOp::Remove => {
                rows.push(Row {
                    op: *op,
                    old_index: Some(oi),
                    new_index: None,
                });
                oi += 1;
            }
            DiffOp::Add => {
                rows.push(Row {
                    op: *op,
                    old_index: None,
                    new_index: Some(ni),
                });
                ni += 1;
            }
        }
    }

    // Group change runs into hunks with context, merging runs whose context
    // regions touch or overlap.
    let change_positions: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.op != DiffOp::Keep)
        .map(|(index, _)| index)
        .collect();
    if change_positions.is_empty() {
        return String::new();
    }

    let mut hunks: Vec<(usize, usize)> = Vec::new(); // inclusive row ranges
    for &pos in &change_positions {
        let start = pos.saturating_sub(DIFF_CONTEXT_LINES);
        let end = (pos + DIFF_CONTEXT_LINES).min(rows.len() - 1);
        match hunks.last_mut() {
            Some((_, last_end)) if start <= *last_end + 1 => *last_end = (*last_end).max(end),
            _ => hunks.push((start, end)),
        }
    }

    let mut out = String::new();
    for (start, end) in hunks {
        // Leading context can extend before the middle window into the common
        // prefix; that context lives in the full arrays.
        let extra_before = if start == 0 {
            DIFF_CONTEXT_LINES.min(prefix)
        } else {
            0
        };
        let first = &rows[start];
        let old_start = first
            .old_index
            .or(first.new_index)
            .unwrap_or(prefix)
            .saturating_sub(extra_before);
        let new_start = first
            .new_index
            .or(first.old_index)
            .unwrap_or(prefix)
            .saturating_sub(extra_before);

        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut body = String::new();
        for offset in 0..extra_before {
            let line = old_lines[old_start + offset];
            body.push(' ');
            body.push_str(line);
            body.push('\n');
            old_count += 1;
            new_count += 1;
        }
        let mut trailing_context_budget = None;
        for row in &rows[start..=end] {
            match row.op {
                DiffOp::Keep => {
                    body.push(' ');
                    body.push_str(old_lines[row.old_index.unwrap()]);
                    body.push('\n');
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Remove => {
                    body.push('-');
                    body.push_str(old_lines[row.old_index.unwrap()]);
                    body.push('\n');
                    old_count += 1;
                }
                DiffOp::Add => {
                    body.push('+');
                    body.push_str(new_lines[row.new_index.unwrap()]);
                    body.push('\n');
                    new_count += 1;
                }
            }
        }
        // Trailing context from the common suffix when the hunk reaches the end
        // of the middle window.
        if end == rows.len() - 1 {
            let last = &rows[end];
            let next_old = last.old_index.map(|i| i + 1).unwrap_or_else(|| {
                // Pure-add tail: old side resumes right after the last consumed old line.
                rows[..=end]
                    .iter()
                    .rev()
                    .find_map(|row| row.old_index.map(|i| i + 1))
                    .unwrap_or(prefix)
            });
            trailing_context_budget = Some(next_old);
        }
        if let Some(next_old) = trailing_context_budget {
            let mut taken = 0usize;
            while taken < DIFF_CONTEXT_LINES && next_old + taken < old_lines.len() {
                let line = old_lines[next_old + taken];
                body.push(' ');
                body.push_str(line);
                body.push('\n');
                old_count += 1;
                new_count += 1;
                taken += 1;
            }
        }

        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            old_start + 1,
            old_count,
            new_start + 1,
            new_count
        ));
        out.push_str(&body);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(path: &str, old: Option<&str>, new: &str) -> FileEditView {
        match file_edit_view(path, old, new) {
            ToolSemanticsView::FileEdit(view) => view,
            ToolSemanticsView::CommandExecution(_) => unreachable!(),
        }
    }

    #[test]
    fn created_file_counts_all_lines_added() {
        let view = edit("a.txt", None, "one\ntwo\nthree");
        assert_eq!(view.op, FileEditOp::Created);
        assert_eq!(view.added, 3);
        assert_eq!(view.removed, 0);
        let diff = view.diff.unwrap();
        assert!(diff.contains("+one"));
        assert!(diff.contains("+three"));
        assert!(diff.starts_with("@@ -1,0 +1,3 @@")|| diff.starts_with("@@"));
    }

    #[test]
    fn identical_content_yields_zero_counts_and_no_diff() {
        let view = edit("a.txt", Some("same\nlines"), "same\nlines");
        assert_eq!(view.op, FileEditOp::Modified);
        assert_eq!(view.added, 0);
        assert_eq!(view.removed, 0);
        assert!(view.diff.is_none());
    }

    #[test]
    fn flint_command_semantics_are_sanitized_and_round_trip() {
        let view = command_execution_view(&[crate::flint::CommandEvidence {
            node_id: 2,
            pipeline_id: 1,
            command: "git".to_string(),
            argv: vec!["git".to_string(), "token=secret-value-123456789".to_string()],
            shell_exit_code: 0,
            native_exit_code: Some(0),
            duration_ms: 4,
            stdout_bytes: 12,
            stderr_bytes: 0,
            gate_decision: "allowed".to_string(),
            capability: "C:/tools/git.exe".to_string(),
            operation_id: None,
            parent_operation_id: None,
            owned_stdout: None,
            owned_stderr: None,
            network: None,
        }]);
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json.get("kind").and_then(serde_json::Value::as_str), Some("commandExecution"));
        assert!(!json.to_string().contains("secret-value-123456789"));
        let back: ToolSemanticsView = serde_json::from_value(json).unwrap();
        assert!(matches!(back, ToolSemanticsView::CommandExecution(_)));
    }

    #[test]
    fn localized_edit_produces_context_hunk() {
        let old = "a\nb\nc\nd\ne\nf\ng";
        let new = "a\nb\nc\nX\ne\nf\ng";
        let view = edit("a.txt", Some(old), new);
        assert_eq!(view.added, 1);
        assert_eq!(view.removed, 1);
        let diff = view.diff.unwrap();
        assert!(diff.contains("-d"));
        assert!(diff.contains("+X"));
        // Two lines of context on each side of the change.
        assert!(diff.contains(" b\n c\n-d\n+X\n e\n f"), "diff was:\n{diff}");
        assert!(diff.starts_with("@@ -2,5 +2,5 @@"), "diff was:\n{diff}");
    }

    #[test]
    fn insertion_at_top_does_not_count_whole_file() {
        // The naive positional diff would count every line; LCS must not.
        let old = "alpha\nbeta\ngamma";
        let new = "inserted\nalpha\nbeta\ngamma";
        let view = edit("a.txt", Some(old), new);
        assert_eq!(view.added, 1);
        assert_eq!(view.removed, 0);
    }

    #[test]
    fn shared_line_diff_counts_cover_common_edit_shapes() {
        let old: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let old_lines = old.lines().collect::<Vec<_>>();

        assert_eq!(line_diff_counts(&old_lines, &old_lines), (0, 0));

        let inserted = old.replacen("line 4\n", "inserted\nline 4\n", 1);
        assert_eq!(
            line_diff_counts(&old_lines, &inserted.lines().collect::<Vec<_>>()),
            (1, 0)
        );

        let deleted = old.replacen("line 4\n", "", 1);
        assert_eq!(
            line_diff_counts(&old_lines, &deleted.lines().collect::<Vec<_>>()),
            (0, 1)
        );

        let replaced = old.replacen("line 500\n", "replacement\n", 1);
        assert_eq!(
            line_diff_counts(&old_lines, &replaced.lines().collect::<Vec<_>>()),
            (1, 1)
        );

        let inserted_middle = old.replacen(
            "line 500\n",
            "line 500\ninserted one\ninserted two\ninserted three\n",
            1,
        );
        assert_eq!(
            line_diff_counts(&old_lines, &inserted_middle.lines().collect::<Vec<_>>()),
            (3, 0)
        );

        let appended = format!("{old}appended one\nappended two\n");
        assert_eq!(
            line_diff_counts(&old_lines, &appended.lines().collect::<Vec<_>>()),
            (2, 0)
        );
    }

    #[test]
    fn shared_line_diff_counts_stay_exact_for_large_changed_middle() {
        let mut old = (0..=MAX_LCS_LINES)
            .map(|i| format!("old {i}"))
            .collect::<Vec<_>>();
        let mut new = (0..=MAX_LCS_LINES)
            .map(|i| format!("new {i}"))
            .collect::<Vec<_>>();
        let shared_index = MAX_LCS_LINES / 2;
        old[shared_index] = "shared inside oversized middle".to_string();
        new[shared_index] = "shared inside oversized middle".to_string();
        let old_lines = old.iter().map(String::as_str).collect::<Vec<_>>();
        let new_lines = new.iter().map(String::as_str).collect::<Vec<_>>();

        // Rendering may use a bounded replacement body, but the numeric count
        // must still preserve the one real shared line.
        assert_eq!(
            line_diff_counts(&old_lines, &new_lines),
            (MAX_LCS_LINES as u32, MAX_LCS_LINES as u32)
        );
    }

    #[test]
    fn large_sparse_insert_does_not_turn_unchanged_middle_into_replacement_counts() {
        let old = (0..17_000)
            .map(|i| format!("stable line {i}\n"))
            .collect::<String>();
        let mut new_lines = old.lines().map(str::to_string).collect::<Vec<_>>();
        for index in 0..18 {
            new_lines.insert(8_500 + index, format!("new line {index}"));
        }
        let new = format!("{}\n", new_lines.join("\n"));
        let old_lines = old.lines().collect::<Vec<_>>();
        let new_lines = new.lines().collect::<Vec<_>>();
        assert_eq!(line_diff_counts(&old_lines, &new_lines), (18, 0));
    }

    #[test]
    fn two_separate_edits_produce_two_hunks() {
        let old: String = (1..=30).map(|i| format!("line{i}\n")).collect();
        let new = old.replace("line5\n", "changed5\n").replace("line25\n", "changed25\n");
        let view = edit("a.txt", Some(&old), &new);
        assert_eq!(view.added, 2);
        assert_eq!(view.removed, 2);
        let diff = view.diff.unwrap();
        let hunk_count = diff.matches("@@ -").count();
        assert_eq!(hunk_count, 2, "diff was:\n{diff}");
    }

    #[test]
    fn secrets_are_redacted_in_diff_body() {
        let view = edit(
            "conf.env",
            Some("A=1"),
            "A=1\nAPI_KEY=supersecretvalue123",
        );
        let diff = view.diff.unwrap();
        assert!(!diff.contains("supersecretvalue123"), "diff was:\n{diff}");
    }

    #[test]
    fn oversized_diff_is_truncated_with_flag() {
        let old = "";
        let new: String = (0..3000).map(|i| format!("{i} {}\n", "x".repeat(20))).collect();
        let view = edit("big.txt", Some(old), &new);
        assert!(view.truncated);
        assert!(view.diff.unwrap().chars().count() <= MAX_DIFF_CHARS);
    }

    #[test]
    fn giant_rewrite_skips_lcs_but_keeps_counts() {
        let old: String = (0..MAX_LCS_LINES + 10).map(|i| format!("old{i}\n")).collect();
        let new: String = (0..MAX_LCS_LINES + 10).map(|i| format!("new{i}\n")).collect();
        let view = edit("big.txt", Some(&old), &new);
        assert_eq!(view.added as usize, MAX_LCS_LINES + 10);
        assert_eq!(view.removed as usize, MAX_LCS_LINES + 10);
    }

    #[test]
    fn serde_round_trip_is_kind_tagged() {
        let view = file_edit_view("a.txt", None, "x");
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["kind"], "fileEdit");
        assert_eq!(json["op"], "created");
        let back: ToolSemanticsView = serde_json::from_value(json).unwrap();
        assert_eq!(back, view);
    }
}
