//! B6 — retrieval-redundancy detector. Faithful port of Electron
//! `inferenceModule.ts` `RetrievalRedundancyDetector` + `reduceRetrievalToolResult`
//! + the overlap helpers. Detects consecutive low-novelty search/read results and
//! returns a soft nudge so the model breaks out of a redundant retrieval loop
//! instead of re-searching/re-reading the same ground.
//!
//! This module is pure (no Tauri imports): the tool loop owns event emission and
//! message injection. Tokens are the right-trimmed source lines themselves rather
//! than a hash — behaviorally identical for set-overlap, and avoids a hash dep.

#![allow(dead_code)] // Wired into the local tool loop; some arms unused until all tools land.

use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

// Electron parity (inferenceModule.ts:534-538). Starting values, not tuned.
pub const WINDOW_SIZE: usize = 4;
pub const OVERLAP_THRESHOLD: f64 = 0.5;
pub const STREAK_LIMIT: u32 = 3;
pub const COOLDOWN_RESULTS: u32 = 2;
pub const NUDGE_MESSAGE: &str = "These results seem redundant, is there something you're looking for that you may have missed in the results you already have, or do you need to continue this line of reasoning?";
// Preserve the user's original neutral nudge across all redundancy detectors.
// Detection details belong in telemetry, not in a rewritten model prompt.
pub const EVIDENCE_NUDGE_MESSAGE: &str = NUDGE_MESSAGE;
pub const REPEATED_TOOL_NUDGE_MESSAGE: &str = NUDGE_MESSAGE;

#[derive(Debug, Clone, serde::Serialize)]
struct FileRead {
    path: String,
    revision: Option<String>,
    selection: FileSelection,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
enum FileSelection {
    Lines { start: u64, lines: Vec<String> },
    Bytes { start: u64, end: u64, text: String },
    Json { query: String, offset: Option<u64>, value: Value },
}

#[derive(Debug, Clone)]
enum ReducedKind {
    Tokens(HashSet<String>),
    Files(Vec<FileRead>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvidenceUnit {
    Chars,
    Bytes,
}

struct EvidenceReadCoverage {
    unit: EvidenceUnit,
    total: u64,
    range: Range<u64>,
}

struct EvidenceCoverageState {
    unit: EvidenceUnit,
    total: u64,
    ranges: Vec<Range<u64>>,
}

#[derive(Debug, Clone)]
struct Reduced {
    kind: ReducedKind,
}

#[derive(Debug, Clone)]
pub struct RetrievalNudge {
    pub streak_length: u32,
    pub overlap: f64,
    pub tool_names: Vec<String>,
    pub message: &'static str,
    pub reason: &'static str,
    pub triggers: Vec<RetrievalTrigger>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrievalTrigger {
    tool_call_id: String,
    tool_name: String,
    ranges: Vec<RetrievalRange>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RetrievalRange {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_byte: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_byte: Option<u64>,
}

#[derive(Default)]
pub struct RetrievalRedundancyDetector {
    window: Vec<Reduced>,
    streak: u32,
    streak_triggers: Vec<RetrievalTrigger>,
    cooldown_remaining: u32,
    evidence_sources: HashMap<String, String>,
    evidence_coverage: HashMap<String, EvidenceCoverageState>,
    last_evidence_source: Option<String>,
    evidence_streak: u32,
    evidence_triggers: Vec<RetrievalTrigger>,
    tool_history: VecDeque<(String, RetrievalTrigger)>,
}

impl RetrievalRedundancyDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe one executed tool call + its (already model-facing) result value.
    /// Returns a nudge for consecutive low-novelty results. File reads require
    /// unchanged delivered evidence; search similarity uses the overlap threshold.
    #[cfg(test)]
    pub fn observe(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        result: &Value,
    ) -> Option<RetrievalNudge> {
        self.observe_call(result.get("toolCallId").and_then(Value::as_str).unwrap_or_default(), tool_name, arguments, result)
    }

    pub fn observe_call(
        &mut self,
        call_id: &str,
        tool_name: &str,
        arguments: &Value,
        result: &Value,
    ) -> Option<RetrievalNudge> {
        let reduced = reduce_retrieval_tool_result(tool_name, arguments, result);
        let trigger = retrieval_trigger(call_id, tool_name, arguments, reduced.as_ref());
        let failed = result.get("ok") == Some(&Value::Bool(false));
        // A revised file breaks both detectors, even if a later read returns
        // a revision previously observed earlier in this same turn.
        if let Some(Reduced { kind: ReducedKind::Files(reads) }) = &reduced {
            let revised = |prior: &Reduced| matches!(&prior.kind, ReducedKind::Files(old)
                if reads.iter().any(|new| old.iter().any(|previous| file_read_changed(new, previous))));
            if self.window.iter().any(revised) {
                self.window.retain(|prior| !revised(prior));
                self.reset_retrieval_streak();
                self.tool_history.clear();
            }
        }
        // Mutations and non-GET HTTP calls can legitimately repeat and must
        // not be treated as retrieval loops based on their output alone.
        // Successful file reads require actual delivered evidence, not a
        // repeated index/preview or transient edit-token/cache metadata.
        let repeat_eligible = (failed || !is_file_read(tool_name) || reduced.is_some()) && (matches!(tool_name,
            "read_file" | "read_file_range" | "read_json" | "list_directory"
            | "search_files" | "read_around_match" | "multi_range_read" | "read_large_file_range" | "context_search" | "grep"
            | "knowledge_search" | "knowledge_query" | "tavily_search"
            | "mcp_server_list" | "cave_tools_search"
            | "brave_search" | "tracked_folder_read_file"
            | "tracked_folder_search" | "tracked_folder_list_directory")
            || (tool_name == "http_request" && arguments.get("method")
                .and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("GET"))));
        let repeated_sequence = if repeat_eligible {
            self.observe_repeated_sequence(tool_name, arguments, result, reduced.as_ref(), trigger.clone())
        } else {
            self.tool_history.clear();
            None
        };
        if tool_name == "read_tool_output" {
            self.reset_retrieval_streak();
            let target = arguments.get("toolCallId")
                .or_else(|| arguments.get("tool_call_id"))
                .and_then(Value::as_str)?;
            let source = self.evidence_sources.get(target).cloned()
                .unwrap_or_else(|| target.to_string());
            if let Some(id) = result.get("toolCallId").and_then(Value::as_str) {
                self.evidence_sources.insert(id.to_string(), source.clone());
            }
            if !call_id.is_empty() {
                self.evidence_sources.insert(call_id.to_string(), source.clone());
            }
            // A repeated source can mean legitimate pagination, a larger
            // retrieval of previously truncated output, or an actual reread.
            // Only successful results with *known returned coverage*
            // are eligible. Never infer redundancy from tool name, ID, or
            // requested limit/offset without checking what was delivered.
            let Some(range) = evidence_read_coverage(result) else {
                self.last_evidence_source = None;
                self.evidence_streak = 0;
                self.evidence_triggers.clear();
                return None;
            };
            let new_evidence = match self.evidence_coverage.get_mut(&source) {
                Some(previous) if previous.unit == range.unit && previous.total == range.total =>
                    merge_evidence_coverage(&mut previous.ranges, range.range),
                _ => {
                    // A source revised between reads, or a legacy byte-only
                    // response following a character-based response, cannot
                    // be compared safely. Treat it as new evidence.
                    self.evidence_coverage.insert(source.clone(), EvidenceCoverageState {
                        unit: range.unit,
                        total: range.total,
                        ranges: vec![range.range],
                    });
                    true
                }
            };
            if new_evidence {
                self.evidence_streak = 0;
                self.evidence_triggers.clear();
            } else {
                self.evidence_streak = if self.last_evidence_source.as_deref() == Some(&source) {
                    self.evidence_streak.saturating_add(1)
                } else { 1 };
                if self.evidence_streak == 1 { self.evidence_triggers.clear(); }
                self.evidence_triggers.push(trigger);
            }
            self.last_evidence_source = Some(source);
            if self.evidence_streak >= STREAK_LIMIT {
                let streak = self.evidence_streak;
                self.evidence_streak = 0;
                return Some(RetrievalNudge {
                    streak_length: streak,
                    overlap: 1.0,
                    tool_names: self.evidence_triggers.iter().map(|call| call.tool_name.clone()).collect(),
                    message: EVIDENCE_NUDGE_MESSAGE,
                    reason: "repeated_evidence_coverage",
                    triggers: std::mem::take(&mut self.evidence_triggers),
                });
            }
            return None;
        }
        // A different operation breaks the consecutive evidence-read streak.
        self.last_evidence_source = None;
        self.evidence_streak = 0;
        self.evidence_triggers.clear();
        let generic_nudge = repeated_sequence.map(|triggers| RetrievalNudge {
            streak_length: triggers.len() as u32,
            overlap: 1.0,
            tool_names: triggers.iter().map(|call| call.tool_name.clone()).collect(),
            message: REPEATED_TOOL_NUDGE_MESSAGE,
            reason: "repeated_tool_sequence",
            triggers,
        });
        let Some(reduced) = reduced else {
            // A command, edit, agent operation or other work can change the
            // world, even if its result contains no retrieval evidence.
            // Failed retrievals retain the existing repeated-failure detector.
            if !failed || !repeat_eligible {
                self.window.clear();
                self.reset_retrieval_streak();
            }
            return generic_nudge;
        };
        let overlap = overlap_against_window(&reduced, &self.window);
        self.window.push(reduced);
        if self.window.len() > WINDOW_SIZE {
            self.window.remove(0);
        }

        if self.cooldown_remaining > 0 {
            self.cooldown_remaining -= 1;
            self.reset_retrieval_streak();
            return generic_nudge;
        }

        if overlap < OVERLAP_THRESHOLD {
            self.reset_retrieval_streak();
            return generic_nudge;
        }

        self.streak += 1;
        self.streak_triggers.push(trigger);
        if self.streak < STREAK_LIMIT {
            return generic_nudge;
        }

        let nudge = RetrievalNudge {
            streak_length: self.streak,
            overlap,
            tool_names: self.streak_triggers.iter().map(|call| call.tool_name.clone()).collect(),
            message: NUDGE_MESSAGE,
            reason: "overlapping_retrieval",
            triggers: std::mem::take(&mut self.streak_triggers),
        };
        self.reset_retrieval_streak();
        self.cooldown_remaining = COOLDOWN_RESULTS;
        Some(nudge)
    }

    fn reset_retrieval_streak(&mut self) {
        self.streak = 0;
        self.streak_triggers.clear();
    }

    fn observe_repeated_sequence(&mut self, tool: &str, arguments: &Value, result: &Value, reduced: Option<&Reduced>, trigger: RetrievalTrigger) -> Option<Vec<RetrievalTrigger>> {
        // Only model-visible outcome, not changing attempt IDs, durations or
        // timestamps. Distinct methods or arguments remain distinct actions.
        let outcome = if let Some(Reduced { kind: ReducedKind::Files(reads) }) = reduced {
            serde_json::json!({"files": reads})
        } else { serde_json::json!({
            "ok":result.get("ok"), "error":result.get("error"),
            "output":result.get("output"), "executionStatus":result.get("executionStatus"),
        }) };
        let mut semantic_arguments = arguments.clone();
        if let Value::Object(object) = &mut semantic_arguments {
            object.remove("agentIntent");
        }
        let key = serde_json::to_string(&(tool, semantic_arguments, outcome)).unwrap_or_default();
        self.tool_history.push_back((key, trigger));
        if self.tool_history.len() > 24 { self.tool_history.pop_front(); }
        let entries: Vec<&String> = self.tool_history.iter().map(|(key, _)| key).collect();
        let n = entries.len();
        // Three identical calls; or two adjacent repetitions of a sequence of
        // 2..8 calls (A-B-A-B, A-B-C-A-B-C, ...). Compare outcomes as well as
        // the requested action so changed state is not mistaken for a loop.
        let length = if n >= 3 && entries[n-1] == entries[n-2] && entries[n-2] == entries[n-3] {
            3
        } else {
            (2..=8).find(|&size| n >= size * 2 && entries[n-size*2..n-size] == entries[n-size..n]).map(|size| size * 2)?
        };
        let triggers = self.tool_history.iter().skip(n - length).map(|(_, trigger)| trigger.clone()).collect();
        self.tool_history.clear();
        Some(triggers)
    }
}

/// Returns the *delivered* half-open range, not the requested range. The
/// tool-result wrapper places the read_tool_output response in `output`; the
/// direct response shape is also accepted by unit tests and legacy callers.
/// Character offsets and evidence byte offsets must never be mixed.
fn evidence_read_coverage(result: &Value) -> Option<EvidenceReadCoverage> {
    if result.get("ok") == Some(&Value::Bool(false)) {
        return None;
    }
    let response = result.get("output").filter(|value| value.is_object()).unwrap_or(result);
    if response.get("found").and_then(Value::as_bool) != Some(true) ||
        response.get("reason").and_then(Value::as_str).is_some()
    {
        return None;
    }
    if let (Some(start), Some(returned), Some(total)) = (
        response.get("offset").and_then(Value::as_u64),
        response.get("returnedChars").and_then(Value::as_u64),
        response.get("totalChars").and_then(Value::as_u64),
    ) {
        let end = start.checked_add(returned)?;
        return (returned > 0 && end <= total).then_some(EvidenceReadCoverage {
            unit: EvidenceUnit::Chars,
            total,
            range: start..end,
        });
    }
    // Older evidence views may only expose byte coverage. These represent
    // exactly the bytes actually supplied to the model, not a requested page.
    let coverage = response.get("evidenceCoverage")?;
    let start = coverage.get("startByte").and_then(Value::as_u64)?;
    let end = coverage.get("endByteExclusive").and_then(Value::as_u64)?;
    let total = coverage.get("sourceBytes").and_then(Value::as_u64)?;
    (start < end && end <= total).then_some(EvidenceReadCoverage {
        unit: EvidenceUnit::Bytes,
        total,
        range: start..end,
    })
}

/// Record the union of observed ranges for one immutable tool-call result.
/// Returns true only when the union expands; repeated or overlapping pages
/// that are already completely covered do not count as new evidence.
fn merge_evidence_coverage(covered: &mut Vec<Range<u64>>, incoming: Range<u64>) -> bool {
    let before: u64 = covered.iter().map(|range| range.end - range.start).sum();
    covered.push(incoming);
    covered.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<u64>> = Vec::with_capacity(covered.len());
    for range in covered.drain(..) {
        if let Some(last) = merged.last_mut() {
            if range.start <= last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    let after: u64 = merged.iter().map(|range| range.end - range.start).sum();
    *covered = merged;
    after > before
}

fn reduce_retrieval_tool_result(
    tool_name: &str,
    arguments: &Value,
    result: &Value,
) -> Option<Reduced> {
    if result.get("ok") == Some(&Value::Bool(false)) {
        return None;
    }
    let kind = match tool_name {
        "search_files" => ReducedKind::Tokens(search_file_hit_tokens(result)),
        "tavily_search" => ReducedKind::Tokens(tavily_result_tokens(result)),
        name if is_file_read(name) => ReducedKind::Files(file_reads(name, arguments, result)?),
        "list_directory" => ReducedKind::Tokens(line_hash_tokens(
            &model_facing_output_text(result, tool_name),
        )),
        "http_request" => {
            let method = arguments
                .get("method")
                .and_then(Value::as_str)
                .map(|m| m.to_ascii_uppercase())
                .unwrap_or_default();
            if method == "GET" {
                ReducedKind::Tokens(line_hash_tokens(&model_facing_output_text(
                    result, tool_name,
                )))
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(Reduced { kind })
}

fn overlap_against_window(reduced: &Reduced, window: &[Reduced]) -> f64 {
    match &reduced.kind {
        ReducedKind::Tokens(tokens) => token_set_overlap(tokens, window),
        ReducedKind::Files(reads) => file_read_overlap(reads, window),
    }
}

fn token_set_overlap(new_tokens: &HashSet<String>, window: &[Reduced]) -> f64 {
    if new_tokens.is_empty() {
        return 0.0;
    }
    let mut union: HashSet<&String> = HashSet::new();
    for entry in window {
        if let ReducedKind::Tokens(tokens) = &entry.kind {
            for token in tokens {
                union.insert(token);
            }
        }
    }
    if union.is_empty() {
        return 0.0;
    }
    let overlap = new_tokens
        .iter()
        .filter(|token| union.contains(*token))
        .count();
    overlap as f64 / new_tokens.len() as f64
}

fn same_file(left: &FileRead, right: &FileRead) -> bool {
    normalize_file(&left.path) == normalize_file(&right.path)
}

fn line_at(start: u64, lines: &[String], number: u64) -> Option<&String> {
    let index = usize::try_from(number.checked_sub(start)?).ok()?;
    lines.get(index)
}

fn file_read_changed(new: &FileRead, old: &FileRead) -> bool {
    if !same_file(new, old) {
        return false;
    }
    if new.revision != old.revision {
        return true;
    }
    match (&new.selection, &old.selection) {
        (FileSelection::Lines { start, lines }, FileSelection::Lines { start: old_start, lines: old_lines }) =>
            lines.iter().enumerate().any(|(i, line)| {
                line_at(*old_start, old_lines, start.saturating_add(i as u64))
                    .is_some_and(|previous| previous != line)
            }),
        (FileSelection::Bytes { start, end, text }, FileSelection::Bytes { start: old_start, end: old_end, text: old_text }) =>
            start == old_start && end == old_end && text != old_text,
        (FileSelection::Json { query, offset, value }, FileSelection::Json { query: old_query, offset: old_offset, value: old_value }) =>
            query == old_query && offset == old_offset && value != old_value,
        _ => false,
    }
}

/// Unlike approximate search-result overlap, a file read is redundant only
/// when *all* delivered evidence is already known. A single changed or newly
/// delivered line may be the precise thing a coding agent is waiting for.
fn file_read_overlap(reads: &[FileRead], window: &[Reduced]) -> f64 {
    let previous: Vec<&FileRead> = window.iter().flat_map(|entry| match &entry.kind {
        ReducedKind::Files(files) => files.as_slice(),
        ReducedKind::Tokens(_) => &[],
    }).collect();
    let covered = !reads.is_empty() && reads.iter().all(|read| {
        let compatible = |old: &&FileRead| same_file(read, old) && read.revision == old.revision;
        match &read.selection {
            FileSelection::Lines { start, lines } => !lines.is_empty() && lines.iter().enumerate().all(|(i, line)| {
                let number = start.saturating_add(i as u64);
                previous.iter().filter(|old| compatible(old)).any(|old| match &old.selection {
                    FileSelection::Lines { start, lines } => line_at(*start, lines, number) == Some(line),
                    _ => false,
                })
            }),
            // Byte and JSON selections can involve lossy decoding, query
            // projection or pagination. Only compare exact delivered slices.
            _ => previous.iter().filter(|old| compatible(old)).any(|old| old.selection == read.selection),
        }
    });
    if covered { 1.0 } else { 0.0 }
}

fn search_file_hit_tokens(result: &Value) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let Some(output) = model_facing_output(result) else {
        return tokens;
    };
    let Some(matches) = output.get("matches").and_then(Value::as_array) else {
        return tokens;
    };
    for entry in matches {
        let file = entry
            .get("path")
            .and_then(Value::as_str)
            .map(normalize_file)
            .unwrap_or_default();
        let line = entry
            .get("line")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
            .map(|n| n.trunc() as i64);
        if !file.is_empty() {
            if let Some(line) = line {
                // A hit at the same path/line may contain newly edited text.
                // Include the delivered match, not only its coordinates.
                let text = entry.get("text").or_else(|| entry.get("content")).or_else(|| entry.get("preview"))
                    .and_then(Value::as_str).unwrap_or_default();
                tokens.insert(serde_json::json!([file, line, text]).to_string());
            }
        }
    }
    tokens
}

fn tavily_result_tokens(result: &Value) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let Some(output) = model_facing_output(result) else {
        return tokens;
    };
    let Some(results) = output.get("results").and_then(Value::as_array) else {
        return tokens;
    };
    for entry in results {
        let id = entry
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        if let Some(id) = id {
            tokens.insert(id.to_string());
        }
    }
    tokens
}

fn is_file_read(tool: &str) -> bool {
    matches!(tool, "read_file" | "read_file_range" | "read_around_match"
        | "multi_range_read" | "read_large_file_range" | "read_json" | "tracked_folder_read_file")
}

fn file_reads(tool: &str, arguments: &Value, result: &Value) -> Option<Vec<FileRead>> {
    let output = model_facing_output(result)?;
    if tool == "multi_range_read" {
        // A partly failed or omitted batch is not proof that every requested
        // slice was redundant. Compare only when all delivered rows are known.
        let rows = output.get("results")?.as_array()?;
        let reads = rows.iter().map(|row| {
            if row.get("ok").and_then(Value::as_bool) != Some(true) { return None; }
            single_file_read("read_file_range", row, row.get("result")?)
        }).collect::<Option<Vec<_>>>()?;
        return (!reads.is_empty()).then_some(reads);
    }
    Some(vec![single_file_read(tool, arguments, output)?])
}

fn single_file_read(tool: &str, arguments: &Value, output: &Value) -> Option<FileRead> {
    if !output.is_object() || output.get("found").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let path = if tool == "tracked_folder_read_file" {
        // canonicalPath is the *tracked root*, not the file.
        let root = output.get("canonicalPath")?.as_str()?;
        let relative = output.get("relativePath")?.as_str()?;
        format!("{}/{}", root.trim_end_matches(['/', '\\']), relative)
    } else {
        output.get("path").and_then(Value::as_str)
            .or_else(|| output.pointer("/evidenceView/reference/sourcePath").and_then(Value::as_str))
            .or_else(|| arguments.get("path").and_then(Value::as_str))?.to_string()
    };
    if path.trim().is_empty() { return None; }
    let revision = output.pointer("/identity/sha256").and_then(Value::as_str)
        .or_else(|| output.pointer("/evidenceView/sourceIdentity/sha256").and_then(Value::as_str))
        .filter(|hash| !hash.is_empty()).map(str::to_owned);
    let selection = if tool == "read_json" {
        let query = output.get("pathQuery").and_then(Value::as_str)
            .or_else(|| arguments.get("pathQuery").or_else(|| arguments.get("path_query")).or_else(|| arguments.get("query")).and_then(Value::as_str))
            .unwrap_or_default().to_string();
        let offset = output.get("offset").and_then(Value::as_u64);
        let value = if offset.is_some() {
            Value::String(output.get("content")?.as_str()?.to_string())
        } else {
            output.get("value").or_else(|| output.get("data"))?.clone()
        };
        FileSelection::Json { query, offset, value }
    } else {
        let content = output.get("content")?.as_str()?;
        if content.is_empty() { return None; }
        if let (Some(start), Some(end)) = (output.get("startByte").and_then(Value::as_u64), output.get("endByte").and_then(Value::as_u64)) {
            if end <= start { return None; }
            FileSelection::Bytes { start, end, text: content.to_string() }
        } else {
            // Use actual returned bounds, never requested bounds. When an
            // output has been replaced by an index/preview, it is not evidence.
            let (start, end) = if tool == "read_file" {
                (1, None)
            } else {
                (output.get("startLine")?.as_u64()?, Some(output.get("endLine")?.as_u64()?))
            };
            if start == 0 { return None; }
            let mut lines: Vec<String> = content.split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string()).collect();
            if let Some(end) = end {
                let count = usize::try_from(end.checked_sub(start)?.checked_add(1)?).ok()?;
                if lines.len() == count.saturating_add(1) && lines.last().is_some_and(String::is_empty) { lines.pop(); }
                if lines.len() != count { return None; }
            } else if content.ends_with('\n') { lines.pop(); }
            if lines.is_empty() { return None; }
            FileSelection::Lines { start, lines }
        }
    };
    Some(FileRead { path, revision, selection })
}

fn retrieval_trigger(call_id: &str, tool: &str, arguments: &Value, reduced: Option<&Reduced>) -> RetrievalTrigger {
    let mut ranges = Vec::new();
    if let Some(Reduced { kind: ReducedKind::Files(reads), .. }) = reduced {
        for read in reads {
            let mut range = RetrievalRange { path: read.path.clone(), start_line: None, end_line: None, start_byte: None, end_byte: None };
            match &read.selection {
                FileSelection::Lines { start, lines } => {
                    range.start_line = Some(*start);
                    range.end_line = Some(start.saturating_add(lines.len().saturating_sub(1) as u64));
                }
                FileSelection::Bytes { start, end, .. } => {
                    range.start_byte = Some(*start);
                    range.end_byte = Some(*end);
                }
                FileSelection::Json { .. } => {}
            }
            ranges.push(range);
        }
    } else if let Some(path) = arguments.get("path").and_then(Value::as_str) {
        ranges.push(RetrievalRange { path: path.to_string(), start_line: None, end_line: None, start_byte: None, end_byte: None });
    }
    RetrievalTrigger { tool_call_id: call_id.to_string(), tool_name: tool.to_string(), ranges }
}

/// Right-trim each line and drop blank lines; the line text is the token.
fn line_hash_tokens(content: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    for line in content.split('\n') {
        let normalized = line.trim_end();
        if normalized.is_empty() {
            continue;
        }
        tokens.insert(normalized.to_string());
    }
    tokens
}

fn model_facing_output(result: &Value) -> Option<&Value> {
    if let Some(output) = result.get("output") {
        return Some(output);
    }
    result.get("outputPreview")
}

fn model_facing_output_text(result: &Value, tool_name: &str) -> String {
    let Some(output) = model_facing_output(result) else {
        return String::new();
    };
    if let Value::String(text) = output {
        return text.clone();
    }
    let Some(record) = output.as_object() else {
        return if output.is_null() {
            String::new()
        } else {
            serde_json::to_string(output).unwrap_or_default()
        };
    };
    if tool_name == "read_file" {
        if let Some(Value::String(content)) = record.get("content") {
            return content.clone();
        }
    }
    if tool_name == "http_request" {
        if let Some(Value::String(body)) = record.get("body") {
            return body.clone();
        }
    }
    if tool_name == "read_json" {
        if let Some(value) = record.get("value").or_else(|| record.get("data")) {
            return serde_json::to_string(value).unwrap_or_default();
        }
    }
    if tool_name == "list_directory" {
        if let Some(entries) = record.get("entries") {
            return serde_json::to_string(entries).unwrap_or_default();
        }
    }
    serde_json::to_string(output).unwrap_or_default()
}

fn normalize_file(path: &str) -> String {
    let normalized = path.trim().replace('\\', "/");
    if cfg!(windows) { normalized.to_ascii_lowercase() } else { normalized }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn evidence_result(call_id: &str, original: &str, start: u64, count: u64, total: u64) -> Value {
        json!({
            "ok": true,
            "toolCallId": call_id,
            "output": {
                "found": true,
                "toolCallId": original,
                "offset": start,
                "returnedChars": count,
                "totalChars": total,
                "truncated": start + count < total,
            },
        })
    }

    #[test]
    fn session_replay_expanding_a_truncated_read_is_progress_not_redundancy() {
        let mut d = RetrievalRedundancyDetector::new();
        // Real sess-1793158233951955000 pattern: all three reads use the
        // same source, but the second expands 5k to the entire 19,698-char
        // result. The third repeats that full range.
        for (id, limit, count) in [
            ("read-1", Some(5000), 5000),
            ("read-2", None, 19698),
            ("read-3", Some(20000), 19698),
        ] {
            let mut args = json!({"toolCallId":"release-response"});
            if let Some(limit) = limit { args["limit"] = json!(limit); }
            assert!(d.observe("read_tool_output", &args,
                &evidence_result(id, "release-response", 0, count, 19698)).is_none());
        }
        assert_eq!(d.evidence_streak, 1, "only the third read repeated existing coverage");
        // A sustained sequence of *no-new-evidence* reads still deserves a
        // nudge; differing argument spelling alone does not make them novel.
        for id in ["read-4", "read-5"] {
            let hit = d.observe("read_tool_output", &json!({"toolCallId":"release-response"}),
                &evidence_result(id, "release-response", 0, 19698, 19698));
            if id == "read-4" { assert!(hit.is_none()); }
            else { assert_eq!(hit.unwrap().message, EVIDENCE_NUDGE_MESSAGE); }
        }
    }

    #[test]
    fn different_pages_and_partial_overlaps_always_reset_evidence_streak() {
        let mut d = RetrievalRedundancyDetector::new();
        for (id, start, count) in [
            ("page-1", 0, 5000),
            ("page-2", 5000, 5000),
            ("page-3", 7500, 5000),
            ("page-4", 12500, 5000),
            ("page-5", 17500, 2500),
        ] {
            let hit = d.observe("read_tool_output",
                &json!({"toolCallId":"source","offset":start,"limit":count}),
                &evidence_result(id, "source", start, count, 20000));
            assert!(hit.is_none(), "{id} extends the delivered source coverage");
        }
        assert_eq!(d.evidence_streak, 0);
        assert_eq!(d.evidence_coverage["source"].ranges, vec![0..20000]);
        // A repeat of an entirely covered subrange is not new evidence.
        assert!(d.observe("read_tool_output", &json!({"toolCallId":"source","offset":7500}),
            &evidence_result("repeat", "source", 7500, 5000, 20000)).is_none());
        assert_eq!(d.evidence_streak, 1);
    }

    #[test]
    fn recursive_evidence_wrappers_are_one_source_but_only_nudge_on_repeated_coverage() {
        let mut d = RetrievalRedundancyDetector::new();
        for (id, target) in [
            ("read-1","original"),("read-2","read-1"),("read-3","read-2"),("read-4","read-3"),
        ] {
            let hit = d.observe("read_tool_output", &json!({"toolCallId":target}),
                &evidence_result(id, target, 0, 100, 100));
            if id == "read-4" { assert!(hit.is_some()); }
            else { assert!(hit.is_none()); }
        }
        // A different task breaks the evidence streak, not a ban on reads.
        assert!(d.observe("knowledge_query", &json!({}), &json!({"ok":true})).is_none());
        assert!(d.observe("read_tool_output", &json!({"toolCallId":"different"}),
            &evidence_result("other", "different", 0, 100, 100)).is_none());
    }

    #[test]
    fn unknown_failed_and_incomplete_reads_cannot_trigger_false_redundancy() {
        let mut d = RetrievalRedundancyDetector::new();
        let args = json!({"toolCallId":"source"});
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("first", "source", 0, 30, 30)).is_none());
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("second", "source", 0, 30, 30)).is_none());
        for result in [
            json!({"ok":false,"error":"timeout"}),
            json!({"ok":true,"output":{"found":false,"reason":"incomplete"}}),
            json!({"ok":true,"output":{"found":true,"reason":"out_of_range","totalChars":30}}),
            json!({"ok":true,"output":{"found":true}}),
            json!({"ok":true,"output":{"found":true,"offset":0,"returnedChars":100,"totalChars":30}}),
        ] {
            assert!(d.observe("read_tool_output", &args, &result).is_none());
            assert_eq!(d.evidence_streak, 0);
        }
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("third", "source", 0, 30, 30)).is_none());
        assert_eq!(d.evidence_streak, 1);
    }

    #[test]
    fn changed_source_length_and_byte_only_legacy_coverage_cannot_be_mixed() {
        let mut d = RetrievalRedundancyDetector::new();
        let args = json!({"toolCallId":"source"});
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("a", "source", 0, 100, 100)).is_none());
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("b", "source", 0, 100, 100)).is_none());
        assert_eq!(d.evidence_streak, 1);
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("c", "source", 0, 100, 120)).is_none());
        assert_eq!(d.evidence_streak, 0, "revised evidence cannot count as redundant");
        let legacy = json!({"ok":true,"output":{"found":true,"evidenceCoverage":{
            "startByte":0,"endByteExclusive":160,"sourceBytes":160
        }}});
        assert!(d.observe("read_tool_output", &args, &legacy).is_none());
        assert_eq!(d.evidence_streak, 0, "character and byte intervals are distinct units");
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("d", "source", 0, 120, 120)).is_none());
        assert_eq!(d.evidence_streak, 0);
    }

    #[test]
    fn repeated_failed_tool_call_nudges_but_different_method_does_not() {
        let mut d = RetrievalRedundancyDetector::new();
        let failure = json!({"ok":false,"error":"read_authority_denied"});
        assert!(d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure).is_none());
        assert!(d.observe("grep",&json!({"pattern":"fact-user-identity"}),&failure).is_none());
        assert!(d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure).is_none());
        assert!(d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure).is_none());
        let hit = d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure);
        assert_eq!(hit.unwrap().message, REPEATED_TOOL_NUDGE_MESSAGE);
    }

    #[test]
    fn repeated_tool_sequence_with_identical_results_nudges() {
        let mut d = RetrievalRedundancyDetector::new();
        let failure = json!({"ok":false,"error":"same failure"});
        for (idx, name) in ["read_file", "grep", "read_file", "grep"].into_iter().enumerate() {
            let hit = d.observe(name,&json!({"target":"same"}),&failure);
            if idx == 3 { assert_eq!(hit.unwrap().message, REPEATED_TOOL_NUDGE_MESSAGE); }
            else { assert!(hit.is_none()); }
        }
    }

    #[test]
    fn dev_mcp_server_status_loop_nudges_despite_new_agent_intent_every_call() {
        let mut d = RetrievalRedundancyDetector::new();
        let unchanged = json!({
            "ok": true,
            "output": {"servers": [{"id": "parallel-search", "enabled": true, "status": "idle", "toolCount": 2}]}
        });
        for i in 0..3 {
            let nudge = d.observe("mcp_server_list", &json!({
                "agentIntent": format!("Verify the same server, reworded {i}"),
            }), &unchanged);
            if i == 2 {
                assert_eq!(nudge.unwrap().message, REPEATED_TOOL_NUDGE_MESSAGE);
            } else {
                assert!(nudge.is_none());
            }
        }
    }

    #[test]
    fn discovery_same_result_nudges_but_new_query_or_changed_catalog_does_not() {
        let mut d = RetrievalRedundancyDetector::new();
        let first = json!({"ok":true, "output":{"toolNames":["web_search"]}});
        let changed = json!({"ok":true, "output":{"toolNames":["web_search","web_fetch"]}});
        assert!(d.observe("cave_tools_search", &json!({"family":"web_search","agentIntent":"A"}), &first).is_none());
        assert!(d.observe("cave_tools_search", &json!({"family":"web_search","agentIntent":"B"}), &changed).is_none());
        assert!(d.observe("cave_tools_search", &json!({"family":"mcp_tools","agentIntent":"C"}), &changed).is_none());
        assert!(d.observe("cave_tools_search", &json!({"family":"web_search","agentIntent":"D"}), &changed).is_none());
    }

    fn tracked(
        detector: &mut RetrievalRedundancyDetector,
        tool: &str,
        args: Value,
        output: Value,
    ) -> Option<RetrievalNudge> {
        let result =
            json!({ "ok": true, "toolName": tool, "permission": "allowed", "output": output });
        detector.observe(tool, &args, &result)
    }

    fn failed(
        detector: &mut RetrievalRedundancyDetector,
        tool: &str,
        args: Value,
    ) -> Option<RetrievalNudge> {
        let result =
            json!({ "ok": false, "toolName": tool, "permission": "allowed", "error": "boom" });
        detector.observe(tool, &args, &result)
    }

    // Ported from electron/test/retrievalRedundancyDetectorTest.ts.

    fn ranged(path: &str, revision: &str, start: u64, content: &str) -> Value {
        json!({
            "ok": true,
            "output": {
                "path": path, "identity": {"sha256": revision},
                "startLine": start, "endLine": start + content.split('\n').count() as u64 - 1,
                "content": content
            }
        })
    }

    fn observe_range(d: &mut RetrievalRedundancyDetector, id: &str, result: &Value) -> Option<RetrievalNudge> {
        let output = &result["output"];
        d.observe_call(id, "read_file_range", &json!({
            "path": output["path"], "startLine": output["startLine"], "endLine": output["endLine"]
        }), result)
    }

    #[test]
    fn fires_one_nudge_after_three_consecutive_redundant_tracked_results() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(observe_range(&mut d, "seed", &ranged("a.txt", "v1", 1, "alpha\nbeta\ngamma\ndelta")).is_none());
        assert!(observe_range(&mut d, "r1", &ranged("a.txt", "v1", 1, "alpha\nbeta")).is_none());
        assert!(observe_range(&mut d, "r2", &ranged("a.txt", "v1", 2, "beta\ngamma")).is_none());
        let nudge = observe_range(&mut d, "r3", &ranged("a.txt", "v1", 3, "gamma\ndelta"))
            .expect("third consecutive fully covered read fires");
        assert_eq!(nudge.streak_length, 3);
        assert_eq!(nudge.overlap, 1.0);
        assert_eq!(nudge.tool_names, vec!["read_file_range", "read_file_range", "read_file_range"]);
        assert_eq!(nudge.message, NUDGE_MESSAGE);
        assert_eq!(nudge.triggers.iter().map(|t| t.tool_call_id.as_str()).collect::<Vec<_>>(), vec!["r1", "r2", "r3"]);
        let diagnostic = serde_json::to_value(&nudge.triggers[2]).unwrap();
        assert_eq!(diagnostic["ranges"], json!([{"path":"a.txt","startLine":3,"endLine":4}]));
        assert!(observe_range(&mut d, "r4", &ranged("a.txt", "v1", 2, "beta")).is_none());
        assert!(observe_range(&mut d, "r5", &ranged("a.txt", "v1", 3, "gamma")).is_none());
    }

    #[test]
    fn coding_three_recheck_of_concurrently_updated_builder_is_new_evidence() {
        let builder = "scripts/build-adaptive-runtime.py";
        let controller = "src-tauri/src/placement_management.rs";
        let wide = (115..=149).map(|line| format!("builder line {line}")).collect::<Vec<_>>();
        let narrow = wide[5..23].join("\n");
        let mut updated = wide[5..23].to_vec();
        updated[10] = "marker[\"retainedPipelineBatch\"] = True".into();
        let updated = updated.join("\n");
        let source = (680..=710).map(|line| format!("controller line {line}")).collect::<Vec<_>>().join("\n");
        // The exact ranges and intervening operations from Coding 3.
        for intervening in [false, true] {
            let mut d = RetrievalRedundancyDetector::new();
            assert!(observe_range(&mut d, "builder-wide", &ranged(builder, "before", 115, &wide.join("\n"))).is_none());
            assert!(observe_range(&mut d, "controller-first", &ranged(controller, "same", 680, &source)).is_none());
            if intervening {
                assert!(tracked(&mut d, "edit_file", json!({"path":"generate-patch.py"}), json!({"success":true})).is_none());
            }
            assert!(observe_range(&mut d, "builder-first", &ranged(builder, "before", 120, &narrow)).is_none());
            assert!(observe_range(&mut d, "controller-second", &ranged(controller, "same", 680, &source)).is_none());
            if intervening {
                assert!(tracked(&mut d, "run_command", json!({"command":"python generate-patch.py"}), json!({"exitCode":0})).is_none());
            }
            assert!(observe_range(&mut d, "builder-updated", &ranged(builder, "after", 120, &updated)).is_none());
            assert_eq!(d.streak, 0, "changed builder is not redundant");
        }
    }

    #[test]
    fn even_one_changed_or_new_line_and_revision_change_reset_file_streak() {
        for revision in ["v1", "v2"] {
            let mut d = RetrievalRedundancyDetector::new();
            assert!(observe_range(&mut d, "seed", &ranged("a.rs", "v1", 1, "one\ntwo\nthree\nfour")).is_none());
            assert!(observe_range(&mut d, "first", &ranged("a.rs", "v1", 1, "one\ntwo")).is_none());
            assert!(observe_range(&mut d, "second", &ranged("a.rs", "v1", 2, "two\nthree")).is_none());
            assert!(observe_range(&mut d, "changed", &ranged("a.rs", revision, 1, "one\ntwo\nthree\nchanged")).is_none());
            assert_eq!(d.streak, 0);
        }
        let mut d = RetrievalRedundancyDetector::new();
        assert!(observe_range(&mut d, "seed", &ranged("a.rs", "v1", 1, "one\ntwo\nthree\nfour")).is_none());
        assert!(observe_range(&mut d, "subset", &ranged("a.rs", "v1", 1, "one\ntwo\nthree")).is_none());
        assert!(observe_range(&mut d, "expanded", &ranged("a.rs", "v1", 1, "one\ntwo\nthree\nfour\nfive")).is_none());
        assert_eq!(d.streak, 0);
        assert!(observe_range(&mut d, "revision-only", &ranged("a.rs", "v2", 1, "one\ntwo\nthree")).is_none());
        assert_eq!(d.streak, 0, "change outside the selected range also invalidates old proof");
    }

    #[test]
    fn effectful_work_resets_both_redundancy_detectors() {
        for tool in ["edit_file", "apply_patch", "run_command", "read_agent", "accept_agent"] {
            let mut d = RetrievalRedundancyDetector::new();
            for (id, text) in [("seed","a\nb\nc"),("r1","a\nb"),("r2","b\nc")] {
                let start = if id == "r2" { 2 } else { 1 };
                assert!(observe_range(&mut d, id, &ranged("file.rs", "v1", start, text)).is_none());
            }
            assert_eq!(d.streak, 2);
            assert!(tracked(&mut d, tool, json!({}), json!({"success":true})).is_none());
            assert_eq!(d.streak, 0);
            assert!(observe_range(&mut d, "after-work", &ranged("file.rs", "v1", 1, "a\nb\nc")).is_none());
            assert_eq!(d.streak, 0);
        }
    }

    #[test]
    fn different_files_with_identical_contents_are_not_redundant() {
        let mut d = RetrievalRedundancyDetector::new();
        for path in ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"] {
            assert!(tracked(&mut d, "read_file", json!({"path":path}), json!({"path":path,"content":"same\nboilerplate","identity":{"sha256":"identical"}})).is_none());
        }
        assert_eq!(d.streak, 0);
    }

    #[test]
    fn exact_file_sequence_ignores_volatile_read_metadata_but_detects_real_repetition() {
        let mut d = RetrievalRedundancyDetector::new();
        for i in 0..3 {
            let mut result = ranged("file.rs", "v1", 1, "one\ntwo");
            result["output"]["baseToken"] = json!(format!("token-{i}"));
            result["output"]["cache"] = json!({"hit":i>0,"createdAt":i});
            let nudge = observe_range(&mut d, &format!("call-{i}"), &result);
            if i == 2 {
                let hit = nudge.expect("third identical read must be detected");
                assert_eq!(hit.reason, "repeated_tool_sequence");
                assert_eq!(hit.triggers.len(), 3);
                assert_eq!(hit.triggers[0].tool_call_id, "call-0");
            } else { assert!(nudge.is_none()); }
        }
    }

    #[test]
    fn mixed_file_read_forms_require_delivered_content_and_matching_identity() {
        let mut d = RetrievalRedundancyDetector::new();
        let seed = ranged("a.rs", "v1", 1, "a\nb\nc");
        assert!(observe_range(&mut d, "seed", &seed).is_none());
        assert!(tracked(&mut d, "read_around_match", json!({"path":"a.rs","line":2}), seed["output"].clone()).is_none());
        assert!(tracked(&mut d, "multi_range_read", json!({"ranges":[{"path":"a.rs","startLine":1,"endLine":3}]}),
            json!({"results":[{"ok":true,"result":seed["output"]}]})).is_none());
        assert_eq!(d.streak, 2);
        let changed = ranged("a.rs", "v2", 1, "a\nb\nchanged");
        assert!(tracked(&mut d, "read_large_file_range", json!({"path":"a.rs"}), changed["output"].clone()).is_none());
        assert_eq!(d.streak, 0);
        for _ in 0..4 {
            assert!(tracked(&mut d, "read_file_range", json!({"path":"a.rs"}), json!({"path":"a.rs","startLine":1,"endLine":3})).is_none());
        }
    }

    #[test]
    fn byte_json_and_tracked_folder_reads_use_actual_delivered_evidence() {
        let mut d = RetrievalRedundancyDetector::new();
        for (tool, args, output, changed) in [
            ("read_large_file_range", json!({"path":"a.bin","startByte":0,"endByte":3}),
                json!({"path":"a.bin","startByte":0,"endByte":3,"content":"abc","identity":{"sha256":"v1"}}),
                json!({"path":"a.bin","startByte":0,"endByte":3,"content":"abd","identity":{"sha256":"v2"}})),
            ("read_json", json!({"path":"a.json","pathQuery":"marker"}),
                json!({"pathQuery":"marker","value":false,"identity":{"sha256":"v1"}}),
                json!({"pathQuery":"marker","value":true,"identity":{"sha256":"v2"}})),
            ("tracked_folder_read_file", json!({"folderId":"f","relativePath":"a.rs","startLine":1,"endLine":2}),
                json!({"canonicalPath":"E:/tracked","relativePath":"a.rs","startLine":1,"endLine":2,"content":"one\ntwo"}),
                json!({"canonicalPath":"E:/tracked","relativePath":"a.rs","startLine":1,"endLine":2,"content":"one\nchanged"})),
        ] {
            assert!(tracked(&mut d, tool, args.clone(), output.clone()).is_none());
            assert!(tracked(&mut d, tool, args.clone(), output).is_none());
            assert_eq!(d.streak, 1);
            assert!(tracked(&mut d, tool, args, changed).is_none());
            assert_eq!(d.streak, 0);
        }
    }

    #[test]
    fn ignores_effectful_tools_and_non_get_http_request() {
        let mut d = RetrievalRedundancyDetector::new();
        for _ in 0..5 {
            assert!(tracked(
                &mut d,
                "write_file",
                json!({ "path": "out.txt", "content": "same" }),
                json!({ "path": "out.txt", "bytes": 4 })
            )
            .is_none());
            assert!(tracked(
                &mut d,
                "http_request",
                json!({ "url": "http://localhost:3000", "method": "POST", "body": "same" }),
                json!({ "status": 200, "body": "same" })
            )
            .is_none());
            assert!(tracked(
                &mut d,
                "http_request",
                json!({ "url": "http://localhost:3000", "method": "PUT", "body": "same" }),
                json!({ "status": 200, "body": "same" })
            )
            .is_none());
        }
    }

    #[test]
    fn tracks_get_http_request_responses() {
        let mut d = RetrievalRedundancyDetector::new();
        let args = json!({ "url": "http://localhost:3000/status", "method": "GET" });
        assert!(tracked(
            &mut d,
            "http_request",
            args.clone(),
            json!({ "status": 200, "body": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "http_request",
            args.clone(),
            json!({ "status": 200, "body": "alpha\nbeta\nepsilon\nzeta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "http_request",
            args.clone(),
            json!({ "status": 200, "body": "alpha\ngamma\neta\ntheta" })
        )
        .is_none());
        let nudge = tracked(
            &mut d,
            "http_request",
            args,
            json!({ "status": 200, "body": "beta\ngamma\niota\nkappa" }),
        )
        .expect("GET http_request bodies are tracked");
        assert!((nudge.overlap - 0.5).abs() < 1e-9);
        assert_eq!(
            nudge.tool_names,
            vec!["http_request", "http_request", "http_request"]
        );
    }

    #[test]
    fn stays_silent_when_tracked_results_are_genuinely_novel() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p1.txt" }),
            json!({ "content": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p2.txt" }),
            json!({ "content": "alpha\nepsilon\nzeta\neta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p3.txt" }),
            json!({ "content": "beta\ntheta\niota\nkappa" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p4.txt" }),
            json!({ "content": "gamma\nlambda\nmu\nnu" })
        )
        .is_none());
    }

    #[test]
    fn failed_results_are_neutral_to_window_and_streak() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(failed(
            &mut d,
            "read_file_range",
            json!({ "path": "a.txt", "startLine": 1, "endLine": 5 })
        )
        .is_none());
        assert!(failed(
            &mut d,
            "read_around_match",
            json!({ "path": "a.txt", "line": 999 })
        )
        .is_none());
        assert!(failed(&mut d, "read_file", json!({ "path": "a.txt" })).is_none());
        // Window/streak untouched: a following lone result cannot be redundant.
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "b.txt" }),
            json!({ "content": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
    }

    #[test]
    fn success_failure_success_preserves_the_redundancy_streak() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(observe_range(&mut d, "seed", &ranged("file.rs", "v1", 1, "a\nb\nc\nd")).is_none());
        assert!(observe_range(&mut d, "first", &ranged("file.rs", "v1", 1, "a\nb")).is_none());
        // A failed retrieval adds no evidence and keeps the existing failure-loop behavior.
        assert!(failed(&mut d, "read_file_range", json!({"path":"missing.txt","startLine":1,"endLine":5})).is_none());
        assert!(observe_range(&mut d, "second", &ranged("file.rs", "v1", 2, "b\nc")).is_none());
        let nudge = observe_range(&mut d, "third", &ranged("file.rs", "v1", 3, "c\nd"))
            .expect("streak survives an intervening failed retrieval");
        assert_eq!(nudge.streak_length, 3);
        assert_eq!(nudge.tool_names, vec!["read_file_range","read_file_range","read_file_range"]);
    }

}
