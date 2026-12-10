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

use std::{ffi::OsString, fs::File, path::{Path, PathBuf}, sync::Arc};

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
    if parent.is_empty() {
        entry.to_string()
    } else if parent.ends_with(['/', '\\']) {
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
    pub(crate) raw: Option<Vec<u8>>,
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
    pub(crate) raw: Option<Vec<u8>>,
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
        /// A selected record after the default binary-mode transition.
        binary_match: bool,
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
pub(super) enum BinaryPolicy<'a> {
    /// Native search's inexpensive head probe, independent of grep.
    Skip,
    /// Default grep detects NULs at a read-window boundary. Already selected
    /// text remains visible; only subsequent selected records are binary.
    Report { exact_count: bool, input_size: Option<u64>, stdin: bool, sizing: &'a mut GrepReadSizing },
    /// -a / --text: do not classify NUL-bearing input as binary.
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

/// Read-window sizing for the grep invocation, retained across operands.
/// Native GNU grep grows the input buffer when unfinished records or leading
/// context must survive a refill, and reuses that allocation for later files.
/// The physical record limit is independent of this sizing policy.
pub(super) struct GrepReadSizing {
    page: usize,
    capacity: usize,
    alignment: usize,
}

impl GrepReadSizing {
    pub(super) fn new() -> Self {
        // The pinned Windows GNU grep 3.0 runs under MSYS with a 64 KiB page.
        #[cfg(windows)]
        let page = 64 * 1024;
        #[cfg(unix)]
        let page = {
            let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if size > 0 { size as usize } else { 4096 }
        };
        #[cfg(not(any(windows, unix)))]
        let page = 4096;
        Self { page, capacity: 32768usize.div_ceil(page) * page, alignment: page }
    }

    fn read_size(&mut self, save: usize, remaining: Option<u64>, stdin: bool) -> usize {
        let needed = save.saturating_add(self.page);
        if self.capacity < needed && self.capacity < MAX_SEARCH_LINE_BYTES {
            let mut capacity = self.capacity;
            while capacity < needed && capacity < MAX_SEARCH_LINE_BYTES {
                capacity = capacity.saturating_mul(2).min(MAX_SEARCH_LINE_BYTES);
            }
            if let Some(remaining) = remaining {
                let useful = save.saturating_add(usize::try_from(remaining).unwrap_or(usize::MAX));
                if useful >= needed && useful < capacity { capacity = useful; }
            }
            self.capacity = capacity;
            // The first full 128 KiB growth in the measured MSYS grep 3.0
            // profile has this available alignment slack. It is a logical
            // read-window profile, not an assumption about Rust heap addresses.
            // Other growth sizes use page-aligned logical windows.
            self.alignment = if cfg!(windows) && capacity == 2 * self.page {
                if stdin { 44928 } else { 44912 }
            } else { self.page };
        }
        let available = (self.capacity + self.page - self.alignment) / self.page;
        let saved_pages = save.saturating_add(self.page - self.alignment) / self.page;
        available.saturating_sub(saved_pages).max(1) * self.page
    }
}

struct GrepWindow<'a> {
    sizing: &'a mut GrepReadSizing,
    input_size: Option<u64>,
    stdin: bool,
    offset: u64,
    physical_tail: usize,
    eof: bool,
}

impl GrepWindow<'_> {
    fn line_limit() -> FileOutcome {
        FileOutcome::Interrupted(FlintError::runtime(
            super::error::FlintErrorCode::ExecutionFailed,
            "search input has a line exceeding 16 MiB; extract the archive or search smaller source files",
        ))
    }

    // NUL separators must never bypass the pre-existing physical LF record
    // ceiling. Track bytes from the actual authorized stream, not transformed
    // logical records, including records split across refill boundaries.
    fn observe(&mut self, bytes: &[u8]) -> Result<(), FileOutcome> {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            self.physical_tail = self.physical_tail.saturating_add(part.len());
            if self.physical_tail > MAX_SEARCH_LINE_BYTES { return Err(Self::line_limit()); }
            if part.last() == Some(&b'\n') { self.physical_tail = 0; }
        }
        Ok(())
    }

    fn fill(
        &mut self, reader: &mut impl std::io::Read, buffer: &mut Vec<u8>,
        leading: usize, io: &FlintIo<'_>, interruptible: bool,
    ) -> Result<(), FileOutcome> {
        if self.eof { return Ok(()); }
        let save = buffer.len().saturating_add(leading);
        let remaining = self.input_size.map(|size| size.saturating_sub(self.offset));
        let requested = self.sizing.read_size(save, remaining, self.stdin);
        // At most the existing physical line bound plus its overflow probe.
        // Never allocate an unbounded GNU-sized window for long records.
        let requested = requested.min(MAX_SEARCH_LINE_BYTES + 1 - buffer.len());
        if requested == 0 { return Err(Self::line_limit()); }
        let start = buffer.len();
        buffer.try_reserve_exact(requested).map_err(|error| FileOutcome::Interrupted(
            FlintError::runtime(super::error::FlintErrorCode::ExecutionFailed,
                format!("search input buffer allocation failed: {error}"))))?;
        buffer.resize(start + requested, 0);
        let mut filled = 0;
        while filled < requested {
            if interruptible {
                io.assert_within_deadline_public().map_err(FileOutcome::Interrupted)?;
            }
            let n = match reader.read(&mut buffer[start+filled..start+requested]) {
                Ok(n) => n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(FileOutcome::Unreadable(error.to_string())),
            };
            if n == 0 { self.eof = true; break; }
            self.observe(&buffer[start+filled..start+filled+n])?;
            filled += n;
            self.offset = self.offset.saturating_add(n as u64);
        }
        buffer.truncate(start + filled);
        Ok(())
    }

    // A selected NUL-delimited record may end before its physical LF line.
    // Validate the remainder before an early binary exit, just as the original
    // bounded line reader did, without retaining that remainder in memory.
    fn finish_physical_line(
        &mut self, reader: &mut impl std::io::BufRead,
        io: &FlintIo<'_>, interruptible: bool,
    ) -> Result<(), FileOutcome> {
        while !self.eof && self.physical_tail != 0 {
            if interruptible {
                io.assert_within_deadline_public().map_err(FileOutcome::Interrupted)?;
            }
            let bytes = reader.fill_buf().map_err(|error| FileOutcome::Unreadable(error.to_string()))?;
            if bytes.is_empty() { self.eof = true; break; }
            let len = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |at| at+1);
            self.observe(&bytes[..len])?;
            reader.consume(len);
        }
        Ok(())
    }
}

/// Walk `absolute` depth-first in sorted order, collecting files. `display` is
/// the reusable, non-verbatim caller-facing prefix; it is never used for I/O.
pub(crate) fn collect_targets(
    io: &FlintIo<'_>,
    absolute: &Path,
    display: &str,
    excluded: &[String],
    follow_links: bool,
    out: &mut Vec<SearchTarget>,
    diagnostics: &mut Vec<String>,
) -> Result<(), FlintError> {
    fn walk(
        io: &FlintIo<'_>, absolute: &Path, display: &str, excluded: &[String],
        follow_links: bool, out: &mut Vec<SearchTarget>, diagnostics: &mut Vec<String>,
        ancestors: &mut Vec<PathBuf>,
    ) -> Result<(), FlintError> {
        io.assert_within_deadline_public()?;
        let absolute = filesystem_path(absolute);
        let display = reusable_display_path(display);
        let identity = io.canonicalize(&absolute)?;
        if ancestors.contains(&identity) {
            diagnostics.push(format!("grep: {display}: warning: recursive directory loop"));
            return Ok(());
        }
        ancestors.push(identity);
        let mut entries = io.read_dir(&absolute)?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            io.assert_within_deadline_public()?;
            if !entry.followable() || (entry.is_reparse() && !follow_links) { continue; }
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = absolute.join(&name);
            let child_display = join_display_path(&display, &name);
            if entry.is_dir() && excluded.iter().any(|p| super::io::glob_segment_matches_with(p, &name, true)) { continue; }
            let metadata = match io.metadata(&child) {
                Ok(metadata) => metadata,
                Err(error) if error.code == super::error::FlintErrorCode::IoDenied => return Err(error),
                Err(error) => {
                    diagnostics.push(super::builtins::grep_operand_diagnostic(&child_display, error)?);
                    continue;
                }
            };
            if metadata.is_dir() {
                if !excluded.iter().any(|p| super::io::glob_segment_matches_with(p, &name, true)) {
                    walk(io, &child, &child_display, excluded, follow_links, out, diagnostics, ancestors)?;
                }
            } else { out.push(SearchTarget { path: child, display: child_display }); }
        }
        ancestors.pop();
        Ok(())
    }
    walk(io, absolute, display, excluded, follow_links, out, diagnostics, &mut Vec::new())
}

/// Native search discovers the next candidate only when the scanner needs it.
/// The directory enumeration supplies ordinary entry types; reparse entries
/// still require verified metadata, and every file read is independently
/// authorized against its opened handle. No authority is cached here.
struct SearchWalk<'a, 'h> {
    io: &'a FlintIo<'h>,
    excluded: &'a [String],
    resume: Option<&'a SearchCursor>,
    stack: Vec<(String, Arc<File>, std::vec::IntoIter<super::io::FlintDirEntry>)>,
    single: Option<SearchTarget>,
    skips: Vec<SearchSkip>,
}

// The walk sorts names at each level, not complete path strings. In
// particular, a/child is visited before a.txt. Compare components so a
// continuation cannot silently skip that sibling (or re-read the subtree).
fn walk_order(left: &str, right: &str) -> std::cmp::Ordering {
    left.split('/').cmp(right.split('/'))
}

impl<'a, 'h> SearchWalk<'a, 'h> {
    fn new(io: &'a FlintIo<'h>, root: &Path, display: &str, excluded: &'a [String], resume: Option<&'a SearchCursor>) -> Result<Self, FlintError> {
        let mut walk = Self { io, excluded, resume, stack: Vec::new(), single: None, skips: Vec::new() };
        let is_file = match io.metadata(root) {
            Ok(meta) => meta.is_file(),
            Err(error) if error.read_authority_unavailable => return Err(error),
            Err(_) => false,
        };
        if is_file {
            walk.single = Some(SearchTarget { path: root.to_path_buf(), display: display.to_string() });
        } else {
            walk.push_directory(root, display.to_string(), None)?;
        }
        Ok(walk)
    }

    fn push_directory(&mut self, path: &Path, display: String, parent: Option<(&File, &std::ffi::OsStr)>) -> Result<(), FlintError> {
        let (directory, mut entries) = self.io.open_search_directory(path, parent)?;
        entries.retain(|entry| entry.followable());
        entries.sort_by_cached_key(|entry| entry.file_name().to_string_lossy().into_owned());
        self.stack.push((display, directory, entries.into_iter()));
        Ok(())
    }

    fn eligible(&self, display: &str) -> bool {
        self.resume.is_none_or(|cursor| walk_order(display, &cursor.path).is_gt()
            || (display == cursor.path && cursor.line != usize::MAX))
    }

    fn next_target(&mut self) -> Result<Option<(SearchTarget, Option<(Arc<File>, OsString)>)>, FlintError> {
        if let Some(target) = self.single.take() {
            return Ok(self.eligible(&target.display).then_some((target, None)));
        }
        while let Some((parent, directory, entries)) = self.stack.last_mut() {
            self.io.assert_within_deadline_public()?;
            let Some(entry) = entries.next() else { self.stack.pop(); continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            let display = join_display_path(parent, &name);
            let path = entry.path();
            let parent_handle = (!entry.is_reparse()).then(|| (Arc::clone(directory), entry.file_name()));
            let is_dir = if entry.is_reparse() {
                match self.io.metadata(&path) {
                    Ok(meta) => meta.is_dir(),
                    Err(error) if error.read_authority_unavailable => return Err(error),
                    Err(error) => {
                        self.skips.push(SearchSkip { path: display, reason: error.message, class: SkipClass::MightMatch, size_bytes: None });
                        continue;
                    }
                }
            } else {
                entry.is_dir()
            };
            if is_dir {
                if self.excluded.iter().any(|excluded| excluded == &name) {
                    continue;
                }
                // All descendants of this prefix sort before the resume file.
                // Avoid opening a directory whose entire subtree is behind it.
                let prefix = format!("{display}/");
                if self.resume.is_some_and(|cursor| walk_order(&display, &cursor.path).is_lt() && !cursor.path.starts_with(&prefix)) {
                    continue;
                }
                if let Err(error) = self.push_directory(&path, display.clone(), parent_handle.as_ref().map(|(handle, name)| (handle.as_ref(), name.as_os_str()))) {
                    if error.read_authority_unavailable || error.code == super::error::FlintErrorCode::TimedOut { return Err(error); }
                    self.skips.push(SearchSkip { path: display, reason: error.message, class: SkipClass::MightMatch, size_bytes: None });
                }
            } else if self.eligible(&display) {
                return Ok(Some((SearchTarget { path, display }, parent_handle)));
            }
        }
        Ok(None)
    }
}

type SearchParent = Option<(Arc<File>, OsString)>;

enum SearchInput {
    Unopened(SearchParent),
    Scanned(u64, FileOutcome),
    Skipped(String),
}

enum CandidateFailure {
    Fatal(FlintError),
    Skip(String),
}

fn prepare_search_file(io: &FlintIo<'_>, target: &SearchTarget, parent: &SearchParent) -> Result<(super::io::CommandReadFile, u64), CandidateFailure> {
    let file = io.open_search_file(&target.path, parent.as_ref().map(|(handle, name)| (handle.as_ref(), name.as_os_str())))
        .map_err(|error| if error.read_authority_unavailable { CandidateFailure::Fatal(error) } else { CandidateFailure::Skip(error.message) })?;
    let meta = file.metadata();
    if meta.is_file() {
        let len = meta.len();
        Ok((file, len))
    } else {
        Err(CandidateFailure::Skip("Search target is no longer a regular file".to_string()))
    }
}

// The coordinator alone admits files and reserves the existing file/byte
// budget. Workers only match an already-authorized handle. Results are
// consumed in traversal order, regardless of worker completion order.
struct ScanJob {
    target: SearchTarget,
    file: Arc<super::io::CommandReadFile>,
    reply: std::sync::mpsc::SyncSender<Option<FileOutcome>>,
}

enum PendingScanInput {
    Ready(SearchInput),
    Worker { size: u64, parent: SearchParent, file: Arc<super::io::CommandReadFile>, reply: std::sync::mpsc::Receiver<Option<FileOutcome>> },
}

struct PendingScan {
    target: SearchTarget,
    reserved_size: Option<u64>,
    input: PendingScanInput,
}

struct OrderedScanPool {
    sender: std::sync::mpsc::SyncSender<ScanJob>,
    pending: std::collections::VecDeque<PendingScan>,
    workers: usize,
    reserved_files: u32,
    reserved_bytes: u64,
    done: bool,
    fatal: Option<FlintError>,
}

impl OrderedScanPool {
    fn new<'scope, 'env>(scope: &'scope std::thread::Scope<'scope, 'env>, io: &'scope FlintIo<'_>, pattern: &'scope regex::Regex, max_hits: usize) -> Option<Self> {
        let count = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) / 4).clamp(1, 4);
        if count < 2 { return None; }
        // Rendezvous: no queue of authorized-but-not-started file reads.
        let (sender, receiver) = std::sync::mpsc::sync_channel::<ScanJob>(0);
        let receiver = Arc::new(std::sync::Mutex::new(receiver));
        let mut workers = 0;
        for index in 0..count {
            let receiver = Arc::clone(&receiver);
            let spawned = std::thread::Builder::new().name(format!("search-match-{index}")).spawn_scoped(scope, move || {
                loop {
                    let job = {
                        let receiver = receiver.lock().unwrap_or_else(|error| error.into_inner());
                        receiver.recv()
                    };
                    let Ok(job) = job else { break; };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        match_open_file(io, &job.target, job.file.as_ref(), pattern, false, Some(max_hits), 0, 0, 0, ContextSpec::NONE, BinaryPolicy::Skip)
                    })).ok();
                    let _ = job.reply.send(result);
                }
            });
            if spawned.is_err() { break; }
            workers += 1;
        }
        drop(receiver);
        if workers < 2 { return None; }
        Some(Self { sender, pending: Default::default(), workers, reserved_files: 0, reserved_bytes: 0, done: false, fatal: None })
    }

    fn next(&mut self, walk: &mut SearchWalk<'_, '_>, caps: &SearchCaps, report: &SearchReport, pattern: &regex::Regex) -> Result<Option<(SearchTarget, SearchInput)>, FlintError> {
        while !self.done && self.pending.len() < self.workers
            && report.scanned_files.saturating_add(self.reserved_files) < caps.max_files
            && report.walked_bytes.saturating_add(self.reserved_bytes) < caps.max_bytes
            // Limit speculative result memory as well as the thread count.
            && self.reserved_bytes < 4 * 1024 * 1024
        {
            let (target, parent) = match walk.next_target() {
                Ok(Some(candidate)) => candidate,
                Ok(None) => { self.done = true; break; }
                Err(error) => { self.fatal = Some(error); self.done = true; break; }
            };
            let (file, size) = match prepare_search_file(walk.io, &target, &parent) {
                Ok(prepared) => prepared,
                Err(CandidateFailure::Fatal(error)) => { self.fatal = Some(error); self.done = true; break; }
                Err(CandidateFailure::Skip(reason)) => {
                    self.pending.push_back(PendingScan { target, reserved_size: None, input: PendingScanInput::Ready(SearchInput::Skipped(reason)) });
                    continue;
                }
            };
            self.reserved_files += 1;
            self.reserved_bytes = self.reserved_bytes.saturating_add(size);
            let (reply, response) = std::sync::mpsc::sync_channel(1);
            let file = Arc::new(file);
            let job = ScanJob { target: SearchTarget { path: target.path.clone(), display: target.display.clone() }, file: Arc::clone(&file), reply };
            let input = match self.sender.send(job) {
                Ok(()) => PendingScanInput::Worker { size, parent, file, reply: response },
                Err(error) => {
                    // Accelerator failed before reading: use the same already
                    // verified handle and the original matcher synchronously.
                    let outcome = match_open_file(walk.io, &target, error.0.file.as_ref(), pattern, false, Some(caps.max_matches.saturating_add(1)), 0, 0, 0, ContextSpec::NONE, BinaryPolicy::Skip);
                    PendingScanInput::Ready(SearchInput::Scanned(size, outcome))
                }
            };
            self.pending.push_back(PendingScan { target, reserved_size: Some(size), input });
        }
        if let Some(pending) = self.pending.pop_front() {
            if let Some(size) = pending.reserved_size {
                self.reserved_files -= 1;
                self.reserved_bytes = self.reserved_bytes.saturating_sub(size);
            }
            let input = match pending.input {
                PendingScanInput::Ready(input) => input,
                PendingScanInput::Worker { size, parent, file, reply } => match reply.recv().ok().flatten() {
                    Some(outcome) => SearchInput::Scanned(size, outcome),
                    // Retain the verified object and its original budget
                    // reservation when an accelerator fails. A retry must
                    // not accidentally scan a replacement of a different size.
                    None => {
                        let reader = file.as_ref();
                        if reader.rewind().is_ok() {
                            SearchInput::Scanned(size, match_open_file(walk.io, &pending.target, reader, pattern, false, Some(caps.max_matches.saturating_add(1)), 0, 0, 0, ContextSpec::NONE, BinaryPolicy::Skip))
                        } else {
                            SearchInput::Unopened(parent)
                        }
                    },
                },
            };
            return Ok(Some((pending.target, input)));
        }
        if let Some(error) = self.fatal.take() { return Err(error); }
        if self.done { return Ok(None); }
        // The report loop still needs to know whether an eligible next file
        // exists after reaching a cap, but must not authorize/open that file.
        Ok(walk.next_target()?.map(|(target, parent)| (target, SearchInput::Unopened(parent))))
    }
}

/// Match one file, streaming. A bounded caller stops accumulating hit bodies
/// but still finishes classifying the file. `skip_selected_hits` discards that
/// many matching bodies while preserving the full match count.
pub(super) fn match_open_file(
    io: &FlintIo<'_>,
    target: &SearchTarget,
    file: impl std::io::Read,
    pattern: &regex::Regex,
    invert: bool,
    max_hits: Option<usize>,
    context_lines: usize,
    start_after_line: usize,
    skip_selected_hits: usize,
    spec: ContextSpec,
    binary: BinaryPolicy<'_>,
) -> FileOutcome {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(file);
    // Probe the same authorized handle and leave the buffer unconsumed, so
    // classification and matching cannot refer to different file instances.
    let native_skip = matches!(&binary, BinaryPolicy::Skip);
    if native_skip {
        match reader.fill_buf() {
            Ok(head) if head[..head.len().min(1024)].contains(&0) => return FileOutcome::Binary { count: 0 },
            Ok(_) => {},
            Err(error) => return FileOutcome::Unreadable(error.to_string()),
        }
    }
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
    let mut before_window: std::collections::VecDeque<(usize, String, Option<Vec<u8>>, usize)> =
        std::collections::VecDeque::new();
    let mut emitted_through = 0usize;
    let mut after_remaining = 0usize;
    let (mut grep_window, exact_count) = match binary {
        BinaryPolicy::Report { exact_count, input_size, stdin, sizing } =>
            (Some(GrepWindow { sizing, input_size, stdin, offset: 0, physical_tail: 0, eof: false }), exact_count),
        _ => (None, false),
    };
    let mut is_binary = false;
    let mut binary_match = false;
    let mut consumed = 0usize;
    let interruptible = io.has_active_interrupt_checks();
    'scan: loop {
        if interruptible {
            if let Err(error) = io.assert_within_deadline_public() {
                return FileOutcome::Interrupted(error);
            }
        }
        let scan_len = if let Some(window) = grep_window.as_mut() {
            if consumed > 0 { buffer.drain(..consumed); }
            let leading = if spec.wanted() && !is_binary {
                before_window.iter().filter(|(number, _, _, _)| *number > emitted_through)
                    .fold(0usize, |sum, (_, _, _, bytes)| sum.saturating_add(*bytes))
            } else { 0 };
            if let Err(outcome) = window.fill(&mut reader, &mut buffer, leading, io, interruptible) {
                return outcome;
            }
            if buffer.is_empty() { break; }
            if !is_binary && buffer.contains(&0) {
                is_binary = true;
                before_window.clear();
                awaiting.clear();
            }
            // The whole available window determines its classification, but
            // only complete records are selected until the actual end of input.
            let end = if window.eof { buffer.len() } else {
                buffer.iter().rposition(|b| *b == b'\n' || (is_binary && *b == 0))
                    .map_or(0, |at| at+1)
            };
            consumed = end;
            end
        } else {
            buffer.clear();
            match read_bounded_search_line(&mut reader, &mut buffer) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                    return FileOutcome::Interrupted(FlintError::runtime(
                        super::error::FlintErrorCode::ExecutionFailed, error.to_string()));
                }
                Err(error) => return FileOutcome::Unreadable(error.to_string()),
            }
            buffer.len()
        };
        if interruptible {
            if let Err(error) = io.assert_within_deadline_public() {
                return FileOutcome::Interrupted(error);
            }
        }
        if scan_len == 0 { continue; }
        let last_lf = buffer.iter().rposition(|b| *b == b'\n').map_or(0, |at| at+1);
        let mut record_end = 0usize;
        // GNU flushes pending trailing context after a binary refill only if
        // that refill has no selected record. Keep these additions provisional.
        let context_checkpoint = context_out.len();
        for mut record in buffer[..scan_len].split_inclusive(|b| *b == b'\n' || (is_binary && *b == 0)) {
            let record_bytes = record.len();
            record_end += record_bytes;
            while matches!(record.last(), Some(b'\n') | Some(b'\r'))
                || (is_binary && record.last() == Some(&0)) {
                record = &record[..record.len()-1];
            }
            // Most lines are valid UTF-8 and do not match. Borrow them for the
            // regex; allocate only for retained evidence, context or lossy text.
            let line = String::from_utf8_lossy(record);
            let raw = if !native_skip && matches!(line, std::borrow::Cow::Owned(_)) {
                Some(record.to_vec())
            } else { None };
            index += 1;
            // Feed any hit still collecting trailing context.
            awaiting.retain(|hit_index| {
                let hit = &mut hits[*hit_index];
                if hit.after.len() < context_lines {
                    hit.after.push(line.to_string());
                }
                hit.after.len() < context_lines
            });
            let selected = index > start_after_line && (pattern.is_match(&line) != invert);
            if interruptible {
                if let Err(error) = io.assert_within_deadline_public() {
                    return FileOutcome::Interrupted(error);
                }
            }
            if spec.wanted() && !is_binary {
                if selected {
                    // Flush the before-window first, skipping anything already
                    // emitted -- that skip is the overlap rule.
                    for (number, text, raw, _) in before_window.iter() {
                        if *number > emitted_through {
                            context_out.push(ContextLine {
                                line: *number,
                                text: text.clone(),
                                raw: raw.clone(),
                                is_match: false,
                            });
                            emitted_through = *number;
                        }
                    }
                    context_out.push(ContextLine {
                        line: index,
                        text: line.to_string(),
                        raw: raw.clone(),
                        is_match: true,
                    });
                    emitted_through = index;
                    after_remaining = spec.after;
                } else if after_remaining > 0 {
                    context_out.push(ContextLine {
                        line: index,
                        text: line.to_string(),
                        raw: raw.clone(),
                        is_match: false,
                    });
                    emitted_through = index;
                    after_remaining -= 1;
                }
                before_window.push_back((index, line.to_string(), raw.clone(), record_bytes));
                while before_window.len() > spec.before {
                    before_window.pop_front();
                }
            }
            if is_binary {
                if selected {
                    count += 1;
                    binary_match = true;
                    context_out.truncate(context_checkpoint);
                    after_remaining = 0;
                    if !exact_count {
                        if record_end > last_lf {
                            if let Some(window) = grep_window.as_mut() {
                                if let Err(outcome) = window.finish_physical_line(&mut reader, io, interruptible) {
                                    return outcome;
                                }
                            }
                        }
                        break 'scan;
                    }
                } else if spec.wanted() && after_remaining > 0 {
                    context_out.push(ContextLine { line: index, text: line.to_string(), raw, is_match: false });
                    after_remaining -= 1;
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
                        text: line.to_string(),
                        raw,
                        before: window.iter().cloned().collect(),
                        after: Vec::new(),
                    });
                    if context_lines > 0 {
                        awaiting.push(hits.len() - 1);
                    }
                }
            }
            if context_lines > 0 {
                window.push_back(line.into_owned());
                while window.len() > context_lines {
                    window.pop_front();
                }
            }
        }
    }
    FileOutcome::Text { hits, count, match_lines, context: context_out, binary_match }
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
    search_tree_with_parallelism(host, root, display, pattern, excluded, caps, resume, context_lines, mode, presentation, true)
}

fn search_tree_with_parallelism(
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
    parallel: bool,
) -> Result<SearchReport, FlintError> {
    use super::io::EffectKind;
    let root = filesystem_path(root);
    let display = reusable_display_path(display);
    let io = FlintIo::with_execution_budget(host, None, None);
    io.authorize_tree(EffectKind::Read, &root);

    let mut walk = SearchWalk::new(&io, &root, &display, excluded, resume)?;

    std::thread::scope(|scope| {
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
    // Only first-page representative matching has a per-file hit allowance
    // independent of earlier file results. All other modes/continuations
    // keep their established serial acquisition and pagination semantics.
    let mut scan_pool = if parallel && representative && representative_after.is_none()
        && resume.is_none() && context_lines == 0 && mode == SearchMode::Matches
        && caps.match_cap_is_presentation_only && caps.max_files > 1 && walk.single.is_none() {
        OrderedScanPool::new(scope, &io, pattern, caps.max_matches.saturating_add(1))
    } else { None };
    loop {
        let candidate = if let Some(pool) = scan_pool.as_mut() {
            pool.next(&mut walk, caps, &report, pattern)?
        } else {
            walk.next_target()?.map(|(target, parent)| (target, SearchInput::Unopened(parent)))
        };
        let Some((target, input)) = candidate else { break; };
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
        let (size, outcome) = match input {
            SearchInput::Scanned(size, outcome) => (size, outcome),
            SearchInput::Skipped(reason) => {
                report.skips.push(SearchSkip { path: target.display.clone(), reason, class: SkipClass::MightMatch, size_bytes: None });
                continue;
            }
            SearchInput::Unopened(parent) => match prepare_search_file(&io, &target, &parent) {
                Ok((file, size)) => (size, match_open_file(&io, &target, file, pattern, false, remaining, context_lines, start_after, skip_selected_hits, ContextSpec::NONE, BinaryPolicy::Skip)),
                Err(CandidateFailure::Fatal(error)) => return Err(error),
                Err(CandidateFailure::Skip(reason)) => {
                    report.skips.push(SearchSkip { path: target.display.clone(), reason, class: SkipClass::MightMatch, size_bytes: None });
                    continue;
                }
            },
        };
        match outcome {
            FileOutcome::Text { hits, count, match_lines, context: _, binary_match: _ } => {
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
    report.skips.append(&mut walk.skips);
    // The lazy walk only sets truncation when it finds another candidate after
    // reaching the budget, or when a file itself has unreturned matches.
    if report.truncated {
        report.next_cursor = position;
    }
    if !representative
        && caps.match_cap_is_presentation_only
        && report.presentation_truncated
        && !report.truncated
    {
        report.next_cursor = page_cursor;
    }
    Ok(report)
    })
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
    let io = FlintIo::with_execution_budget(host, None, None);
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

/// Native readers retain this verified handle through hashing, caching, and content reads.
pub(crate) fn open_read(host: &dyn super::host::FlintHost, path: &Path) -> Result<std::fs::File, FlintError> {
    let io = FlintIo::with_execution_budget(host, None, None);
    io.authorize_path(super::io::EffectKind::Read, path);
    io.open_physical_read(path)
}

pub(crate) fn open_read_tree(host: &dyn super::host::FlintHost, path: &Path) -> Result<super::io::FlintBoundReadTree, FlintError> {
    let io = FlintIo::with_execution_budget(host, None, None);
    io.authorize_path(super::io::EffectKind::Read, path);
    io.bind_read_tree(path)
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

    struct CountingReadHost {
        inner: super::super::host::StandaloneHost,
        checks: std::sync::Mutex<Vec<String>>,
        denied: Option<String>,
        authority_lost: Option<String>,
    }

    impl super::super::host::FlintHost for CountingReadHost {
        fn path_identity(&self, path: &Path) -> String { self.inner.path_identity(path) }
        fn normalize_path(&self, raw: &str) -> String { self.inner.normalize_path(raw) }
        fn identity_within(&self, target: &str, root: &str) -> bool { self.inner.identity_within(target, root) }
        fn authorize_egress(&self, _: &str, _: &str) -> Result<(), String> { Err("test host".into()) }
        fn capability_request(&self, _: &super::super::host::CapabilityRequest) {}
        fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> { self.inner.disk_space(path) }
        fn authorize_runtime_read(&self, _: &str, logical: &Path) -> std::io::Result<()> {
            let path = reusable_display_path(&logical.to_string_lossy());
            self.checks.lock().unwrap().push(path.clone());
            if self.authority_lost.as_ref().is_some_and(|name| path.ends_with(name)) {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
                    super::super::host::ReadAuthorityUnavailable("test owner authority lost".into())));
            }
            if self.denied.as_ref().is_some_and(|name| path.ends_with(name)) {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "test denied"));
            }
            Ok(())
        }
    }

    #[test]
    fn native_search_opens_each_file_once_and_stops_before_later_tree() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("z-later/subtree")).unwrap();
        fs::write(root.join("a.txt"), "needle first\n").unwrap();
        fs::write(root.join("b.txt"), "needle second\n").unwrap();
        fs::write(root.join("z-later/subtree/c.txt"), "needle later\n").unwrap();
        let host = CountingReadHost { inner: super::super::host::StandaloneHost::new(), checks: Default::default(), denied: None, authority_lost: None };
        let caps = SearchCaps { max_matches: 100, match_cap_is_presentation_only: true, max_files: 1, max_bytes: u64::MAX };
        let result = search_tree(&host, &root, &root.to_string_lossy(), &compile("needle", true, false).unwrap(), &[], &caps, None, 0, SearchMode::Matches, SearchPresentation::Canonical).unwrap();
        assert!(result.truncated && result.next_cursor.is_some());
        assert_eq!(result.total_matches, 1);
        let checks = host.checks.lock().unwrap();
        assert_eq!(checks.iter().filter(|p| p.ends_with("/a.txt")).count(), 2, "pre-open and bound-handle checks remain; no repeated metadata/probe opens");
        assert!(!checks.iter().any(|p| p.ends_with("/b.txt") || p.contains("/z-later")), "no authorization of unscanned later files");
    }

    #[test]
    fn native_search_keeps_ignored_cave_visible_and_denials_explicit_across_pages() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("the_cave")).unwrap();
        fs::write(root.join(".gitignore"), "the_cave/\n").unwrap();
        fs::write(root.join("a/child.txt"), "needle\n").unwrap();
        fs::write(root.join("a.txt"), "needle\n").unwrap();
        fs::write(root.join("the_cave/answer.txt"), "needle\n").unwrap();
        fs::write(root.join("the_cave/denied.txt"), "needle\n").unwrap();
        let host = CountingReadHost { inner: super::super::host::StandaloneHost::new(), checks: Default::default(), denied: Some("/denied.txt".into()), authority_lost: None };
        let caps = SearchCaps { max_matches: 100, match_cap_is_presentation_only: true, max_files: 1, max_bytes: u64::MAX };
        let pattern = compile("needle", true, false).unwrap();
        let mut cursor = None;
        let mut hits = Vec::new();
        let mut denied = false;
        for _ in 0..8 {
            let result = search_tree(&host, &root, &root.to_string_lossy(), &pattern, &[], &caps, cursor.as_ref(), 0, SearchMode::Matches, SearchPresentation::Canonical).unwrap();
            hits.extend(result.hits.iter().map(|hit| hit.display.clone()));
            denied |= result.skips.iter().any(|skip| skip.path.ends_with("/denied.txt") && skip.class == SkipClass::MightMatch);
            cursor = result.next_cursor;
            if cursor.is_none() { break; }
        }
        assert!(cursor.is_none(), "continuation terminates");
        assert_eq!(hits.len(), 3);
        assert!(hits[0].ends_with("/a/child.txt"));
        assert!(hits[1].ends_with("/a.txt"));
        assert!(hits[2].ends_with("/the_cave/answer.txt"));
        assert!(denied, "denied content must never become a match or a complete absence");
    }

    #[test]
    fn native_search_stops_on_owner_wide_authority_loss() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::write(root.join("a.txt"), "needle first\n").unwrap();
        fs::write(root.join("b.txt"), "needle denied\n").unwrap();
        for index in 0..512 {
            fs::write(root.join(format!("z-{index:04}.txt")), "needle later\n").unwrap();
        }
        let host = CountingReadHost { inner: super::super::host::StandaloneHost::new(), checks: Default::default(), denied: None, authority_lost: Some("/b.txt".into()) };
        let caps = SearchCaps { max_matches: 100, match_cap_is_presentation_only: true, max_files: 20_000, max_bytes: u64::MAX };
        let result = search_tree(&host, &root, &root.to_string_lossy(), &compile("needle", true, false).unwrap(), &[], &caps, None, 0, SearchMode::Matches, SearchPresentation::Canonical);
        let error = match result { Err(error) => error, Ok(_) => panic!("owner-wide loss must terminate search") };
        assert!(error.read_authority_unavailable);
        assert_eq!(error.code, super::super::error::FlintErrorCode::IoDenied);
        let checks = host.checks.lock().unwrap();
        assert_eq!(checks.iter().filter(|p| p.ends_with("/b.txt")).count(), 1);
        assert!(!checks.iter().any(|p| p.contains("/z-")), "no remaining files attempted after loss of authority");
    }

    #[test]
    fn parallel_search_matches_serial_results_and_budget_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("the_cave")).unwrap();
        fs::write(root.join("a.bin"), b"\0needle\0").unwrap();
        fs::write(root.join("b.txt"), "needle first\nneedle second\n").unwrap();
        fs::write(root.join("c-denied.txt"), "needle denied\n").unwrap();
        fs::write(root.join("d.txt"), "needle third\n").unwrap();
        fs::write(root.join("sub/e.txt"), "needle fourth\n").unwrap();
        fs::write(root.join("the_cave/f.txt"), "needle cave\n").unwrap();
        let pattern = compile("needle", true, false).unwrap();
        for (max_files, max_bytes) in [(20, u64::MAX), (2, u64::MAX), (20, 30), (20, 1)] {
            let caps = SearchCaps { max_matches: 2, match_cap_is_presentation_only: true, max_files, max_bytes };
            let run = |parallel| {
                let host = CountingReadHost { inner: super::super::host::StandaloneHost::new(), checks: Default::default(), denied: Some("/c-denied.txt".into()), authority_lost: None };
                let report = search_tree_with_parallelism(&host, &root, &root.to_string_lossy(), &pattern, &[], &caps, None, 0, SearchMode::Matches, SearchPresentation::Representative { after: None }, parallel).unwrap();
                let hits = report.hits.iter().map(|hit| (hit.display.clone(), hit.line, hit.text.clone())).collect::<Vec<_>>();
                let skips = report.skips.iter().map(|skip| (skip.path.clone(), skip.class, skip.size_bytes)).collect::<Vec<_>>();
                let summary = (report.total_matches, report.scanned_files, report.walked_bytes, report.complete(), report.truncated, report.presentation_truncated, report.next_cursor, report.next_fair_cursor, hits, skips);
                (summary, host.checks.into_inner().unwrap())
            };
            let (serial, serial_checks) = run(false);
            let (parallel, parallel_checks) = run(true);
            assert_eq!(serial, parallel, "file cap={max_files}, byte cap={max_bytes}");
            assert_eq!(serial_checks, parallel_checks, "parallel scanning must not open extra files beyond the serial budget");
        }
    }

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

        let text = std::io::read_to_string(open_read(&host, Path::new(&returned)).unwrap()).unwrap();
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
