//! `find` expression semantics, transferred from the pinned embedded
//! implementation (Code Dweller @ 3bacd37, certificates find-expression 40/40
//! and find-time-window 52/52).
//!
//! One parsed tree — `FindExpr` — is the only interpretation: operator
//! precedence is GNU's (`!` binds tightest, then AND by juxtaposition or
//! explicit `-a`, then `-o`), evaluation short-circuits exactly like the
//! reference, `-prune` suppresses descent when it is EVALUATED for an entry,
//! and the implicit `-print` wraps the WHOLE expression when no action other
//! than `-prune` appears anywhere in it.
//!
//! `-newermt` accepts exactly the timestamp forms agents actually emit —
//! `YYYY-MM-DD`, `YYYY-MM-DD HH:MM`, `YYYY-MM-DD HH:MM:SS` — interpreted in
//! the host's local timezone and compared STRICTLY newer. The reference
//! resolves local time through chrono's `Local.from_local_datetime` with
//! `Single` accepted, `Ambiguous(first, _)` taking the earlier instant, and
//! `None` refused. This workspace stays on its vendored offline dependency
//! set, so the same contract is resolved through the OS: Windows carries
//! chrono's own rule evaluation (`GetTimeZoneInformationForYear`
//! bias/transition arithmetic), and unix probes libc's `mktime` flavors and
//! keeps only candidates whose `localtime_r` round trip re-renders the
//! requested wall reading. Both platforms share the resolver states — a
//! skipped DST reading refuses, a repeated one selects the earlier instant —
//! and the selected contract is local-to-local relative behavior, which is
//! what the reference certificates actually pin.
//!
//! Output formatting is part of the contract: each match prints the display
//! path built from the start point as written (`.` yields `./sub/file`),
//! traversal visits entries in sorted order per directory for determinism.

use crate::filesystem::FileSystem;
use flint_core::{ErrorCode, FlintError, Steer};
use std::path::Path;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindExpr {
    True,
    And(Box<FindExpr>, Box<FindExpr>),
    Or(Box<FindExpr>, Box<FindExpr>),
    Not(Box<FindExpr>),
    Predicate(FindPredicate),
    Prune,
    Print,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindPredicate {
    Name { pattern: String, insensitive: bool },
    Path { pattern: String, insensitive: bool },
    Type(char),
    Mtime(std::cmp::Ordering, u64),
    Mmin(std::cmp::Ordering, u64),
    Size(std::cmp::Ordering, u64),
    /// Strictly newer than this instant (`-newermt`). Resolved in the host's
    /// local timezone at parse time.
    NewerMt(SystemTime),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFind {
    pub starts: Vec<String>,
    pub expr: FindExpr,
    pub max_depth: Option<usize>,
    pub default_print: bool,
}

fn parse_numeric_comparison(raw: &str) -> Option<(std::cmp::Ordering, &str)> {
    if let Some(rest) = raw.strip_prefix('+') {
        Some((std::cmp::Ordering::Greater, rest))
    } else if let Some(rest) = raw.strip_prefix('-') {
        Some((std::cmp::Ordering::Less, rest))
    } else {
        Some((std::cmp::Ordering::Equal, raw))
    }
}

/// `-newermt` accepts exactly the timestamp forms agents actually emit:
/// `YYYY-MM-DD`, `YYYY-MM-DD HH:MM` and `YYYY-MM-DD HH:MM:SS`, interpreted in
/// the host's local timezone like the reference. Comparison is STRICTLY newer;
/// a file stamped at the exact threshold second is not selected. Non-padded
/// digit fields parse (`2026-8-4`), anything else — including impossible
/// calendar values — refuses before traversal with no partial listing.
fn parse_newermt(value: &str) -> Result<SystemTime, FlintError> {
    let cannot_interpret = || {
        FlintError::new(
            ErrorCode::ExecutionFailed,
            format!("find: cannot interpret '{value}' as a date or time"),
        )
    };
    let Some((year, month, day, hour, minute, second)) = parse_timestamp_fields(value) else {
        return Err(cannot_interpret());
    };
    let naive_seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    let Some(epoch_seconds) = local_naive_to_epoch(naive_seconds, year) else {
        return Err(cannot_interpret());
    };
    Ok(system_time_from_epoch_seconds(epoch_seconds))
}

/// Split the accepted `-newermt` spellings into calendar fields, mirroring the
/// reference's three format strings: date-only (local midnight), or one space,
/// then `H:M` or `H:M:S`. Field ranges are validated here so the OS local-time
/// conversion below never sees normalized-out-of-range input.
#[allow(clippy::type_complexity)]
fn parse_timestamp_fields(value: &str) -> Option<(i64, i64, i64, i64, i64, i64)> {
    let (date, time) = match value.trim().split_once(' ') {
        Some((date, time)) => (date, Some(time)),
        None => (value.trim(), None),
    };
    let mut date_parts = date.split('-');
    let year = parse_number_field(date_parts.next()?, 1, 6)?;
    if year > 262_143 {
        // The reference's calendar range ends at 262143; beyond it, parsing
        // refuses exactly as it does for impossible calendar values.
        return None;
    }
    let month = parse_number_field(date_parts.next()?, 1, 2)?;
    let day = parse_number_field(date_parts.next()?, 1, 2)?;
    if date_parts.next().is_some() {
        return None;
    }
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let (hour, minute, second) = match time {
        None => (0, 0, 0),
        Some(time) => {
            let mut time_parts = time.split(':');
            let hour = parse_number_field(time_parts.next()?, 1, 2)?;
            let minute = parse_number_field(time_parts.next()?, 1, 2)?;
            let second = match time_parts.next() {
                Some(second) => parse_number_field(second, 1, 2)?,
                None => 0,
            };
            if time_parts.next().is_some() {
                return None;
            }
            if hour > 23 || minute > 59 || second > 59 {
                return None;
            }
            (hour, minute, second)
        }
    };
    Some((year, month, day, hour, minute, second))
}

/// One numeric field of a `-newermt` spelling: 1..=max_width ASCII digits,
/// no sign, no other characters.
fn parse_number_field(field: &str, min_width: usize, max_width: usize) -> Option<i64> {
    if field.len() < min_width || field.len() > max_width {
        return None;
    }
    if !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days from 1970-01-01 for a proleptic-Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let years = year - if month <= 2 { 1 } else { 0 };
    let era = if years >= 0 { years } else { years - 399 } / 400;
    let year_of_era = years - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Inverse of `days_from_civil` (`civil_from_days`), used to re-derive a
/// calendar date for the unix `mktime` resolution.
#[cfg(not(windows))]
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 { shifted } else { shifted - 146_096 } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = shifted_month + if shifted_month < 10 { 3 } else { -9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

fn system_time_from_epoch_seconds(seconds: i64) -> SystemTime {
    if seconds >= 0 {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds as u64)
    } else {
        SystemTime::UNIX_EPOCH - std::time::Duration::from_secs((-seconds) as u64)
    }
}

/// The resolution of one local wall-clock reading: `Single` is the only
/// instant it can denote, `Fold` carries the earlier instant a repeated hour
/// denotes (the reference selects the FIRST), and `Missing`
/// is a wall time that never happened (skipped by a forward DST jump). The
/// reference refuses `Missing` with "cannot interpret".
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalOffset {
    Single(i64),
    /// A repeated wall reading (DST fall-back). The reference's local-time
    /// resolution carries two instants and its consumer selects the FIRST —
    /// the earlier one — so only that candidate is carried here.
    Fold(i64),
    Missing,
}

/// The epoch instant a local wall-clock reading denotes in the host's local
/// timezone: the same rules the reference's chrono build delegates to on
/// Windows (`GetTimeZoneInformationForYear` bias/transition arithmetic,
/// gap → refuse, fold → the earlier instant). `None` means the reading cannot
/// be interpreted.
#[cfg(windows)]
fn local_naive_to_epoch(naive_seconds: i64, year: i64) -> Option<i64> {
    let rules = windows_time_zone_rules(year)?;
    match lookup_over_rules(&rules, naive_seconds)? {
        LocalOffset::Single(offset) => naive_seconds.checked_sub(offset),
        LocalOffset::Fold(earlier) => naive_seconds.checked_sub(earlier),
        LocalOffset::Missing => None,
    }
}

/// The resolution states of a local wall-clock reading over round-trip
/// validated epoch candidates — the same three states the reference's
/// `Local.from_local_datetime` produces on every platform: `Single` accepts,
/// a fold selects the FIRST (earlier) instant, and a skipped reading refuses.
#[cfg(any(not(windows), test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallResolution {
    /// Exactly one epoch instant denotes the reading.
    Single(i64),
    /// A repeated reading (DST fall-back). The reference's consumer selects
    /// `Ambiguous(first, _)` — the earlier instant — so only it is carried.
    Fold { earlier: i64 },
    /// No epoch instant renders back as the requested reading: a DST gap, or
    /// a reading the calendar never contained. The reference refuses it with
    /// "cannot interpret".
    Missing,
}

/// Round-trip validation and the Single/Fold/Missing decision, kept pure so
/// the resolver states are testable without touching process timezone state.
/// Candidates arrive from the raw platform probe as `(epoch, rendering)`
/// pairs; only candidates whose rendering EQUALS the requested wall reading
/// survive — this is what rejects a gap reading the platform normalized to
/// another wall time, and what legitimizes a `-1` scalar whose rendering
/// matches. Surviving epochs are deduplicated (the isdst flavors overlap);
/// one distinct instant is `Single`, and two or more resolve to the earliest.
#[cfg(any(not(windows), test))]
fn resolve_wall_instant(requested: [i64; 6], candidates: &[(i64, [i64; 6])]) -> WallResolution {
    let mut valid: Vec<i64> = candidates
        .iter()
        .filter(|(_, rendering)| *rendering == requested)
        .map(|(epoch, _)| *epoch)
        .collect();
    valid.sort_unstable();
    valid.dedup();
    match valid.as_slice() {
        [] => WallResolution::Missing,
        [only] => WallResolution::Single(*only),
        [earlier, ..] => WallResolution::Fold { earlier: *earlier },
    }
}

#[cfg(not(windows))]
fn local_naive_to_epoch(naive_seconds: i64, _year: i64) -> Option<i64> {
    let days = naive_seconds.div_euclid(86_400);
    let seconds_of_day = naive_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let requested = [
        year,
        month,
        day,
        seconds_of_day / 3_600,
        seconds_of_day % 3_600 / 60,
        seconds_of_day % 60,
    ];
    let candidates = crate::process::clock::local_epoch_candidates(
        year, month, day, requested[3], requested[4], requested[5],
    );
    match resolve_wall_instant(requested, &candidates) {
        WallResolution::Single(epoch) => Some(epoch),
        WallResolution::Fold { earlier } => Some(earlier),
        WallResolution::Missing => None,
    }
}

/// A zone's offsets and its two transitions, in local wall-clock seconds.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
struct WallClockRules {
    /// Offset from UTC during standard time, in seconds.
    standard_offset: i64,
    /// Offset from UTC during daylight saving time, in seconds.
    daylight_offset: i64,
    /// End of DST as a local wall reading, in seconds.
    standard_transition: Option<i64>,
    /// Start of DST as a local wall reading, in seconds.
    daylight_transition: Option<i64>,
}

/// Resolve a wall-clock reading against a zone's rule set: the end-of-DST
/// instant is written in local DAYLIGHT time, the start-of-DST instant in
/// local STANDARD time, and each converts to UTC with the offset in effect
/// before it.
#[cfg(windows)]
fn lookup_over_rules(rules: &WallClockRules, naive_seconds: i64) -> Option<LocalOffset> {
    match (rules.standard_transition, rules.daylight_transition) {
        (Some(standard), Some(daylight)) => {
            let standard_utc = standard.checked_sub(rules.daylight_offset)?;
            let daylight_utc = daylight.checked_sub(rules.standard_offset)?;
            if standard_utc == daylight_utc {
                return Some(LocalOffset::Single(rules.standard_offset));
            }
            let (first, second) = if standard_utc < daylight_utc {
                (
                    (standard_utc, rules.daylight_offset, rules.standard_offset),
                    (daylight_utc, rules.standard_offset, rules.daylight_offset),
                )
            } else {
                (
                    (daylight_utc, rules.standard_offset, rules.daylight_offset),
                    (standard_utc, rules.daylight_offset, rules.standard_offset),
                )
            };
            lookup_wall_clock_offset(&[first, second], naive_seconds)
        }
        (Some(standard), None) => lookup_wall_clock_offset(
            &[(
                standard.checked_sub(rules.daylight_offset)?,
                rules.daylight_offset,
                rules.standard_offset,
            )],
            naive_seconds,
        ),
        (None, Some(daylight)) => lookup_wall_clock_offset(
            &[(
                daylight.checked_sub(rules.standard_offset)?,
                rules.standard_offset,
                rules.daylight_offset,
            )],
            naive_seconds,
        ),
        (None, None) => Some(LocalOffset::Single(rules.standard_offset)),
    }
}

/// The offset lookup the reference performs, over transitions given as
/// `(utc_instant, offset_before, offset_after)` triples: before the earliest
/// wall boundary the before-offset applies, after the latest the after-offset
/// applies, and in between a backward jump folds (both offsets denote the
/// reading) while a forward jump leaves an interior of readings that never
/// happened. The boundary readings themselves resolve to exactly one offset.
#[cfg(windows)]
fn lookup_wall_clock_offset(
    transitions: &[(i64, i64, i64)],
    naive_seconds: i64,
) -> Option<LocalOffset> {
    for &(transition_utc, offset_before, offset_after) in transitions {
        let (offset_min, offset_max) = if offset_after > offset_before {
            (offset_before, offset_after)
        } else {
            (offset_after, offset_before)
        };
        let wall_earliest = transition_utc.checked_add(offset_min)?;
        let wall_latest = transition_utc.checked_add(offset_max)?;
        if naive_seconds < wall_earliest {
            return Some(LocalOffset::Single(offset_before));
        } else if naive_seconds <= wall_latest {
            return match offset_after.cmp(&offset_before) {
                std::cmp::Ordering::Equal => Some(LocalOffset::Single(offset_before)),
                // Fold: the reference selects the first (earlier) instant.
                std::cmp::Ordering::Less => Some(LocalOffset::Fold(offset_before)),
                std::cmp::Ordering::Greater => {
                    if naive_seconds == wall_earliest {
                        Some(LocalOffset::Single(offset_before))
                    } else if naive_seconds == wall_latest {
                        Some(LocalOffset::Single(offset_after))
                    } else {
                        Some(LocalOffset::Missing)
                    }
                }
            };
        }
    }
    transitions
        .last()
        .map(|&(_, _, offset_after)| LocalOffset::Single(offset_after))
}

#[cfg(windows)]
fn windows_time_zone_rules(year: i64) -> Option<WallClockRules> {
    // The OS answers for 1601..=30827; the reference clamps the query and
    // extrapolates the same rules to every other year.
    let query_year = year.clamp(1_601, 30_827) as u16;
    let raw = crate::process::clock::raw_time_zone_rules(query_year)?;
    let standard_offset = -(raw.bias_minutes + raw.standard_bias_minutes) * 60;
    let daylight_offset = -(raw.bias_minutes + raw.daylight_bias_minutes) * 60;
    Some(WallClockRules {
        standard_offset,
        daylight_offset,
        standard_transition: transition_instant(raw.standard_date, year)?,
        daylight_transition: transition_instant(raw.daylight_date, year)?,
    })
}

/// Resolve a `TIME_ZONE_INFORMATION` transition field: a zero year/month
/// means the zone has no such transition, an absolute year is a concrete
/// date, and otherwise the field is a "nth weekday of month" rule for the
/// queried year (nth 5 = last, falling back to the 4th occurrence).
#[cfg(windows)]
fn transition_instant(stamp: windows_sys::Win32::Foundation::SYSTEMTIME, year: i64) -> Option<Option<i64>> {
    if stamp.wYear == 0 && stamp.wMonth == 0 {
        return Some(None);
    }
    let seconds_of_day =
        (stamp.wHour as i64) * 3_600 + (stamp.wMinute as i64) * 60 + (stamp.wSecond as i64);
    if stamp.wYear != 0 {
        let (stamp_year, month, day) = (stamp.wYear as i64, stamp.wMonth as i64, stamp.wDay as i64);
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(stamp_year, month) {
            return None;
        }
        return Some(Some(days_from_civil(stamp_year, month, day) * 86_400 + seconds_of_day));
    }
    if !(1..=12).contains(&stamp.wMonth) || stamp.wDayOfWeek > 6 || !(1..=5).contains(&stamp.wDay)
    {
        return None;
    }
    let month = stamp.wMonth as i64;
    let weekday = stamp.wDayOfWeek as i64;
    let nth = stamp.wDay as i64;
    // 1970-01-01 was a Thursday (weekday 4 counting Sunday as 0).
    let first_day = days_from_civil(year, month, 1);
    let first_weekday = (first_day + 4).rem_euclid(7);
    let mut day = 1 + (weekday - first_weekday).rem_euclid(7) + (nth - 1) * 7;
    let month_length = days_in_month(year, month);
    if day > month_length {
        if nth == 5 {
            day -= 7;
        } else {
            return None;
        }
    }
    if day < 1 || day > month_length {
        return None;
    }
    Some(Some(days_from_civil(year, month, day) * 86_400 + seconds_of_day))
}

fn begins_expression(word: &str) -> bool {
    word.starts_with('-') || word == "(" || word == ")" || word == "!"
}

/// `-o`/`-or` and `)` END an implicit AND-chain; they start with expression
/// characters but bind looser than juxtaposition.
fn continues_conjunction(word: &str) -> bool {
    begins_expression(word) && !matches!(word, "-o" | "-or" | ")")
}

struct FindParser<'a> {
    args: &'a [String],
    pos: usize,
}

impl<'a> FindParser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.args.get(self.pos).map(String::as_str)
    }

    fn bump(&mut self) -> Option<&'a str> {
        let word = self.peek();
        if word.is_some() {
            self.pos += 1;
        }
        word
    }

    fn take_value(&mut self, flag: &str) -> Result<String, FlintError> {
        self.pos += 1;
        let value = self.args.get(self.pos).cloned().ok_or_else(|| {
            FlintError::new(
                ErrorCode::ExecutionFailed,
                format!("find: missing argument to '{flag}'"),
            )
        })?;
        self.pos += 1;
        Ok(value)
    }

    fn parse(mut self) -> Result<ValidatedFind, FlintError> {
        let mut starts = Vec::new();
        while let Some(word) = self.peek() {
            if begins_expression(word) {
                break;
            }
            starts.push(self.bump().unwrap().to_string());
        }
        if starts.is_empty() {
            starts.push(".".to_string());
        }

        let mut max_depth = None;
        let mut saw_action = false;
        let expr = parse_or(
            &mut self,
            &mut max_depth,
            &mut saw_action,
            false,
        )?;
        if let Some(trailing) = self.peek() {
            let message = if trailing.starts_with('-') || trailing == ")" {
                format!("find: unexpected argument '{trailing}' after the expression")
            } else {
                format!("find: paths must precede expression: '{trailing}'")
            };
            return Err(FlintError::new(ErrorCode::UnsupportedConstruct, message));
        }
        Ok(ValidatedFind {
            starts,
            expr,
            max_depth,
            default_print: !saw_action,
        })
    }
}

fn parse_or(
    parser: &mut FindParser<'_>,
    max_depth: &mut Option<usize>,
    saw_action: &mut bool,
    nested: bool,
) -> Result<FindExpr, FlintError> {
    let mut left = parse_and(parser, max_depth, saw_action, nested)?;
    loop {
        match parser.peek() {
            Some(")") if nested => break,
            Some("-o") | Some("-or") => {
                parser.bump();
                let right = parse_and(parser, max_depth, saw_action, nested)?;
                left = FindExpr::Or(Box::new(left), Box::new(right));
            }
            _ => break,
        }
    }
    Ok(left)
}

fn parse_and(
    parser: &mut FindParser<'_>,
    max_depth: &mut Option<usize>,
    saw_action: &mut bool,
    nested: bool,
) -> Result<FindExpr, FlintError> {
    let mut left = parse_not(parser, max_depth, saw_action)?;
    loop {
        match parser.peek() {
            Some(")") if nested => break,
            Some("-a") | Some("-and") => {
                parser.bump();
                let right = parse_not(parser, max_depth, saw_action)?;
                left = FindExpr::And(Box::new(left), Box::new(right));
            }
            Some(word) if continues_conjunction(word) => {
                let right = parse_not(parser, max_depth, saw_action)?;
                left = FindExpr::And(Box::new(left), Box::new(right));
            }
            _ => break,
        }
    }
    Ok(left)
}

fn parse_not(
    parser: &mut FindParser<'_>,
    max_depth: &mut Option<usize>,
    saw_action: &mut bool,
) -> Result<FindExpr, FlintError> {
    match parser.peek() {
        Some("!") | Some("-not") => {
            parser.bump();
            let inner = parse_not(parser, max_depth, saw_action)?;
            Ok(FindExpr::Not(Box::new(inner)))
        }
        _ => parse_primary(parser, max_depth, saw_action),
    }
}

fn parse_primary(
    parser: &mut FindParser<'_>,
    max_depth: &mut Option<usize>,
    saw_action: &mut bool,
) -> Result<FindExpr, FlintError> {
    let Some(word) = parser.peek().map(str::to_string) else {
        return Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            "find: expected an expression",
        ));
    };
    match word.as_str() {
        "(" => {
            parser.bump();
            let inner = parse_or(parser, max_depth, saw_action, true)?;
            match parser.bump() {
                Some(")") => Ok(inner),
                _ => Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    "find: expected ')'",
                )),
            }
        }
        "-print" => {
            parser.bump();
            *saw_action = true;
            Ok(FindExpr::Print)
        }
        "-prune" => {
            parser.bump();
            Ok(FindExpr::Prune)
        }
        "-name" | "-iname" | "-path" | "-ipath" => {
            let insensitive = word.starts_with("-i");
            let pattern = parser.take_value(&word)?;
            let predicate = if word.starts_with("-name") {
                FindPredicate::Name { pattern, insensitive }
            } else {
                FindPredicate::Path { pattern, insensitive }
            };
            Ok(FindExpr::Predicate(predicate))
        }
        "-type" => {
            let value = parser.take_value(&word)?;
            match value.chars().next().filter(|kind| matches!(kind, 'f' | 'd')) {
                Some(kind) => Ok(FindExpr::Predicate(FindPredicate::Type(kind))),
                None => Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    format!("find -type supports f and d only, got {value}"),
                )),
            }
        }
        // A global option wherever it appears: bounds the whole traversal and
        // the last occurrence wins. No positional warning on this host's
        // reference build.
        "-maxdepth" => {
            let value = parser.take_value(&word)?;
            *max_depth = value.parse().ok();
            Ok(FindExpr::True)
        }
        "-mtime" => {
            let value = parser.take_value(&word)?;
            let (ordering, digits) = parse_numeric_comparison(&value).unwrap();
            let days: u64 = digits.parse().map_err(|_| {
                FlintError::new(ErrorCode::ExecutionFailed, format!("find: invalid -mtime value {value}"))
            })?;
            Ok(FindExpr::Predicate(FindPredicate::Mtime(ordering, days)))
        }
        "-mmin" => {
            let value = parser.take_value(&word)?;
            let (ordering, digits) = parse_numeric_comparison(&value).unwrap();
            let minutes: u64 = digits.parse().map_err(|_| {
                FlintError::new(ErrorCode::ExecutionFailed, format!("find: invalid -mmin value {value}"))
            })?;
            Ok(FindExpr::Predicate(FindPredicate::Mmin(ordering, minutes)))
        }
        "-newermt" => {
            let value = parser.take_value(&word)?;
            let threshold = parse_newermt(&value)?;
            Ok(FindExpr::Predicate(FindPredicate::NewerMt(threshold)))
        }
        "-size" => {
            let value = parser.take_value(&word)?;
            let (ordering, body) = parse_numeric_comparison(&value).unwrap();
            let (digits, unit) = body
                .split_at(body.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(body.len()));
            let count: u64 = digits.parse().map_err(|_| {
                FlintError::new(ErrorCode::ExecutionFailed, format!("find: invalid -size value {value}"))
            })?;
            let bytes = match unit {
                "" | "b" => count * 512,
                "c" => count,
                "k" => count * 1024,
                "M" => count * 1024 * 1024,
                "G" => count * 1024 * 1024 * 1024,
                other => {
                    return Err(FlintError::new(
                        ErrorCode::UnsupportedConstruct,
                        format!("find -size unit {other} is not supported"),
                    ))
                }
            };
            Ok(FindExpr::Predicate(FindPredicate::Size(ordering, bytes)))
        }
        "-exec" | "-execdir" | "-delete" | "-ok" => Err(FlintError::new(
            ErrorCode::PolicyDenied,
            format!("find {word} is denied: find only enumerates"),
        )
        .with_steer(
            Steer::new("policy")
                .detail("use", "a pipe into xargs")
                .detail("example", "find . -name '*.log' | xargs -n 1 wc -l")
                .detail("note", "piping keeps each executed command visible to the policy gate"),
        )),
        "-printf" => Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            "find -printf is deferred: its format language is not implemented; supported verbs would need byte-exact cross-platform timestamp rendering",
        )
        .with_steer(
            Steer::new("formatting")
                .detail("use", "ls -l for sizes and times, or wc for counts")
                .detail("example", "ls -l")
                .detail("note", "-print (the default) still names every selected path"),
        )),
        other if !other.starts_with('-') => Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!("find: paths must precede expression: '{other}'"),
        )),
        other => Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!(
                "find does not support {other}; supported: [paths] -name -iname -path -ipath -type f|d -maxdepth -mtime -mmin -size -newermt \\( expr \\) ! -not -a -o -print -prune (pipe into xargs instead of -exec)"
            ),
        )),
    }
}

pub fn parse_find(args: &[String]) -> Result<ValidatedFind, FlintError> {
    FindParser { args, pos: 0 }.parse()
}

struct FindEntry<'a> {
    display: &'a str,
    file_name: &'a str,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
}

struct FindEval<'a> {
    entry: FindEntry<'a>,
    now: SystemTime,
    pruned: bool,
    out: &'a mut Vec<u8>,
}

impl FindEval<'_> {
    fn eval(&mut self, expr: &FindExpr) -> bool {
        match expr {
            FindExpr::True => true,
            FindExpr::And(l, r) => self.eval(l) && self.eval(r),
            FindExpr::Or(l, r) => self.eval(l) || self.eval(r),
            FindExpr::Not(i) => !self.eval(i),
            FindExpr::Prune => {
                // Returns true always; when the entry is a directory the
                // walker sees `pruned` and stops descending. The side effect
                // fires whenever this node is evaluated, even under a
                // negation whose boolean result this true feeds.
                self.pruned = true;
                true
            }
            FindExpr::Print => {
                self.out.extend_from_slice(self.entry.display.as_bytes());
                self.out.push(b'\n');
                true
            }
            FindExpr::Predicate(p) => self.predicate(p),
        }
    }

    fn predicate(&mut self, predicate: &FindPredicate) -> bool {
        match predicate {
            FindPredicate::Name { pattern, insensitive } => {
                if *insensitive {
                    glob_match(&pattern.to_lowercase(), &self.entry.file_name.to_lowercase())
                } else {
                    glob_match(pattern, self.entry.file_name)
                }
            }
            FindPredicate::Path { pattern, insensitive } => {
                let display = self.entry.display.replace('\\', "/");
                if *insensitive {
                    glob_match(&pattern.to_lowercase(), &display.to_lowercase())
                } else {
                    glob_match(pattern, &display)
                }
            }
            FindPredicate::Type(kind) => match kind {
                'f' => !self.entry.is_dir,
                _ => self.entry.is_dir,
            },
            // Days truncate before comparing (the classic contract); a file
            // modified 2.7 days ago counts as 2 days old.
            FindPredicate::Mtime(ordering, days) => {
                age_in(self.entry.modified, self.now, 86_400)
                    .unwrap_or(0)
                    .cmp(days)
                    == *ordering
            }
            // Minutes compare elapsed time at full precision on this host's
            // reference (pinned against Git Bash findutils 4.10): `+n`/`-n`
            // test raw elapsed time against n*60, bare `n` selects the
            // whole-minute window ending at n.
            FindPredicate::Mmin(ordering, minutes) => {
                let Some(age) = self
                    .entry
                    .modified
                    .and_then(|modified| self.now.duration_since(modified).ok())
                else {
                    return false;
                };
                let upper = std::time::Duration::from_secs(minutes.saturating_mul(60));
                let lower = upper.saturating_sub(std::time::Duration::from_secs(60));
                match ordering {
                    std::cmp::Ordering::Greater => age > upper,
                    std::cmp::Ordering::Less => age < upper,
                    std::cmp::Ordering::Equal => age >= lower && age < upper,
                }
            }
            FindPredicate::Size(ordering, bytes) => {
                if self.entry.is_dir {
                    return false;
                }
                self.entry.len.cmp(bytes) == *ordering
            }
            // STRICTLY newer: a file stamped at the exact threshold instant is
            // not selected, matching the reference on the boundary. An entry
            // whose modification time is unknowable selects nothing.
            FindPredicate::NewerMt(threshold) => {
                self.entry.modified.is_some_and(|modified| modified > *threshold)
            }
        }
    }
}

fn age_in(modified: Option<SystemTime>, now: SystemTime, unit_secs: u64) -> Option<u64> {
    now.duration_since(modified?)
        .ok()
        .map(|age| age.as_secs() / unit_secs)
}

/// `find`-style glob over a single string: `*`, `?`, `[set]`, `[a-c]`,
/// `[!set]` — carried verbatim from the certified embedded implementation so
/// `-name` cannot disagree with the proofs that were earned against it.
fn glob_match(pattern: &str, value: &str) -> bool {
    let pattern = pattern.chars().collect::<Vec<_>>();
    let value = value.chars().collect::<Vec<_>>();
    let mut table = vec![vec![false; value.len() + 1]; pattern.len() + 1];
    table[0][0] = true;
    let mut row = 1usize;
    let mut pattern_index = 0usize;
    while pattern_index < pattern.len() {
        let (token_width, matcher): (usize, Box<dyn Fn(char) -> bool>) =
            match pattern[pattern_index] {
                '*' => (1, Box::new(|_| true)),
                '?' => (1, Box::new(|_| true)),
                '[' => {
                    let close = pattern[pattern_index + 1..]
                        .iter()
                        .position(|ch| *ch == ']')
                        .map(|offset| offset + pattern_index + 1);
                    match close {
                        Some(close) => {
                            let set: Vec<char> =
                                pattern[pattern_index + 1..close].to_vec();
                            (
                                close - pattern_index + 1,
                                Box::new(move |ch| char_set_matches(&set, ch)),
                            )
                        }
                        None => (1, Box::new(|ch| ch == '[')),
                    }
                }
                literal => (1, Box::new(move |ch| ch == literal)),
            };
        let star = pattern[pattern_index] == '*';
        for column in 0..=value.len() {
            table[row][column] = if star {
                table[row - 1][column] || (column > 0 && table[row][column - 1])
            } else {
                column > 0
                    && table[row - 1][column - 1]
                    && matcher(value[column - 1])
            };
        }
        pattern_index += token_width;
        row += 1;
    }
    table[row - 1][value.len()]
}

/// `[abc]`, `[a-c]`, `[!abc]`, `[^abc]`.
fn char_set_matches(set: &[char], ch: char) -> bool {
    let (negated, set) = if set.first() == Some(&'!') || set.first() == Some(&'^') {
        (true, &set[1..])
    } else {
        (false, set)
    };
    let mut matched = false;
    let mut index = 0usize;
    while index < set.len() {
        if index + 2 < set.len() && set[index + 1] == '-' {
            if (set[index]..=set[index + 2]).contains(&ch) {
                matched = true;
            }
            index += 3;
        } else {
            if set[index] == ch {
                matched = true;
            }
            index += 1;
        }
    }
    matched != negated
}

/// Walk every start point under the workspace containment of `fs`.
pub fn run_find(
    fs: &FileSystem,
    cwd: &Path,
    validated: &ValidatedFind,
) -> Result<Vec<u8>, FlintError> {
    let now = SystemTime::now();
    let mut out = Vec::new();
    for start in &validated.starts {
        let trimmed = start.trim_end_matches(['/', '\\']);
        walk(fs, cwd, trimmed, 0, validated, now, &mut out)?;
    }
    Ok(out)
}

fn walk(
    fs: &FileSystem,
    cwd: &Path,
    display: &str,
    depth: usize,
    validated: &ValidatedFind,
    now: SystemTime,
    out: &mut Vec<u8>,
) -> Result<(), FlintError> {
    // Operational failures propagate unchanged, so the C09 envelope keeps the
    // error class and IoFailure reason the broker typed them with.
    let metadata = fs.metadata(cwd, Path::new(display))?;
    let is_dir = metadata.is_dir();
    // `metadata` follows links, which is what the reference evaluates for the
    // entry's own predicates. Descent is a separate decision: a directory
    // symlink is an entry, never a subtree, so a recursive walk must not be
    // led out of the workspace through one. `entry_metadata` is the
    // link-aware view.
    let is_link = fs
        .entry_metadata(cwd, Path::new(display))
        .map(|entry| entry.file_type().is_symlink())
        .unwrap_or(false);
    let owned_name = Path::new(display)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| display.to_string());
    let mut eval = FindEval {
        entry: FindEntry {
            display,
            file_name: &owned_name,
            is_dir,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        },
        now,
        pruned: false,
        out,
    };
    if eval.eval(&validated.expr) && validated.default_print {
        eval.out.extend_from_slice(display.as_bytes());
        eval.out.push(b'\n');
    }
    if !is_dir || is_link || eval.pruned {
        return Ok(());
    }
    if validated.max_depth.is_some_and(|max| depth >= max) {
        return Ok(());
    }
    let mut entries = fs.read_dir(cwd, Path::new(display))?;
    entries.sort();
    for child in entries {
        let name = child
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let child_display = format!("{display}/{name}");
        walk(fs, cwd, &child_display, depth + 1, validated, now, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod newermt_tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<ValidatedFind, FlintError> {
        parse_find(&args.iter().map(|word| word.to_string()).collect::<Vec<_>>())
    }

    fn threshold(args: &[&str]) -> SystemTime {
        match parse(args).unwrap().expr {
            FindExpr::Predicate(FindPredicate::NewerMt(instant)) => instant,
            other => panic!("expected a -newermt threshold, got {other:?}"),
        }
    }

    // --- the observed-forms certificate (mirrors Code Dweller) --------------

    #[test]
    fn newermt_accepts_exactly_the_observed_timestamp_forms() {
        for form in ["2026-08-04", "2026-08-04 13:20", "2026-08-04 13:20:30"] {
            assert!(parse(&[".", "-newermt", form]).is_ok(), "{form} is observed demand");
        }
        // Surrounding whitespace is trimmed, as the reference trims it.
        assert!(parse(&[".", "-newermt", "  2026-08-04 13:20 "]).is_ok());
        // Anything else is refused BEFORE traversal, as an operational
        // failure carrying the reference's diagnostic.
        let error = parse(&[".", "-newermt", "garbage"]).unwrap_err();
        assert!(error.message.contains("cannot interpret"), "{error:?}");
        assert_eq!(error.code, ErrorCode::ExecutionFailed);
        assert!(parse(&[".", "-newermt", "2026-13-99"]).is_err());
    }

    #[test]
    fn impossible_timestamps_refuse_with_the_reference_diagnostic() {
        for form in [
            "2026-02-30",
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-08-04T13:20",
            "2026-08-04  13:20",
            "2026-08-04 24:00",
            "2026-08-04 13:60",
            "2026-08-04 13:20:60",
            "2026-08-04 13:20:30.5",
            "2026-08-04 13:20:30 extra",
            "262144-01-01",
            "999999-01-01",
            "-0001-06-15",
            "",
        ] {
            let error = parse(&[".", "-newermt", form]).unwrap_err();
            assert!(
                error.message.contains("cannot interpret"),
                "{form:?} -> {error:?}"
            );
            assert_eq!(error.code, ErrorCode::ExecutionFailed, "{form:?}");
        }
    }

    #[test]
    fn the_three_spellings_of_midnight_denote_one_instant() {
        let date_only = threshold(&[".", "-newermt", "2026-08-04"]);
        let minute = threshold(&[".", "-newermt", "2026-08-04 00:00"]);
        let second = threshold(&[".", "-newermt", "2026-08-04 00:00:00"]);
        assert_eq!(date_only, minute);
        assert_eq!(minute, second);
    }

    #[test]
    fn non_padded_fields_parse_like_the_reference() {
        assert_eq!(
            threshold(&[".", "-newermt", "2026-8-4"]),
            threshold(&[".", "-newermt", "2026-08-04"])
        );
        assert_eq!(
            threshold(&[".", "-newermt", "2026-08-04 9:5"]),
            threshold(&[".", "-newermt", "2026-08-04 09:05"])
        );
    }

    #[test]
    fn parsing_is_deterministic() {
        for form in ["2026-08-04", "2026-08-04 13:20:30", "2026-12-31 23:59:59"] {
            assert_eq!(
                threshold(&[".", "-newermt", form]),
                threshold(&[".", "-newermt", form]),
                "{form}"
            );
        }
    }

    // --- civil calendar ------------------------------------------------------

    #[test]
    fn days_from_civil_matches_known_epochs() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 8, 4), 20_669);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
    }

    #[test]
    fn leap_years_follow_the_gregorian_rule() {
        assert!(is_leap_year(2000));
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(1900));
        assert!(!is_leap_year(2026));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2026, 2), 28);
    }

    // --- the offset lookup over synthetic rules (pure, host-independent) -----

    /// UTC+2 standard / UTC+3 daylight; DST starts at local standard
    /// 2026-03-29 02:00 and ends at local daylight 2026-10-25 03:00 (both
    /// Sundays, the real EU 2026 dates).
    #[cfg(windows)]
    fn synthetic_rules() -> WallClockRules {
        WallClockRules {
            standard_offset: 7_200,
            daylight_offset: 10_800,
            daylight_transition: Some(days_from_civil(2026, 3, 29) * 86_400 + 2 * 3_600),
            standard_transition: Some(days_from_civil(2026, 10, 25) * 86_400 + 3 * 3_600),
        }
    }

    #[cfg(windows)]
    fn wall(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60
    }

    #[cfg(windows)]
    #[test]
    fn readings_outside_transitions_take_their_side_offset() {
        let rules = synthetic_rules();
        let winter = lookup_over_rules(&rules, wall(2026, 1, 15, 12, 0)).unwrap();
        assert!(matches!(winter, LocalOffset::Single(7_200)), "{winter:?}");
        let summer = lookup_over_rules(&rules, wall(2026, 7, 15, 12, 0)).unwrap();
        assert!(matches!(summer, LocalOffset::Single(10_800)), "{summer:?}");
    }

    #[cfg(windows)]
    #[test]
    fn the_spring_gap_refuses_interior_readings_and_keeps_its_edges() {
        let rules = synthetic_rules();
        // 02:30 on the skip day never happened.
        let interior = lookup_over_rules(&rules, wall(2026, 3, 29, 2, 30)).unwrap();
        assert!(matches!(interior, LocalOffset::Missing), "{interior:?}");
        // The gap's first edge is still standard time, its last edge is
        // already daylight time.
        let start = lookup_over_rules(&rules, wall(2026, 3, 29, 2, 0)).unwrap();
        assert!(matches!(start, LocalOffset::Single(7_200)), "{start:?}");
        let end = lookup_over_rules(&rules, wall(2026, 3, 29, 3, 0)).unwrap();
        assert!(matches!(end, LocalOffset::Single(10_800)), "{end:?}");
    }

    #[cfg(windows)]
    #[test]
    fn the_autumn_fold_carries_the_earlier_instant() {
        let rules = synthetic_rules();
        // 02:30 happens twice when clocks fall back; the reference selects
        // the first occurrence, i.e. the still-daylight offset.
        let fold = lookup_over_rules(&rules, wall(2026, 10, 25, 2, 30)).unwrap();
        assert_eq!(fold, LocalOffset::Fold(10_800));
    }

    #[cfg(windows)]
    #[test]
    fn transition_rules_resolve_nth_and_last_weekday_of_month() {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        let last_sunday_of_march = SYSTEMTIME {
            wYear: 0,
            wMonth: 3,
            wDayOfWeek: 0,
            wDay: 5,
            wHour: 2,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        assert_eq!(
            transition_instant(last_sunday_of_march, 2026).unwrap(),
            Some(wall(2026, 3, 29, 2, 0)),
            "the fifth Sunday rule falls back to the fourth when March ends first"
        );
        let first_sunday = SYSTEMTIME { wDay: 1, ..last_sunday_of_march };
        assert_eq!(
            transition_instant(first_sunday, 2026).unwrap(),
            Some(wall(2026, 3, 1, 2, 0))
        );
        let fourth_sunday = SYSTEMTIME { wDay: 4, ..last_sunday_of_march };
        assert_eq!(
            transition_instant(fourth_sunday, 2026).unwrap(),
            Some(wall(2026, 3, 22, 2, 0))
        );
        // A zero year AND month disables the transition.
        let none = SYSTEMTIME { wYear: 0, wMonth: 0, ..last_sunday_of_march };
        assert_eq!(transition_instant(none, 2026).unwrap(), None);
    }

    // --- the wall-clock resolution states (pure, platform-neutral) ----------

    fn reading(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> [i64; 6] {
        [year, month, day, hour, minute, second]
    }

    #[test]
    fn an_ordinary_reading_with_one_round_trip_match_is_single() {
        // The wrong-flavor probe produced an epoch that renders back as
        // 11:00, so only the true candidate survives.
        let requested = reading(2026, 1, 15, 12, 0, 0);
        let candidates = [
            (1_768_496_400, reading(2026, 1, 15, 12, 0, 0)),
            (1_768_492_800, reading(2026, 1, 15, 11, 0, 0)),
        ];
        assert_eq!(
            resolve_wall_instant(requested, &candidates),
            WallResolution::Single(1_768_496_400)
        );
    }

    #[test]
    fn a_spring_forward_gap_normalizes_to_no_candidate() {
        // US Eastern, 2026-03-08: clocks jump 02:00 -> 03:00. Both probes
        // return epochs, but each renders back as a DIFFERENT wall time
        // (03:30 and 01:30), so the requested 02:30 keeps nothing and the
        // caller refuses instead of accepting a normalized instant.
        let requested = reading(2026, 3, 8, 2, 30, 0);
        let base = days_from_civil(2026, 3, 8) * 86_400;
        let candidates = [
            (base + 27_000, reading(2026, 3, 8, 3, 30, 0)),
            (base + 23_400, reading(2026, 3, 8, 1, 30, 0)),
        ];
        assert_eq!(resolve_wall_instant(requested, &candidates), WallResolution::Missing);
    }

    #[test]
    fn an_autumn_fold_resolves_to_the_earlier_instant() {
        // US Eastern, 2026-11-01: 01:30 happens twice; both epochs genuinely
        // re-render as 01:30, and the reference takes the FIRST (earlier).
        let requested = reading(2026, 11, 1, 1, 30, 0);
        let base = days_from_civil(2026, 11, 1) * 86_400;
        let candidates = [
            (base + 19_800, reading(2026, 11, 1, 1, 30, 0)),
            (base + 23_400, reading(2026, 11, 1, 1, 30, 0)),
        ];
        assert_eq!(
            resolve_wall_instant(requested, &candidates),
            WallResolution::Fold { earlier: base + 19_800 }
        );
    }

    #[test]
    fn repeated_flavor_candidates_deduplicate_before_the_decision() {
        // Two probes agreeing on the same instant is ONE instant, not a fold.
        let requested = reading(2026, 8, 4, 12, 0, 0);
        let candidates = [
            (1_785_854_400, reading(2026, 8, 4, 12, 0, 0)),
            (1_785_854_400, reading(2026, 8, 4, 12, 0, 0)),
        ];
        assert_eq!(
            resolve_wall_instant(requested, &candidates),
            WallResolution::Single(1_785_854_400)
        );
    }

    #[test]
    fn the_epoch_second_minus_one_is_preserved_when_its_round_trip_matches() {
        // A -1 scalar is a legitimate epoch second: when the platform renders
        // it back as the requested reading, it is accepted like any other.
        let requested = reading(1969, 12, 31, 23, 59, 59);
        let candidates = [(-1, reading(1969, 12, 31, 23, 59, 59))];
        assert_eq!(
            resolve_wall_instant(requested, &candidates),
            WallResolution::Single(-1)
        );
        // A failed probe also surfaces as -1, but its rendering names a
        // different wall time, so the round trip discards it.
        let failed = [(-1, reading(2026, 8, 4, 12, 0, 0))];
        assert_eq!(resolve_wall_instant(reading(1969, 12, 31, 23, 59, 59), &failed), WallResolution::Missing);
        // And a -1 candidate is not special when folded: two distinct valid
        // instants around it still take the earlier one.
        let folded = [
            (-1, reading(1969, 12, 31, 23, 59, 59)),
            (1, reading(1969, 12, 31, 23, 59, 59)),
            (2, reading(1969, 12, 31, 23, 59, 59)),
        ];
        assert_eq!(
            resolve_wall_instant(reading(1969, 12, 31, 23, 59, 59), &folded),
            WallResolution::Fold { earlier: -1 }
        );
    }

    #[test]
    fn an_invalid_calendar_reading_survives_no_candidate() {
        // February 30th does not exist; whatever the platform normalized the
        // probes into (March 2nd) renders back as a different reading.
        let requested = reading(2026, 2, 30, 0, 0, 0);
        let candidates = [(0, reading(2026, 3, 2, 0, 0, 0))];
        assert_eq!(resolve_wall_instant(requested, &candidates), WallResolution::Missing);
    }

    #[test]
    fn the_local_resolver_refuses_gaps_and_folds_to_the_earlier_epoch() {
        // Same two shapes, driven through the local entry point's pure
        // decision exactly as the unix resolver drives them.
        let gap_candidates = [
            (10, reading(2026, 3, 8, 3, 30, 0)),
            (20, reading(2026, 3, 8, 1, 30, 0)),
        ];
        assert_eq!(
            resolve_wall_instant(reading(2026, 3, 8, 2, 30, 0), &gap_candidates),
            WallResolution::Missing
        );
        let fold_candidates = [
            (20, reading(2026, 11, 1, 1, 30, 0)),
            (10, reading(2026, 11, 1, 1, 30, 0)),
        ];
        assert_eq!(
            resolve_wall_instant(reading(2026, 11, 1, 1, 30, 0), &fold_candidates),
            WallResolution::Fold { earlier: 10 }
        );
    }

    /// On a real unix host an ordinary reading must resolve to exactly one
    /// instant without any process timezone manipulation (which would be
    /// flaky under parallel tests); the semantic gap/fold shapes are pinned
    /// by the pure tests above.
    #[cfg(all(test, unix))]
    #[test]
    fn host_candidates_for_an_ordinary_reading_resolve_to_one_instant() {
        let candidates = crate::process::clock::local_epoch_candidates(2026, 8, 4, 12, 0, 30);
        assert!(candidates.len() >= 2, "all three isdst flavors are probed");
        match resolve_wall_instant(reading(2026, 8, 4, 12, 0, 30), &candidates) {
            WallResolution::Single(_) => {}
            other => panic!("an ordinary host reading must be single, got {other:?}"),
        }
    }

    // --- the local conversion against the OS rule set ------------------------

    #[cfg(windows)]
    #[test]
    fn local_midnight_resolves_inside_one_utc_day_of_the_civil_date() {
        // Host-agnostic sanity: local midnight of a civil date must land
        // within a legal UTC offset (±14h) of the same UTC day.
        let midnight = local_naive_to_epoch(wall(2026, 8, 4, 0, 0), 2026).unwrap();
        let utc_midnight = days_from_civil(2026, 8, 4) * 86_400;
        assert!(
            (midnight - utc_midnight).abs() <= 14 * 3_600,
            "local midnight drifted {midnight} vs UTC {utc_midnight}"
        );
    }
}
