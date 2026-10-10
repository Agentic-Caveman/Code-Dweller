//! Shared recursive content search.
//!
//! One matcher serves Flint's `grep` and Code Dweller's `search_files`. They
//! previously had separate implementations that disagreed on the two things
//! that matter most: `grep` used real regex and could not walk a tree, while
//! `search_files` walked trees and matched literal substrings. Callers got
//! different answers to the same question depending on which door they used.
//!
//! Two properties are structural rather than configurable:
//!
//! * **Streaming.** Files are read a line at a time without a whole-file
//!   allocation. A single pathological, newline-free line is explicitly
//!   refused after the bounded line budget rather than exhausting memory.
//! * **Deterministic order.** Directory entries are sorted before descending,
//!   so repeated searches return identical results and a bounded result set is
//!   a stable prefix rather than an accident of filesystem layout.

use std::path::{Path, PathBuf};

use super::error::FlintError;
use super::io::FlintIo;

/// One file to search: the path I/O uses, and the name reported to the caller.
/// They are tracked separately because the authorized path is a normalized
/// comparison identity — reporting it would lowercase output on Windows.
/// Display text is composed from the caller's own argument plus on-disk entry
/// names, which carry true case.
pub(crate) struct SearchTarget {
    pub(crate) path: PathBuf,
    pub(crate) display: String,
}

/// Keep verbatim paths for filesystem identity and authorization, but do not
/// expose them as reusable tool paths. Windows rejects mixed separators after
/// a `\\?\` prefix, so both boundaries normalize their own representation.
fn filesystem_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

fn reusable_display_path(raw: &str) -> String {
    #[cfg(windows)]
    {
        let normalized = raw.replace('/', "\\");
        let lower = normalized.to_ascii_lowercase();
        let reusable = if lower.starts_with(r"\\?\unc\") {
            format!(r"\\{}", &normalized[8..])
        } else if lower.starts_with(r"\\?\") {
            normalized[4..].to_string()
        } else {
            normalized
        };
        reusable.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        raw.to_string()
    }
}

fn join_display_path(parent: &str, entry: &str) -> String {
    let parent = reusable_display_path(parent);
    if parent.ends_with(['/', '\\']) {
        format!("{parent}{entry}")
    } else {
        format!("{parent}/{entry}")
    }
}

/// Why a file was not searched, and — the part that decides whether a result
/// may be read as "absent" — whether it could have contained a match at all.
///
/// Conflating these is what made the existing coverage flag useless: it counted
/// skipped images as coverage loss, fired on the majority of searches, and was
/// correctly ignored by everything downstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkipClass {
    /// Binary and other non-text content. A text pattern could not have
    /// matched, so completeness is unaffected.
    CannotMatch,
    /// Unreadable, permission-denied, or otherwise withheld text. The answer is
    /// genuinely incomplete and must say so.
    MightMatch,
}

pub(crate) struct SearchSkip {
    pub(crate) path: String,
    pub(crate) reason: String,
    pub(crate) class: SkipClass,
    pub(crate) size_bytes: Option<u64>,
}

/// How many lines of context to keep either side of a match.
///
/// Asymmetric because `grep -B3 -A20` is a real observed form: 150 weighted
/// invocations set the two dimensions independently, so one symmetric number
/// cannot represent the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextSpec {
    pub(crate) before: usize,
    pub(crate) after: usize,
    /// `-A0` asks for context and zero lines of it; absent asks for none. The
    /// two produce different output, so they are different requests.
    pub(crate) requested: bool,
}

impl ContextSpec {
    pub(crate) const NONE: Self = Self { before: 0, after: 0, requested: false };
    pub(crate) fn wanted(&self) -> bool {
        self.requested
    }
}

/// One line of a context-rendered result.
///
/// A FLAT, DEDUPLICATED stream rather than context hung off each hit. The
/// reference emits every selected line exactly once even when a match's
/// after-window overlaps the next match's before-window, and per-hit `before`
/// / `after` vectors cannot express that: two hits three lines apart with
/// `-C2` both claim the lines between them.
pub(crate) struct ContextLine {
    pub(crate) line: usize,
    pub(crate) text: String,
    /// Matching lines and context lines carry different separators in the
    /// reference's prefixed output (`3:match` vs `4-context`), so the
    /// distinction has to survive to the formatter.
    pub(crate) is_match: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SearchHit {
    pub(crate) display: String,
    pub(crate) line: usize,
    pub(crate) text: String,
    /// Populated only when the caller asks for context lines.
    pub(crate) before: Vec<String>,
    pub(crate) after: Vec<String>,
}

/// A resumable position in a sorted walk: the last file touched and how far
/// into it the previous page got. `line == usize::MAX` means that file was
/// finished, so the next page starts at the following file.
///
/// The walk is re-run rather than held open, so a cursor costs nothing to keep
/// and cannot go stale against a server-side session that has been dropped. It
/// is only meaningful because the walk order is sorted and therefore stable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchCursor {
    pub(crate) path: String,
    pub(crate) line: usize,
}

impl SearchCursor {
    pub(crate) fn encode(&self) -> String {
        format!("{}:{}", self.line, self.path)
    }

    pub(crate) fn decode(value: &str) -> Option<Self> {
        let (line, path) = value.split_once(':')?;
        Some(Self { path: path.to_string(), line: line.parse().ok()? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FairSearchCursor {
    pub(crate) offset: usize,
    pub(crate) rank: u128,
    pub(crate) path: String,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum SearchPresentation<'a> {
    Canonical,
    Representative { after: Option<&'a FairSearchCursor> },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FairSearchKey {
    rank: u128,
    path: String,
    line: usize,
}

fn fair_search_rank(file_ordinal: usize, hit_ordinal: usize) -> u128 {
    let diagonal = (file_ordinal as u128).saturating_add(hit_ordinal as u128);
    diagonal
        .saturating_mul(diagonal.saturating_add(1))
        .saturating_div(2)
        .saturating_add(hit_ordinal as u128)
}

fn first_hit_at_or_after_rank(file_ordinal: usize, rank: u128) -> usize {
    if fair_search_rank(file_ordinal, 0) >= rank {
        return 0;
    }
    let mut low = 0usize;
    let mut high = 1usize;
    while fair_search_rank(file_ordinal, high) < rank {
        if high > usize::MAX / 2 {
            return usize::MAX;
        }
        low = high;
        high *= 2;
    }
    while low + 1 < high {
        let mid = low + (high - low) / 2;
        if fair_search_rank(file_ordinal, mid) < rank {
            low = mid;
        } else {
            high = mid;
        }
    }
    high
}

fn representative_branch(root_display: &str, target_display: &str) -> String {
    let root = root_display.trim_end_matches('/');
    let relative = target_display
        .strip_prefix(root)
        .unwrap_or(target_display)
        .trim_start_matches('/');
    relative
        .split('/')
        .next()
        .filter(|component| !component.is_empty())
        .unwrap_or(target_display)
        .to_string()
}

pub(crate) enum FileOutcome {
    Text {
        hits: Vec<SearchHit>,
        count: usize,
        /// Line numbers of every match, bounded, carrying no text.
        ///
        /// `hits` is capped by the caller's `max_hits` — paths mode asks for
        /// one — but the loop reads the whole file either way and tests every
        /// line, so the rest of the match positions were computed and thrown
        /// away. Keeping the numbers costs a `usize` each and is what lets a
        /// caller answer "where do I read?" instead of only "does it match?".
        match_lines: Vec<usize>,
        /// Every line the caller's context request selects, in file order,
        /// each appearing once. Empty unless a context was asked for.
        context: Vec<ContextLine>,
    },
    /// The data contains a NUL byte.
    ///
    /// `count` is the number of SELECTED lines, and it is only meaningful when
    /// the caller asked for it: `BinaryPolicy::Skip` stops at the probe and
    /// reports 0 without ever running the pattern, because a caller that only
    /// wants to say "skipped a binary" must not pay to scan one.
    Binary { count: usize },
    Unreadable(String),
    Interrupted(FlintError),
}

/// What a caller wants done about NUL-bearing input.
///
/// Three callers, three genuinely different needs, so this is a parameter
/// rather than a default: the native search tool wants the cheap skip, `grep`
/// without `-a` must answer whether the binary MATCHES, and `grep -a` must not
/// look for NUL bytes at all.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryPolicy {
    /// Probe the head of the file and stop there. Cheapest, and the pattern
    /// never runs, so `Binary { count: 0 }` means "not scanned", not "no match".
    Skip,
    /// Detect, then keep scanning so the count is real.
    ///
    /// The reference prints `Binary file NAME matches` only when a line
    /// actually matched, and answers `-c` with the true count, so it scans the
    /// file too. `exact_count` says whether the whole file must be read: with
    /// `-c` it must, otherwise the scan stops at the first match, which bounds
    /// the usual case to the distance to that match.
    ///
    /// DISCLOSED DIVERGENCE. This mode's rule is "the file contains a NUL".
    /// The reference's is "a NUL appeared in the data it had buffered when it
    /// decided", and bisecting that boundary on the reference build puts it
    /// between 20KB and 80KB -- its initial read buffer:
    ///
    ///   NUL offset       3KB     20KB    80KB    140KB
    ///   reference        binary  binary  prints  prints
    ///   this rule        binary  binary  binary  binary
    ///   the 1024 probe   prints  prints  prints  prints
    ///
    /// The head probe diverged on ordinary small files; this diverges only
    /// above the buffer, on a file whose ONLY NUL sits past it. Neither rule
    /// reproduces the reference exactly -- a fixed window diverges on the
    /// mirror case, where the NUL is past the buffer and the match after it --
    /// and matching it means replicating one build's buffer sizing. `-a`
    /// bypasses the whole question, which is where the observed demand is.
    Report { exact_count: bool },
    /// `-a` / `--text`. No detection at all: every line is a line.
    AsText,
}

/// Enough line numbers to aim several ranged reads, few enough that a file with
/// thousands of matches cannot bloat the answer it is meant to keep small.
const MAX_REPORTED_MATCH_LINES: usize = 32;
// A .asar/other binary with no line breaks must not turn one grep invocation
// into a gigabyte-scale allocation and regex match. Failure is explicit.
const MAX_SEARCH_LINE_BYTES: usize = 16 * 1024 * 1024;

fn read_bounded_search_line<R: std::io::BufRead>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> std::io::Result<usize> {
    use std::io::{BufRead, Read};
    let read = reader
        .take((MAX_SEARCH_LINE_BYTES + 1) as u64)
        .read_until(b'\n', buffer)?;
    if buffer.len() > MAX_SEARCH_LINE_BYTES
        || (buffer.len() == MAX_SEARCH_LINE_BYTES
            && buffer.last() != Some(&b'\n')
            && !reader.fill_buf()?.is_empty())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "search input has a line exceeding 16 MiB; extract the archive or search smaller source files",
        ));
    }
    Ok(read)
}

/// Walk `absolute` depth-first in sorted order, collecting files. `display` is
/// the reusable, non-verbatim caller-facing prefix; it is never used for I/O.
pub(crate) fn collect_targets(
    io: &FlintIo<'_>,
    absolute: &Path,
    display: &str,
    excluded: &[String],
    out: &mut Vec<SearchTarget>,
) -> Result<(), FlintError> {
    let absolute = filesystem_path(absolute);
    let display = reusable_display_path(display);
    let mut entries = io
        .read_dir(&absolute)?
        .into_iter()
        // A link the broker will not follow is not a search target and is not a
        // subtree to walk: resolving it is the whole of what it offers, and
        // that is exactly what is refused. Skipping it here keeps the walk off
        // a `metadata` call that can only be denied.
        .filter(|entry| entry.followable())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    entries.sort();
    for entry in entries {
        let child = absolute.join(&entry);
        let child_display = join_display_path(&display, &entry);
        let Ok(metadata) = io.metadata(&child) else {
            continue;
        };
        if metadata.is_dir() {
            if !excluded.iter().any(|name| *name == entry) {
                collect_targets(io, &child, &child_display, excluded, out)?;
            }
            continue;
        }
        out.push(SearchTarget { path: child, display: child_display });
    }
    Ok(())
}

/// Match one file, streaming. A bounded caller stops accumulating hit bodies
/// but still finishes classifying the file. `skip_selected_hits` discards that
/// many matching bodies while preserving the full match count.
pub(crate) fn match_file(
    io: &FlintIo<'_>,
    target: &SearchTarget,
    pattern: &regex::Regex,
    invert: bool,
    max_hits: Option<usize>,
    context_lines: usize,
    start_after_line: usize,
    skip_selected_hits: usize,
    spec: ContextSpec,
    binary: BinaryPolicy,
) -> FileOutcome {
    use std::io::{BufReader, Read};

    // The head probe is the CHEAP answer, and it is only cheap because it is
    // also incomplete: a NUL past the first kilobyte is invisible to it. That
    // is fine for a caller that only wants to skip binaries and wrong for one
    // that has to report them, which is why `Report` does not use it.
    if binary == BinaryPolicy::Skip {
        let probe_file = match io.open_read(&target.path) {
            Ok(file) => file,
            Err(error) => return FileOutcome::Unreadable(error.message),
        };
        let mut probe_reader = BufReader::new(probe_file);
        let mut probe = [0u8; 1024];
        let read = probe_reader.read(&mut probe).unwrap_or(0);
        if probe[..read].contains(&0) {
            return FileOutcome::Binary { count: 0 };
        }
    }

    let file = match io.open_read(&target.path) {
        Ok(file) => file,
        Err(error) => return FileOutcome::Unreadable(error.message),
    };
    let mut reader = BufReader::new(file);
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut count = 0usize;
    let mut match_lines: Vec<usize> = Vec::new();
    let mut index = 0usize;
    let mut buffer = Vec::new();
    // Trailing window for `before` context, and the indices of hits still
    // waiting for their `after` lines to arrive.
    let mut window: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut awaiting: Vec<usize> = Vec::new();
    // The context stream, and the trailing window feeding its `before` side.
    // `emitted_through` is what makes each line appear once: a line is only
    // ever pushed if it is past the last one already pushed.
    let mut context_out: Vec<ContextLine> = Vec::new();
    let mut before_window: std::collections::VecDeque<(usize, String)> =
        std::collections::VecDeque::new();
    let mut emitted_through = 0usize;
    let mut after_remaining = 0usize;
    let detect_binary = matches!(binary, BinaryPolicy::Report { .. });
    let exact_count = matches!(binary, BinaryPolicy::Report { exact_count: true });
    let mut is_binary = false;
    loop {
        if let Err(error) = io.assert_within_deadline_public() {
            return FileOutcome::Interrupted(error);
        }
        buffer.clear();
        match read_bounded_search_line(&mut reader, &mut buffer) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return FileOutcome::Interrupted(FlintError::runtime(
                    super::error::FlintErrorCode::ExecutionFailed,
                    error.to_string(),
                ));
            }
            Err(error) => return FileOutcome::Unreadable(error.to_string()),
        }
        if let Err(error) = io.assert_within_deadline_public() {
            return FileOutcome::Interrupted(error);
        }
        while matches!(buffer.last(), Some(b'\n') | Some(b'\r')) {
            buffer.pop();
        }
        // Tested on the BYTES, before the lossy decode: a NUL is a byte
        // fact, and once this is a `String` every undecodable byte looks alike.
        if !is_binary && detect_binary && buffer.contains(&0) {
            is_binary = true;
            // Nothing collected so far may be emitted. The reference prints
            // ONE message for the file, not the lines it had already read when
            // it still thought the file was text.
            hits.clear();
            match_lines.clear();
            context_out.clear();
            awaiting.clear();
        }
        let line = String::from_utf8_lossy(&buffer).into_owned();
        index += 1;
        // Feed any hit still collecting trailing context.
        awaiting.retain(|hit_index| {
            let hit = &mut hits[*hit_index];
            if hit.after.len() < context_lines {
                hit.after.push(line.clone());
            }
            hit.after.len() < context_lines
        });
        let selected = index > start_after_line && (pattern.is_match(&line) != invert);
        if let Err(error) = io.assert_within_deadline_public() {
            return FileOutcome::Interrupted(error);
        }
        if spec.wanted() {
            if selected {
                // Flush the before-window first, skipping anything already
                // emitted -- that skip is the overlap rule.
                for (number, text) in before_window.iter() {
                    if *number > emitted_through {
                        context_out.push(ContextLine {
                            line: *number,
                            text: text.clone(),
                            is_match: false,
                        });
                        emitted_through = *number;
                    }
                }
                context_out.push(ContextLine {
                    line: index,
                    text: line.clone(),
                    is_match: true,
                });
                emitted_through = index;
                after_remaining = spec.after;
            } else if after_remaining > 0 {
                context_out.push(ContextLine {
                    line: index,
                    text: line.clone(),
                    is_match: false,
                });
                emitted_through = index;
                after_remaining -= 1;
            }
            before_window.push_back((index, line.clone()));
            while before_window.len() > spec.before {
                before_window.pop_front();
            }
        }
        if selected && is_binary {
            // A binary file's ANSWER is a count, never a line: the reference
            // prints one message and `-c` prints a number, so nothing here
            // needs the text and none of it is kept.
            count += 1;
            if !exact_count {
                // Only `-c` needs the rest of the file. Everything else --
                // the message, `-l`, the exit status -- is settled by the
                // first match, so a 110MB executable is read up to it and no
                // further.
                break;
            }
            continue;
        }
        if selected {
            let selected_ordinal = count;
            count += 1;
            if match_lines.len() < MAX_REPORTED_MATCH_LINES {
                match_lines.push(index);
            }
            if selected_ordinal >= skip_selected_hits
                && max_hits.is_none_or(|limit| hits.len() < limit)
            {
                hits.push(SearchHit {
                    display: target.display.clone(),
                    line: index,
                    text: line.clone(),
                    before: window.iter().cloned().collect(),
                    after: Vec::new(),
                });
                if context_lines > 0 {
                    awaiting.push(hits.len() - 1);
                }
            }
        }
        if context_lines > 0 {
            window.push_back(line);
            while window.len() > context_lines {
                window.pop_front();
            }
        }
    }
    if is_binary {
        return FileOutcome::Binary { count };
    }
    FileOutcome::Text { hits, count, match_lines, context: context_out }
}

/// What the caller wants back. Most searches that hit the cap did not want
/// four thousand line bodies — they wanted to know where to look, or whether
/// there was anything to look at. Asking those questions should not cost the
/// context of asking the expensive one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchMode {
    /// Matching lines, paged.
    Matches,
    /// Total match count only. Reads every file, returns no bodies, so a caller
    /// can size a search before committing context to it.
    Count,
    /// One entry per file containing a match, no line bodies.
    Paths,
}

/// Budget for one host-side search. `max_matches` bounds returned evidence.
/// Callers that treat it as presentation-only continue acquisition until the
/// file/byte safety bounds or eligible-tree exhaustion.
pub(crate) struct SearchCaps {
    pub(crate) max_matches: usize,
    pub(crate) match_cap_is_presentation_only: bool,
    pub(crate) max_files: u32,
    pub(crate) max_bytes: u64,
}

pub(crate) struct SearchReport {
    pub(crate) hits: Vec<SearchHit>,
    /// Every match seen, including those not returned. In `Matches` mode this
    /// exceeds `hits.len()` exactly when the page was truncated.
    pub(crate) total_matches: usize,
    pub(crate) scanned_files: u32,
    pub(crate) walked_bytes: u64,
    pub(crate) skips: Vec<SearchSkip>,
    /// Acquisition stopped before the eligible target set was exhausted.
    pub(crate) truncated: bool,
    /// More canonical matches were acquired than this response can present.
    pub(crate) presentation_truncated: bool,
    /// Where canonical acquisition resumes after a safety bound, or where the
    /// next canonical presentation page starts for canonical callers.
    pub(crate) next_cursor: Option<SearchCursor>,
    /// Representative presentation continuation. This is separate from the
    /// canonical acquisition cursor because a fair page is not a lexical prefix.
    pub(crate) next_fair_cursor: Option<FairSearchCursor>,
    /// Per file, the lines its matches fell on. Populated in `Paths` mode only,
    /// where one hit per file is returned and the rest of the positions would
    /// otherwise be discarded after being computed.
    pub(crate) match_lines: Vec<(String, Vec<usize>)>,
}

impl SearchReport {
    /// Every file that *could* have contained a match was searched. Binary
    /// content is not coverage loss; withheld text is.
    pub(crate) fn complete(&self) -> bool {
        !self.truncated
            && !self
                .skips
                .iter()
                .any(|skip| skip.class == SkipClass::MightMatch)
    }

    pub(crate) fn skipped(&self, class: SkipClass) -> usize {
        self.skips.iter().filter(|skip| skip.class == class).count()
    }
}

/// Host-side entry point: authorize the tree, walk it, match it. Used by
/// Code Dweller's `search_files` so the native tool and the shell builtin
/// cannot disagree about what a pattern means or which files are searchable.
pub(crate) fn search_tree(
    host: &dyn super::host::FlintHost,
    root: &Path,
    display: &str,
    pattern: &regex::Regex,
    excluded: &[String],
    caps: &SearchCaps,
    resume: Option<&SearchCursor>,
    context_lines: usize,
    mode: SearchMode,
    presentation: SearchPresentation<'_>,
) -> Result<SearchReport, FlintError> {
    use super::io::EffectKind;
    let root = filesystem_path(root);
    let display = reusable_display_path(display);
    let io = FlintIo::new(host);
    io.authorize_tree(EffectKind::Read, &root);

    let mut targets = Vec::new();
    let single_file = io.metadata(&root).map(|meta| meta.is_file()).unwrap_or(false);
    if single_file {
        targets.push(SearchTarget { path: root.to_path_buf(), display: display.clone() });
    } else {
        collect_targets(&io, &root, &display, excluded, &mut targets)?;
    }

    // Resume: the walk order is sorted, so everything before the cursor's file
    // was already returned on an earlier page.
    if let Some(cursor) = resume {
        targets.retain(|target| {
            target.display.as_str() > cursor.path.as_str()
                || (target.display == cursor.path && cursor.line != usize::MAX)
        });
    }

    let mut report = SearchReport {
        hits: Vec::new(),
        total_matches: 0,
        match_lines: Vec::new(),
        scanned_files: 0,
        walked_bytes: 0,
        skips: Vec::new(),
        truncated: false,
        presentation_truncated: false,
        next_cursor: None,
        next_fair_cursor: None,
    };
    let representative_after = match presentation {
        SearchPresentation::Canonical => None,
        SearchPresentation::Representative { after } => after,
    };
    let representative = matches!(presentation, SearchPresentation::Representative { .. });
    let mut fair_hits = std::collections::BTreeMap::<FairSearchKey, SearchHit>::new();
    let mut canonical_hits_if_small = Vec::new();
    let mut current_branch: Option<String> = None;
    let mut matching_file_ordinal = 0usize;
    let mut position: Option<SearchCursor> = None;
    let mut page_cursor: Option<SearchCursor> = None;
    for target in &targets {
        // Count mode reads everything: a total that stopped early is not a
        // total. Only the file and byte budgets still apply.
        if (!caps.match_cap_is_presentation_only
            && mode != SearchMode::Count
            && report.hits.len() >= caps.max_matches)
            || report.scanned_files >= caps.max_files
            || report.walked_bytes >= caps.max_bytes
        {
            report.truncated = true;
            break;
        }
        let file_ordinal = if representative {
            let branch = representative_branch(&display, &target.display);
            if current_branch.as_ref() != Some(&branch) {
                current_branch = Some(branch);
                matching_file_ordinal = 0;
            }
            matching_file_ordinal
        } else {
            0
        };
        let start_after = resume
            .filter(|cursor| cursor.path == target.display && cursor.line != usize::MAX)
            .map(|cursor| cursor.line)
            .unwrap_or(0);
        // Size is read here for the skip records below, but the byte budget is
        // NOT charged yet: a file's size is only spent once we actually read
        // it. Charging before `match_file` billed the walk for files it then
        // declined to open, and a binary costs a `stat` regardless of how
        // large it is. One 110MB `bun.exe` sitting in a config directory could
        // therefore exhaust the entire 64MB allowance without a byte being
        // searched, ending the walk before it reached any real source — which
        // surfaced as `matchCount: 0`, indistinguishable from "no matches".
        let size = io.metadata(&target.path).map(|meta| meta.len()).unwrap_or(0);
        let skip_selected_hits = if representative && mode == SearchMode::Matches {
            representative_after
                .map(|cursor| first_hit_at_or_after_rank(file_ordinal, cursor.rank))
                .unwrap_or(0)
        } else {
            0
        };
        let remaining = match mode {
            SearchMode::Matches if representative => Some(caps.max_matches.saturating_add(1)),
            SearchMode::Matches => Some(caps.max_matches.saturating_sub(report.hits.len())),
            SearchMode::Count => Some(0),
            SearchMode::Paths => {
                if caps.match_cap_is_presentation_only && report.hits.len() >= caps.max_matches {
                    Some(0)
                } else {
                    Some(1)
                }
            }
        };
        match match_file(&io, target, pattern, false, remaining, context_lines, start_after, skip_selected_hits, ContextSpec::NONE, BinaryPolicy::Skip)
        {
            FileOutcome::Text { hits, count, match_lines, context: _ } => {
                // Paths mode returns one hit per file, so without this the only
                // position a caller learns is where the scan happened to stop
                // first. These cost nothing — the loop tested every line anyway.
                if mode == SearchMode::Paths && count > 0 {
                    report.match_lines.push((target.display.clone(), match_lines));
                }
                // Charged alongside `scanned_files` so both budgets describe
                // the same thing: work actually done.
                report.walked_bytes = report.walked_bytes.saturating_add(size);
                report.scanned_files += 1;
                report.total_matches += count;
                if representative && mode == SearchMode::Matches {
                    if representative_after.is_none() {
                        if report.total_matches <= caps.max_matches {
                            canonical_hits_if_small.extend(hits.iter().cloned());
                        } else {
                            canonical_hits_if_small.clear();
                        }
                    }
                    if count > 0 {
                        matching_file_ordinal = matching_file_ordinal.saturating_add(1);
                    }
                    let after_key = representative_after.map(|cursor| FairSearchKey {
                        rank: cursor.rank,
                        path: cursor.path.clone(),
                        line: cursor.line,
                    });
                    for (index, hit) in hits.into_iter().enumerate() {
                        let hit_ordinal = skip_selected_hits.saturating_add(index);
                        let key = FairSearchKey {
                            rank: fair_search_rank(file_ordinal, hit_ordinal),
                            path: hit.display.clone(),
                            line: hit.line,
                        };
                        if after_key.as_ref().is_some_and(|after| key <= *after) {
                            continue;
                        }
                        fair_hits.insert(key, hit);
                        if fair_hits.len() > caps.max_matches {
                            fair_hits.pop_last();
                        }
                    }
                    position = Some(SearchCursor { path: target.display.clone(), line: usize::MAX });
                    continue;
                }
                // Paths and Count deliberately return less than the file holds,
                // so neither is mid-file truncation.
                let returned = if mode == SearchMode::Matches { hits.len() } else { count };
                let last_line = hits.last().map(|hit| hit.line);
                let page_omitted = match mode {
                    SearchMode::Matches => returned < count,
                    SearchMode::Paths => count > 0 && hits.is_empty() && report.hits.len() >= caps.max_matches,
                    SearchMode::Count => false,
                };
                report.hits.extend(hits);
                if caps.match_cap_is_presentation_only {
                    if let Some(line) = last_line {
                        page_cursor = Some(SearchCursor {
                            path: target.display.clone(),
                            line: if mode == SearchMode::Paths { usize::MAX } else { line },
                        });
                    }
                    report.presentation_truncated |= page_omitted;
                    position = Some(SearchCursor { path: target.display.clone(), line: usize::MAX });
                } else {
                    // Fewer hits returned than the file holds means this page
                    // stopped mid-file; the next one resumes after that line
                    // rather than re-reporting it.
                    position = Some(if returned < count {
                        report.truncated = true;
                        SearchCursor {
                            path: target.display.clone(),
                            line: last_line.unwrap_or(0),
                        }
                    } else {
                        SearchCursor { path: target.display.clone(), line: usize::MAX }
                    });
                    if report.truncated {
                        break;
                    }
                }
            }
            FileOutcome::Binary { .. } => report.skips.push(SearchSkip {
                path: target.display.clone(),
                reason: "Binary file".to_string(),
                class: SkipClass::CannotMatch,
                size_bytes: Some(size),
            }),
            FileOutcome::Unreadable(reason) => report.skips.push(SearchSkip {
                path: target.display.clone(),
                reason,
                class: SkipClass::MightMatch,
                size_bytes: Some(size),
            }),
            FileOutcome::Interrupted(error) => return Err(error),
        }
    }
    if representative {
        if representative_after.is_none() && report.total_matches <= caps.max_matches {
            report.hits = canonical_hits_if_small;
        } else {
            let prior_offset = representative_after.map(|cursor| cursor.offset).unwrap_or(0);
            let returned = fair_hits.len();
            let last_key = fair_hits.last_key_value().map(|(key, _)| key.clone());
            report.hits = fair_hits.into_values().collect();
            let emitted = prior_offset.saturating_add(returned);
            report.presentation_truncated = report.total_matches > emitted;
            if report.presentation_truncated {
                if let Some(key) = last_key {
                    report.next_fair_cursor = Some(FairSearchCursor {
                        offset: emitted,
                        rank: key.rank,
                        path: key.path,
                        line: key.line,
                    });
                }
            }
        }
    }
    // An acquisition cursor is only meaningful if there is more to read.
    // Truncating on the very last file with nothing left behind it is complete.
    if report.truncated {
        let exhausted = position
            .as_ref()
            .is_some_and(|cursor| cursor.line == usize::MAX)
            && targets
                .last()
                .is_some_and(|last| position.as_ref().is_some_and(|c| c.path == last.display));
        if exhausted {
            report.truncated = false;
        } else {
            report.next_cursor = position;
        }
    }
    if !representative
        && caps.match_cap_is_presentation_only
        && report.presentation_truncated
        && !report.truncated
    {
        report.next_cursor = page_cursor;
    }
    Ok(report)
}

/// Compile a caller-supplied pattern. `literal` escapes it so a caller that
/// genuinely wants substring semantics can ask for them — the one thing that
/// must never happen is a regex silently degrading into a substring, because
/// the zero matches that produces are indistinguishable from a true absence.
pub(crate) fn compile(
    pattern: &str,
    literal: bool,
    case_insensitive: bool,
) -> Result<regex::Regex, regex::Error> {
    let source = if literal {
        regex::escape(pattern)
    } else {
        pattern.to_string()
    };
    regex::RegexBuilder::new(&source)
        .case_insensitive(case_insensitive)
        .build()
}

// ---------------------------------------------------------------------------
// Lowered native operations (SEARCH-UNIFY-002)
// ---------------------------------------------------------------------------
//
// Code Dweller's file tools run their reads through Flint's broker rather than
// beside it. Nothing about the tool contract changes; what changes is that
// containment, authorization and evidence come from one implementation instead
// of two, and that ~4,300 operations a week become exercise for the runtime
// under test rather than traffic routed around it.

/// One directory level, sorted, with `excluded` names pruned. Sorted order is
/// the same guarantee the search walk makes: identical input, identical output.
pub(crate) fn list_directory(
    host: &dyn super::host::FlintHost,
    path: &Path,
    excluded: &[String],
    limit: usize,
) -> Result<Vec<(String, bool)>, FlintError> {
    use super::io::EffectKind;
    let io = FlintIo::new(host);
    io.authorize_path(EffectKind::Read, path);
    let mut entries = Vec::new();
    for entry in io.read_dir(path)? {
        let name = entry.file_name().to_string_lossy().to_string();
        let is_dir = entry.is_dir();
        if is_dir && excluded.iter().any(|skip| *skip == name) {
            continue;
        }
        entries.push((name, is_dir));
    }
    entries.sort();
    entries.truncate(limit);
    Ok(entries)
}

/// A 1-indexed inclusive line range, streamed. Reading line 40,000 of a large
/// file costs the lines before it in time, never in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoundedLine(pub String, pub u64, pub Option<u64>, pub usize);

fn lossy_prefix_with_source_bytes(bytes: &[u8], max_chars: usize) -> (String, usize) {
    if max_chars == 0 || bytes.is_empty() {
        return (String::new(), 0);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        let boundary = text
            .char_indices()
            .nth(max_chars)
            .map(|(index, _)| index)
            .unwrap_or(text.len());
        return (text[..boundary].to_string(), boundary);
    }

    let mut output = String::new();
    let mut source_index = 0usize;
    let mut chars = 0usize;
    while source_index < bytes.len() && chars < max_chars {
        match std::str::from_utf8(&bytes[source_index..]) {
            Ok(valid) => {
                let remaining = max_chars - chars;
                let boundary = valid
                    .char_indices()
                    .nth(remaining)
                    .map(|(index, _)| index)
                    .unwrap_or(valid.len());
                output.push_str(&valid[..boundary]);
                source_index += boundary;
                break;
            }
            Err(error) => {
                let valid_len = error.valid_up_to();
                if valid_len > 0 {
                    let valid = unsafe {
                        std::str::from_utf8_unchecked(
                            &bytes[source_index..source_index.saturating_add(valid_len)],
                        )
                    };
                    let remaining = max_chars - chars;
                    let boundary = valid
                        .char_indices()
                        .nth(remaining)
                        .map(|(index, _)| index)
                        .unwrap_or(valid.len());
                    output.push_str(&valid[..boundary]);
                    chars += valid[..boundary].chars().count();
                    source_index += boundary;
                    if boundary < valid_len || chars >= max_chars {
                        break;
                    }
                }
                if chars >= max_chars || source_index >= bytes.len() {
                    break;
                }
                let invalid_len = error.error_len().unwrap_or(bytes.len() - source_index);
                output.push('\u{FFFD}');
                chars += 1;
                source_index = source_index.saturating_add(invalid_len);
            }
        }
    }
    (output, source_index)
}

pub(crate) fn read_line_range_from_reader<R: std::io::BufRead>(
    reader: &mut R,
    start: usize,
    end: usize,
    max_line_chars: usize,
) -> std::io::Result<(Vec<BoundedLine>, usize)> {
    let retained_limit = max_line_chars.saturating_mul(4).saturating_add(4);
    let mut lines = Vec::new();
    let mut total = 0usize;
    let mut source_offset = 0u64;

    loop {
        let line_number = total.saturating_add(1);
        let capture = line_number >= start && line_number <= end;
        let line_start = source_offset;
        let mut retained = Vec::with_capacity(if capture { retained_limit.min(8 * 1024) } else { 0 });
        let mut source_line_bytes = 0usize;
        let mut last_content_byte = None;
        let mut saw_any = false;

        loop {
            let buffer = reader.fill_buf()?;
            if buffer.is_empty() {
                break;
            }
            saw_any = true;
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let consumed = newline.map(|index| index + 1).unwrap_or(buffer.len());
            let content_len = newline.unwrap_or(consumed);
            if content_len > 0 {
                last_content_byte = Some(buffer[content_len - 1]);
                source_line_bytes = source_line_bytes.saturating_add(content_len);
                if capture && retained.len() < retained_limit {
                    let keep = (retained_limit - retained.len()).min(content_len);
                    retained.extend_from_slice(&buffer[..keep]);
                }
            }
            source_offset = source_offset.saturating_add(consumed as u64);
            reader.consume(consumed);
            if newline.is_some() {
                break;
            }
        }

        if !saw_any {
            break;
        }
        if last_content_byte == Some(b'\r') {
            source_line_bytes = source_line_bytes.saturating_sub(1);
            if retained.len() == source_line_bytes.saturating_add(1)
                && retained.last() == Some(&b'\r')
            {
                retained.pop();
            }
        }
        total = total.saturating_add(1);
        if capture {
            let (text, kept_source_bytes) =
                lossy_prefix_with_source_bytes(&retained, max_line_chars);
            let shortened = source_line_bytes > kept_source_bytes;
            lines.push(BoundedLine(
                text,
                line_start,
                shortened.then_some(line_start.saturating_add(kept_source_bytes as u64)),
                source_line_bytes.saturating_sub(kept_source_bytes),
            ));
        }
    }
    Ok((lines, total))
}

pub(crate) fn read_line_range(
    host: &dyn super::host::FlintHost,
    path: &Path,
    start: usize,
    end: usize,
    max_line_chars: usize,
) -> Result<(Vec<BoundedLine>, usize), FlintError> {
    use super::io::EffectKind;
    use std::io::BufReader;
    let io = FlintIo::new(host);
    io.authorize_path(EffectKind::Read, path);
    let mut reader = BufReader::new(io.open_read(path)?);
    read_line_range_from_reader(&mut reader, start, end, max_line_chars).map_err(|error| {
        FlintError::runtime(
            super::error::FlintErrorCode::ExecutionFailed,
            format!("read {}: {error}", path.display()),
        )
    })
}

/// Whole-file text read through the broker. Byte-identical to a direct read —
/// the point is that containment and authorization come from the same place as
/// every other file operation, not that the bytes differ.
pub(crate) fn read_text(
    host: &dyn super::host::FlintHost,
    path: &Path,
) -> Result<(String, u64), FlintError> {
    use super::io::EffectKind;
    let io = FlintIo::new(host);
    io.authorize_path(EffectKind::Read, path);
    let size = io.metadata(path)?.len();
    Ok((io.read_to_string(path)?, size))
}

/// Size of a file, brokered. Split out so a caller can decide whether a file is
/// worth reading before it is read.
pub(crate) fn file_size(
    host: &dyn super::host::FlintHost,
    path: &Path,
) -> Result<u64, FlintError> {
    use super::io::EffectKind;
    let io = FlintIo::new(host);
    io.authorize_path(EffectKind::Read, path);
    Ok(io.metadata(path)?.len())
}

/// How a caller-supplied `cursor` argument should be treated.
///
/// The distinction matters because two very different things arrive in this
/// field. A model on its FIRST call routinely fills an optional string with a
/// placeholder -- `""`, `"."`, `"null"` -- and there is no page to resume, so
/// refusing the call burns a turn for nothing. A value that looks like a cursor
/// this tool issued but does not parse is different: resuming from the
/// beginning would return page one forever and read as "no more matches".
///
/// In practice every `<digits>:<path>` value decodes into a usable position, so
/// what is left to handle is the placeholder: start from the beginning, and say
/// so in the result rather than swallowing it.
pub(crate) enum CursorArgument {
    None,
    Resume(SearchCursor),
    /// Not cursor-shaped. Start from the beginning and tell the caller why.
    Ignored(String),
}

pub(crate) fn interpret_cursor(raw: Option<&str>) -> CursorArgument {
    let Some(raw) = raw else {
        return CursorArgument::None;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return CursorArgument::None;
    }
    if let Some(cursor) = SearchCursor::decode(trimmed) {
        return CursorArgument::Resume(cursor);
    }
    // Anything `<digits>:<path>` decodes, and a stale path is still a valid
    // position in a sorted walk -- it simply resumes there. So there is no
    // "corrupted cursor" case to reject: either it is a position, or it is a
    // placeholder that should not cost the caller a turn.
    CursorArgument::Ignored(format!(
        "Ignored `cursor` {trimmed:?}: not a cursor this tool issued, so the search started from the beginning. Omit `cursor` on a first call; pass back `nextCursor` verbatim to continue."
    ))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn canonical_search_result_is_reusable_for_read_and_search() {
        let root = std::env::temp_dir().join(format!("flint-search-path-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("src").join("chatHistoryStore.ts");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "needle\n").unwrap();

        let canonical_root = root.canonicalize().unwrap();
        let host = super::super::host::StandaloneHost::new();
        let pattern = compile("needle", true, false).unwrap();
        let caps = SearchCaps {
            max_matches: 10,
            match_cap_is_presentation_only: false,
            max_files: 10,
            max_bytes: u64::MAX,
        };
        let first = search_tree(
            &host,
            &canonical_root,
            &canonical_root.to_string_lossy(),
            &pattern,
            &[],
            &caps,
            None,
            0,
            SearchMode::Matches,
            SearchPresentation::Canonical,
        )
        .unwrap();
        let returned = first.hits.first().unwrap().display.clone();

        let (text, _) = read_text(&host, Path::new(&returned)).unwrap();
        assert_eq!(text, "needle\n");
        let reused = search_tree(
            &host,
            Path::new(&returned),
            &returned,
            &pattern,
            &[],
            &caps,
            None,
            0,
            SearchMode::Matches,
            SearchPresentation::Canonical,
        )
        .unwrap();
        assert_eq!(reused.hits.len(), 1);
        assert!(!returned.starts_with(r"\\?\"));
        assert!(!returned.contains('\\'));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn presentation_only_match_cap_preserves_file_and_byte_acquisition_limits() {
        let root = std::env::temp_dir().join(format!("flint-search-safety-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "needle first\n").unwrap();
        fs::write(root.join("b.txt"), "needle second\n").unwrap();

        let canonical_root = root.canonicalize().unwrap();
        let host = super::super::host::StandaloneHost::new();
        let pattern = compile("needle", true, false).unwrap();
        let run = |max_files, max_bytes| {
            search_tree(
                &host,
                &canonical_root,
                &canonical_root.to_string_lossy(),
                &pattern,
                &[],
                &SearchCaps {
                    max_matches: 1,
                    match_cap_is_presentation_only: true,
                    max_files,
                    max_bytes,
                },
                None,
                0,
                SearchMode::Matches,
                SearchPresentation::Canonical,
            )
            .unwrap()
        };

        let file_limited = run(1, u64::MAX);
        assert_eq!(file_limited.scanned_files, 1);
        assert!(file_limited.truncated);
        assert!(!file_limited.complete());
        assert!(!file_limited.presentation_truncated);
        assert!(file_limited.next_cursor.is_some());

        let byte_limited = run(10, 1);
        assert_eq!(byte_limited.scanned_files, 1);
        assert!(byte_limited.walked_bytes > 1);
        assert!(byte_limited.truncated);
        assert!(!byte_limited.complete());
        assert!(!byte_limited.presentation_truncated);
        assert!(byte_limited.next_cursor.is_some());

        fs::write(root.join("a.txt"), "needle first\nneedle first-again\n").unwrap();
        let representative_limited = search_tree(
            &host,
            &canonical_root,
            &canonical_root.to_string_lossy(),
            &pattern,
            &[],
            &SearchCaps {
                max_matches: 1,
                match_cap_is_presentation_only: true,
                max_files: 1,
                max_bytes: u64::MAX,
            },
            None,
            0,
            SearchMode::Matches,
            SearchPresentation::Representative { after: None },
        )
        .unwrap();
        assert!(representative_limited.truncated);
        assert!(!representative_limited.complete());
        assert!(representative_limited.presentation_truncated);
        assert_eq!(representative_limited.total_matches, 2);
        assert_eq!(representative_limited.hits.len(), 1);
        assert!(representative_limited.next_cursor.is_some());
        assert!(representative_limited.next_fair_cursor.is_some());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_presentation_cap_preserves_all_acquired_candidates_and_the_acquisition_cursor() {
        let root = std::env::temp_dir().join(format!("flint-search-paths-safety-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "needle a\n").unwrap();
        fs::write(root.join("b.txt"), "needle b\n").unwrap();
        fs::write(root.join("c.txt"), "needle c\n").unwrap();

        let canonical_root = root.canonicalize().unwrap();
        let host = super::super::host::StandaloneHost::new();
        let pattern = compile("needle", true, false).unwrap();
        let report = search_tree(
            &host,
            &canonical_root,
            &canonical_root.to_string_lossy(),
            &pattern,
            &[],
            &SearchCaps {
                max_matches: 1,
                match_cap_is_presentation_only: true,
                max_files: 2,
                max_bytes: u64::MAX,
            },
            None,
            0,
            SearchMode::Paths,
            SearchPresentation::Canonical,
        )
        .unwrap();

        assert!(report.truncated, "the third file must remain undiscovered");
        assert!(!report.complete());
        assert!(report.presentation_truncated);
        assert_eq!(report.hits.len(), 1, "the visible canonical page stays bounded");
        assert_eq!(report.match_lines.len(), 2, "both acquired matching paths must remain candidates");
        let cursor = report.next_cursor.expect("the acquisition safety bound must remain resumable");
        assert!(
            cursor.path.replace('\\', "/").ends_with("/b.txt"),
            "the acquisition cursor must follow the last scanned file, not the last visible path: {}",
            cursor.path
        );

        fs::remove_dir_all(root).unwrap();
    }
}
