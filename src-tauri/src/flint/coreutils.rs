//! WS-B: the coreutils closure (Tier 1 and Tier 3).
//!
//! Hand-rolled, broker-native subsets: every filesystem effect flows through
//! `FlintIo`, process queries through the Flint child registry, and disk
//! queries through the host. Flag coverage follows the mined corpus; anything
//! outside a subset is a structured rejection, never a silent misparse.

use super::{
    builtins::{operands, BuiltinContext, CommandResult, InputRead, OperandFailure, read_one_input, operand_failure, byte_records},
    error::{FlintError, FlintErrorCode, Steer},
    host,
    io::{resolve_path, FileMetadata},
};
use std::path::Path;

// --- find --------------------------------------------------------------------

/// The parsed `find` expression.
///
/// One tree, consumed by validation, effect declaration, the census keys and
/// execution alike — never a second interpretation pass. Operator precedence
/// is GNU's: `!` binds tightest, then AND (implicit by juxtaposition or
/// explicit `-a`/`-and`), then `-o`/`-or`.
#[derive(Debug, Clone)]
pub enum FindExpr {
    /// Always true; the bare `find .` form.
    True,
    And(Box<FindExpr>, Box<FindExpr>),
    Or(Box<FindExpr>, Box<FindExpr>),
    Not(Box<FindExpr>),
    Predicate(FindPredicate),
    /// Returns true; suppresses descent into the current entry when it is a
    /// directory. Traversal control, not just a boolean: the walker consults
    /// whether this node was EVALUATED for the entry, which short-circuiting
    /// can prevent.
    Prune,
    /// Emits the current entry as a side effect of evaluation. Position in the
    /// tree is semantics: `-name x -print -o -name y` prints only the x branch.
    Print,
}

#[derive(Debug, Clone)]
pub enum FindPredicate {
    Name { pattern: String, insensitive: bool },
    Path { pattern: String, insensitive: bool },
    Type(char),
    Mtime(std::cmp::Ordering, u64),
    Mmin(std::cmp::Ordering, u64),
    Size(std::cmp::Ordering, u64, u64),
    /// Strictly newer than this instant (`-newermt`). Parsed in local time.
    NewerMt(std::time::SystemTime),
}

/// The interpretation `find` will execute: where to start and what to match.
///
/// Extracted from the builtin so validation, effect declaration and the
/// capability census all read one parse instead of three. See
/// `flint::validate` for why a boolean accept/refuse is not enough.
#[derive(Debug, Clone)]
pub struct ValidatedFind {
    pub starts: Vec<String>,
    pub expr: FindExpr,
    /// Global option regardless of where it appeared (GNU applies it to the
    /// whole traversal; the last occurrence wins).
    pub max_depth: Option<usize>,
    /// True when the whole expression contains no action other than `-prune`,
    /// so GNU's implicit `-print` wraps the entire expression.
    pub default_print: bool,
    /// Whether the expression uses composition (`-o`, `!`, explicit groups or
    /// `-a`) or traversal control (`-prune`) beyond one flat predicate chain.
    /// Authority narrowing for the census and certificate scoping only.
    ///
    /// The parser WRITES this on every run; only `flint::proof` reads it, and
    /// that module is `cfg(test)`. So the field is live in a test build and
    /// write-only in a shipped one. It cannot be gated out like its reader --
    /// the parser that fills it is runtime code -- so this is the narrowest
    /// scoped allow that fits: non-test builds only, one field, with the reason
    /// stated rather than a blanket allow at module level.
    #[cfg_attr(not(test), allow(dead_code))]
    pub composed: bool,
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
/// a file stamped at the exact threshold second is not selected.
fn parse_newermt(value: &str) -> Result<std::time::SystemTime, FlintError> {
    use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
    const FORMS: &[&str] = &["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"];
    let naive: Option<NaiveDateTime> = {
        let mut parsed = None;
        for format in FORMS {
            if let Ok(dt) = NaiveDateTime::parse_from_str(value.trim(), format) {
                parsed = Some(dt);
                break;
            }
        }
        // Date-only means local midnight.
        match parsed {
            Some(dt) => Some(dt),
            None => NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
                .ok()
                .and_then(|date| date.and_hms_opt(0, 0, 0)),
        }
    };
    let Some(naive) = naive else {
        return Err(FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("find: cannot interpret '{value}' as a date or time"),
        ));
    };
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
            Ok(std::time::SystemTime::from(dt.with_timezone(&chrono::Utc)))
        }
        chrono::LocalResult::None => Err(FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("find: cannot interpret '{value}' as a date or time"),
        )),
    }
}

/// Whether this argv word begins an expression rather than naming a path.
fn begins_expression(word: &str) -> bool {
    word.starts_with('-') || word == "(" || word == ")" || word == "!"
}

/// Whether a word continues an implicit AND-chain. `-o`/`-or` and `)` END the
/// chain — they start with expression characters but bind looser, and treating
/// them as juxtaposed primaries would misparse every alternation.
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
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("find: missing argument to '{flag}'"),
            )
        })?;
        // Advance past the consumed value too, or the next loop iteration
        // would see it as an unexpected trailing argument.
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
        let mut composed = false;
        let mut grouped = false;

        // A closure can't borrow `composed` etc. alongside `self`, so the
        // primary parser is an inner fn taking what it needs and returning
        // what it learned.
        let expr = if self.peek().is_none() { FindExpr::True } else {
            parse_or(&mut self,&mut max_depth,&mut saw_action,&mut composed,&mut grouped,false)?
        };
        if let Some(trailing) = self.peek() {
            // The reference classifies a stray non-flag word after the
            // expression as a path in the wrong place; anything else is a
            // structural leftover.
            let message = if trailing.starts_with('-') || trailing == ")" {
                format!("find: unexpected argument '{trailing}' after the expression")
            } else {
                format!("find: paths must precede expression: '{trailing}'")
            };
            return Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                message,
            ));
        }
        Ok(ValidatedFind {
            starts,
            expr,
            max_depth,
            default_print: !saw_action,
            composed,
        })
    }
}

/// The one parse every consumer shares: validation, effect declaration, the
/// census keys, and execution.
pub fn parse_find(args: &[String]) -> Result<ValidatedFind, FlintError> {
    FindParser { args, pos: 0 }.parse()
}

fn parse_or(
    parser: &mut FindParser<'_>,
    max_depth: &mut Option<usize>,
    saw_action: &mut bool,
    composed: &mut bool,
    grouped: &mut bool,
    nested: bool,
) -> Result<FindExpr, FlintError> {
    let mut left = parse_and(parser, max_depth, saw_action, composed, grouped, nested)?;
    loop {
        match parser.peek() {
            // `)` belongs to the enclosing group; stop before it.
            Some(")") if nested => break,
            Some("-o") | Some("-or") => {
                parser.bump();
                *composed = true;
                let right = parse_and(parser, max_depth, saw_action, composed, grouped, nested)?;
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
    composed: &mut bool,
    grouped: &mut bool,
    nested: bool,
) -> Result<FindExpr, FlintError> {
    let mut left = parse_not(parser, max_depth, saw_action, composed, grouped, nested)?;
    loop {
        match parser.peek() {
            Some(")") if nested => break,
            // Explicit AND. Juxtaposition is handled by the fall-through:
            // any token that can begin a primary continues the conjunction.
            Some("-a") | Some("-and") => {
                parser.bump();
                *composed = true;
                let right = parse_not(parser, max_depth, saw_action, composed, grouped, nested)?;
                left = FindExpr::And(Box::new(left), Box::new(right));
            }
            // An OR terminates this AND-chain; so does a closing paren.
            Some(word) if continues_conjunction(word) => {
                let right = parse_not(parser, max_depth, saw_action, composed, grouped, nested)?;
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
    composed: &mut bool,
    grouped: &mut bool,
    nested: bool,
) -> Result<FindExpr, FlintError> {
    match parser.peek() {
        // GNU precedence: NOT binds to the immediately following expression,
        // tighter than AND.
        Some("!") | Some("-not") => {
            parser.bump();
            *composed = true;
            let inner = parse_not(parser, max_depth, saw_action, composed, grouped, nested)?;
            Ok(FindExpr::Not(Box::new(inner)))
        }
        _ => parse_primary(parser, max_depth, saw_action, composed, grouped, nested),
    }
}

fn parse_primary(
    parser: &mut FindParser<'_>,
    max_depth: &mut Option<usize>,
    saw_action: &mut bool,
    composed: &mut bool,
    grouped: &mut bool,
    _nested: bool,
) -> Result<FindExpr, FlintError> {
    let Some(word) = parser.peek().map(str::to_string) else {
        return Err(FlintError::runtime(
            FlintErrorCode::UnsupportedConstruct,
            "find: expected an expression".to_string(),
        ));
    };
    match word.as_str() {
        "(" => {
            parser.bump();
            *grouped = true;
            *composed = true;
            let inner = parse_or(parser, max_depth, saw_action, composed, grouped, true)?;
            match parser.bump() {
                Some(")") => Ok(inner),
                _ => Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    "find: expected ')'".to_string(),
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
            *composed = true;
            Ok(FindExpr::Prune)
        }
        "-name" | "-iname" | "-path" | "-ipath" => {
            let insensitive = word.starts_with("-i");
            let pattern = parser.take_value(&word)?;
            let predicate = if matches!(word.as_str(), "-name" | "-iname") {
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
                None => Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("find -type supports f and d only, got {value}"),
                )),
            }
        }
        "-maxdepth" => {
            // A global option, not a test: wherever it appears it bounds the
            // whole traversal, and the last occurrence wins. The reference
            // build warns about late placement; it emits nothing on this
            // host's findutils 4.10, so neither does Flint.
            let value = parser.take_value(&word)?;
            *max_depth = value.parse().ok();
            Ok(FindExpr::True)
        }
        "-mtime" => {
            let value = parser.take_value(&word)?;
            let (ordering, digits) = parse_numeric_comparison(&value).unwrap();
            let days: u64 = digits.parse().map_err(|_| {
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    format!("find: invalid -mtime value {value}"),
                )
            })?;
            Ok(FindExpr::Predicate(FindPredicate::Mtime(ordering, days)))
        }
        "-mmin" => {
            let value = parser.take_value(&word)?;
            let (ordering, digits) = parse_numeric_comparison(&value).unwrap();
            let minutes: u64 = digits.parse().map_err(|_| {
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    format!("find: invalid -mmin value {value}"),
                )
            })?;
            Ok(FindExpr::Predicate(FindPredicate::Mmin(ordering, minutes)))
        }
        "-size" => {
            let value = parser.take_value(&word)?;
            let (ordering, body) = parse_numeric_comparison(&value).unwrap();
            let (digits, unit) = body.split_at(
                body.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(body.len()),
            );
            let count: u64 = digits.parse().map_err(|_| {
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    format!("find: invalid -size value {value}"),
                )
            })?;
            let unit_bytes = match unit {
                "" | "b" => 512,
                "c" => 1,
                "k" => 1024,
                "M" => 1024 * 1024,
                "G" => 1024 * 1024 * 1024,
                other => {
                    return Err(FlintError::runtime(
                        FlintErrorCode::UnsupportedConstruct,
                        format!("find -size unit {other} is not supported"),
                    ))
                }
            };
            Ok(FindExpr::Predicate(FindPredicate::Size(ordering, count, unit_bytes)))
        }
        "-newermt" => {
            let value = parser.take_value(&word)?;
            let threshold = parse_newermt(&value)?;
            Ok(FindExpr::Predicate(FindPredicate::NewerMt(threshold)))
        }
        "-exec" | "-execdir" | "-delete" | "-ok" => {
            parser.pos = parser.args.len();
            Err(FlintError::runtime(
                FlintErrorCode::PolicyDenied,
                format!("find {word} is denied: find only enumerates"),
            )
            .with_steer(
                Steer::new("policy")
                    .use_instead("a pipe into xargs")
                    .example("find . -name '*.log' | xargs -n 1 wc -l")
                    .note("piping keeps each executed command visible to the policy gate"),
            ))
        }
        "-printf" => {
            parser.pos = parser.args.len();
            Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                format!(
                    "find {word} is deferred: its format language is not implemented; supported verbs would need byte-exact cross-platform timestamp rendering"
                ),
            )
            .with_steer(
                Steer::new("formatting")
                    .use_instead("ls -l for sizes and times, or wc for counts")
                    .example("ls -l")
                    .note("-print (the default) still names every selected path"),
            ))
        }
        other if !other.starts_with('-') => Err(FlintError::runtime(
            FlintErrorCode::UnsupportedConstruct,
            format!(
                "find: paths must precede expression: '{other}'"
            ),
        )),
        other => Err(FlintError::runtime(
            FlintErrorCode::UnsupportedConstruct,
            format!(
                "find does not support {other}; supported: [paths] -name -iname -path -ipath -type f|d -maxdepth -mtime -mmin -size -newermt \\( expr \\) ! -not -a -o -print -prune (pipe into xargs instead of -exec)"
            ),
        )),
    }
}

pub fn find(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let validated = parse_find(args)?;

    let now = std::time::SystemTime::now();
    let mut output = String::new();
    let mut errors=Vec::new();
    for start in &validated.starts {
        let root = resolve_path(context.cwd, start);
        walk_find(
            context,
            &root,
            start,
            0,
            &validated,
            now,
            &mut output,
            &mut errors,
            FindTarget::Start,
        )?;
    }
    let mut result=CommandResult::success(output.into_bytes());
    if !errors.is_empty() {result.status=1;result.stderr=errors.concat().into_bytes();}
    Ok(result)
}

/// One filesystem entry as the evaluator sees it: everything a predicate may
/// consult, and nothing more.
struct FindEntry<'a> {
    display: &'a str,
    file_name: &'a str,
    is_dir: bool,
    is_file: bool,
    metadata: Option<&'a FileMetadata>,
}

/// Evaluator state for ONE entry's expression run. `pruned` resets per entry
/// on purpose: descent suppression is decided by whether `-prune` was actually
/// evaluated against THIS entry, which short-circuiting can skip.
struct FindEval<'a> {
    entry: FindEntry<'a>,
    now: std::time::SystemTime,
    pruned: bool,
    output: &'a mut String,
}

impl FindEval<'_> {
    /// GNU short-circuit semantics: AND skips its right side when the left is
    /// false; OR skips its right when the left is true. A `-print` buried in
    /// one branch therefore runs only where that branch is reached.
    fn eval(&mut self, expr: &FindExpr) -> bool {
        match expr {
            FindExpr::True => true,
            FindExpr::And(left, right) => {
                if self.eval(left) {
                    self.eval(right)
                } else {
                    false
                }
            }
            FindExpr::Or(left, right) => {
                if self.eval(left) {
                    true
                } else {
                    self.eval(right)
                }
            }
            FindExpr::Not(inner) => !self.eval(inner),
            FindExpr::Prune => {
                // Returns true always; when the entry is a directory the
                // walker sees `pruned` and stops descending. The side effect
                // fires whenever this node is EVALUATED -- even under a
                // negation, whose boolean result this true feeds.
                self.pruned = true;
                true
            }
            FindExpr::Print => {
                self.output.push_str(self.entry.display);
                self.output.push('\n');
                true
            }
            FindExpr::Predicate(predicate) => self.eval_predicate(predicate),
        }
    }

    fn eval_predicate(&mut self, predicate: &FindPredicate) -> bool {
        let metadata = self.entry.metadata;
        match predicate {
            FindPredicate::Name { pattern, insensitive } => {
                if *insensitive {
                    let lower_name = self.entry.file_name.to_lowercase();
                    glob_match(&pattern.to_lowercase(), &lower_name)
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
                'f' => self.entry.is_file,
                _ => self.entry.is_dir,
            },
            // Age arithmetic floors to whole units first, exactly like the
            // reference: a file modified 2.7 days ago counts as 2 days old.
            FindPredicate::Mtime(ordering, days) => {
                signed_age_ns(metadata, self.now).is_some_and(|age|
                    age.div_euclid(86_400_000_000_000).cmp(&i128::from(*days)) == *ordering)
            }
            // Pinned against the reference on this host (Git Bash findutils
            // 4.10), which does NOT truncate minutes the way it truncates
            // days: `+n`/`-n` compare ELAPSED TIME -- sub-second precision
            // included, which is why a file touched milliseconds ago still
            // satisfies `+0` there -- against n*60, and a bare `n` selects
            // the whole-minute window ending at n. Verified by boundary
            // matrices at 25..175 s and 12..60 h.
            FindPredicate::Mmin(ordering, minutes) => {
                let Some(age) = signed_age_ns(metadata, self.now) else { return false; };
                let upper = i128::from(*minutes) * 60_000_000_000;
                let lower = upper - 60_000_000_000;
                match ordering {
                    std::cmp::Ordering::Greater => age > upper,
                    std::cmp::Ordering::Less => age < upper,
                    std::cmp::Ordering::Equal => age >= lower && age < upper,
                }
            }
            FindPredicate::Size(ordering, count, unit) => {
                metadata.is_some_and(|m| {
                    // MSYS/GNU stat reports a logical size of zero for Windows directories.
                    let size = if cfg!(windows) && m.is_dir() { 0 } else { m.len() };
                    size.div_ceil(*unit).cmp(count) == *ordering
                })
            }
            // STRICTLY newer: a file stamped at the exact threshold instant is
            // not selected, matching the reference on the boundary.
            FindPredicate::NewerMt(threshold) => metadata
                .and_then(|m| m.modified().ok())
                .is_some_and(|modified| modified > *threshold),
        }
    }
}

/// Whole-unit age between the entry's modification time and `now`. `None`
/// means the host would not say (an unknowable mtime selects nothing).
fn signed_age_ns(metadata: Option<&FileMetadata>, now: std::time::SystemTime) -> Option<i128> {
    let modified = metadata?.modified().ok()?;
    Some(match now.duration_since(modified) {
        Ok(age) => age.as_nanos() as i128,
        Err(future) => -(future.duration().as_nanos() as i128),
    })
}

/// How `walk_find` is allowed to learn what a path is.
#[derive(Clone, Copy)]
enum FindTarget {
    /// Explicit operand: POSIX find -P examines the terminal link itself.
    Start,
    /// Resolve an ordinary entry through the broker.
    Resolve,
    /// Do not resolve it. The enumeration that produced this entry said the
    /// broker will not follow it -- a link out of its own directory, or a
    /// dangling one -- so it is reported with what the enumeration knew and
    /// nothing more, and never descended into. The reference does not follow
    /// symlinks either without `-L`.
    Unfollowed { is_dir: bool, is_reparse: bool },
}

fn walk_find(
    context: &mut BuiltinContext<'_>,
    absolute: &Path,
    display: &str,
    depth: usize,
    validated: &ValidatedFind,
    now: std::time::SystemTime,
    output: &mut String,
    errors: &mut Vec<String>,
    target: FindTarget,
) -> Result<(), FlintError> {
    context.io.assert_within_deadline_public()?;
    let mut report = |error| -> Result<(),FlintError> {
        let failure=OperandFailure::from_open_error(error)?;
        errors.push(format!("find: '{display}': {}\n",failure.reason()));
        Ok(())
    };
    let target = if matches!(target, FindTarget::Start) {
        if display.is_empty() {
            return report(crate::flint::io::io_error("find", absolute,
                std::io::Error::new(std::io::ErrorKind::NotFound, "empty operand")));
        }
        match context.io.find_root_is_reparse(absolute) {
            Ok(true) => FindTarget::Unfollowed { is_dir: false, is_reparse: true },
            Ok(false) => FindTarget::Resolve,
            Err(error) => return report(error),
        }
    } else { target };
    let metadata = match target {
        FindTarget::Start => unreachable!(),
        FindTarget::Resolve => match context.io.metadata_for_stat(absolute) {
            Ok(metadata)=>Some(metadata),Err(error)=>return report(error),
        },
        FindTarget::Unfollowed { .. } => None,
    };
    let is_dir = match target {
        FindTarget::Start => unreachable!(),
        FindTarget::Resolve => metadata.as_ref().is_some_and(|metadata| metadata.is_dir()),
        FindTarget::Unfollowed { is_dir, is_reparse } => is_dir && !is_reparse,
    };
    let is_file=match target {
        FindTarget::Start => unreachable!(),
        FindTarget::Resolve=>metadata.as_ref().is_some_and(|m|m.is_file()),
        FindTarget::Unfollowed {is_dir,is_reparse}=>!is_dir && !is_reparse,
    };
    let stripped=display.trim_end_matches(['/', '\\']);
    let file_name=if stripped.is_empty(){"/"}else{stripped.rsplit(['/', '\\']).next().unwrap_or(stripped)};
    let mut eval = FindEval {
        entry: FindEntry {
            display,
            file_name,
            is_dir,
            is_file,
            // An unfollowed entry has no metadata to test, and the predicates
            // already treat that as "selects nothing" rather than inventing an
            // answer -- `-size`, `-newermt` and the `-mtime` family all read
            // this as `None`.
            metadata: metadata.as_ref(),
        },
        now,
        pruned: false,
        output,
    };
    if eval.eval(&validated.expr) && validated.default_print {
        // No action anywhere in the expression, so the reference's implicit
        // -print fires for every entry whose WHOLE expression came out true.
        eval.output.push_str(display);
        eval.output.push('\n');
    }
    // An unfollowed entry was reported above; descending into it is the one
    // thing it is not allowed to do, whatever its type says.
    if !is_dir || eval.pruned || matches!(target, FindTarget::Unfollowed { .. }) {
        return Ok(());
    }
    if validated.max_depth.is_some_and(|max_depth| depth >= max_depth) {
        return Ok(());
    }
    let entries = match context.io.read_dir(absolute) {
        Ok(entries)=>entries,Err(error)=>return report(error),
    }.into_iter()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                entry.followable(),
                entry.is_dir(),
                entry.is_reparse(),
            )
        })
        .collect::<Vec<_>>();
    // Preserve the filesystem's enumeration order. In particular NTFS
    // collation is not Rust's case-sensitive string sort. Downstream head,
    // xargs and command substitution observe this order.
    for (entry, followable, entry_is_dir, is_reparse) in entries {
        let child = absolute.join(&entry);
        let child_display = if display.ends_with('/') {format!("{display}{entry}")} else {format!("{display}/{entry}")};
        let target = if followable && !is_reparse {
            FindTarget::Resolve
        } else {
            FindTarget::Unfollowed { is_dir: entry_is_dir, is_reparse }
        };
        walk_find(
            context,
            &child,
            &child_display,
            depth + 1,
            validated,
            now,
            output,
            errors,
            target,
        )?;
    }
    Ok(())
}

/// `find`-style glob over a single string: `*`, `?`, `[set]`.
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
                            let set: Vec<char> = pattern[pattern_index + 1..close].to_vec();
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
                column > 0 && table[row - 1][column - 1] && matcher(value[column - 1])
            };
        }
        pattern_index += token_width;
        row += 1;
    }
    table[row - 1][value.len()]
}

/// `[abc]`, `[a-c]`, `[!abc]`, `[^abc]` — one implementation, shared with the
/// shell's pathname matcher so `find -name` and `echo [ab].rs` cannot disagree
/// about what a bracket expression means.
pub(super) fn char_set_matches(set: &[char], ch: char) -> bool {
    char_set_matches_with_mask(set, None, ch)
}

pub(super) fn char_set_matches_masked(set: &[char], mask: &[bool], ch: char) -> bool {
    char_set_matches_with_mask(set, Some(mask), ch)
}

fn char_set_matches_with_mask(set: &[char], mask: Option<&[bool]>, ch: char) -> bool {
    let is_active = |index: usize| mask.map_or(true, |mask| mask.get(index).copied().unwrap_or(false));
    let negated = set.first().is_some_and(|ch| matches!(ch, '!' | '^')) && is_active(0);
    let mut matched = false;
    let mut index = if negated { 1 } else { 0 };
    while index < set.len() {
        if set[index] == '[' && is_active(index) && set.get(index+1) == Some(&':') {
            if let Some(end) = (index+2..set.len().saturating_sub(1)).find(|&j|
                set[j] == ':' && set[j+1] == ']' && is_active(j+1)) {
                let name = set[index+2..end].iter().collect::<String>();
                let class = match name.as_str() {
                    "alnum" => Some(ch.is_alphanumeric()), "alpha" => Some(ch.is_alphabetic()),
                    "blank" => Some(matches!(ch, ' ' | '\t')), "cntrl" => Some(ch.is_control()),
                    "digit" => Some(ch.is_ascii_digit()), "graph" => Some(!ch.is_control() && !ch.is_whitespace()),
                    "lower" => Some(ch.is_lowercase()), "print" => Some(!ch.is_control()),
                    "punct" => Some(ch.is_ascii_punctuation()), "space" => Some(ch.is_whitespace()),
                    "upper" => Some(ch.is_uppercase()), "xdigit" => Some(ch.is_ascii_hexdigit()),
                    _ => None,
                };
                if let Some(hit) = class {
                    matched |= hit;
                    index = end+2;
                    continue;
                }
            }
        }
        if index + 2 < set.len() && set[index + 1] == '-' && is_active(index + 1) {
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

// --- diff --------------------------------------------------------------------

const DIFF_MAX_LINES: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffMode { Normal, Unified, Brief }

#[derive(Debug, Clone)]
pub(crate) struct DiffPlan {
    pub files: Vec<String>,
    pub recursive: bool,
    mode: DiffMode,
    labels: Vec<String>,
    options: Vec<String>,
}

pub(crate) fn parse_diff_args(args: &[String]) -> Result<DiffPlan, FlintError> {
    let mut plan = DiffPlan { files: Vec::new(), recursive: false, mode: DiffMode::Normal,
        labels: Vec::new(), options: Vec::new() };
    let mut index = 0;
    let mut operands_only = false;
    while index < args.len() {
        let arg = args[index].as_str();
        if operands_only || arg == "-" || !arg.starts_with('-') {
            plan.files.push(arg.to_string());
        } else {
            match arg {
                "--" => operands_only = true,
                "--unified" => { if plan.mode != DiffMode::Brief { plan.mode = DiffMode::Unified; } },
                "--brief" => plan.mode = DiffMode::Brief,
                "--recursive" => plan.recursive = true,
                "--label" | "-L" => {
                    plan.options.push(arg.to_string());
                    index += 1;
                    let label = args.get(index).cloned().ok_or_else(|| FlintError::runtime(
                        FlintErrorCode::ExecutionFailed, "diff: --label requires a value"))?;
                    plan.labels.push(label.clone());
                    plan.options.push(label);
                    index += 1;
                    continue;
                }
                value if value.starts_with("--label=") => plan.labels.push(value[8..].to_string()),
                value if value.len() > 1 && !value.starts_with("--")
                    && value[1..].chars().all(|c| matches!(c, 'u' | 'q' | 'r')) => {
                    for flag in value[1..].chars() {
                        match flag {
                            'u' if plan.mode != DiffMode::Brief => plan.mode = DiffMode::Unified,
                            'q' => plan.mode = DiffMode::Brief,
                            'r' => plan.recursive = true,
                            _ => {}
                        }
                    }
                }
                other => return Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("diff supports normal, unified, brief and recursive comparison; got {other}"),
                )),
            }
            if arg != "--" { plan.options.push(arg.to_string()); }
        }
        index += 1;
    }
    if plan.labels.len() > 2 {
        return Err(FlintError::runtime(FlintErrorCode::UnsupportedConstruct, "diff supports at most two labels"));
    }
    Ok(plan)
}

fn diff_error(message: impl Into<String>) -> FlintError {
    FlintError::runtime(FlintErrorCode::ExecutionFailed, message)
}

type DiffFile = (Vec<u8>, Option<FileMetadata>);

fn diff_header(name: &str, explicit: Option<&String>, metadata: Option<&FileMetadata>) -> Result<String, FlintError> {
    if let Some(label) = explicit { return Ok(label.clone()); }
    if let Some(meta) = metadata {
        let stamp = meta.modified().map_err(|e| diff_error(format!("diff: cannot read modification time: {e}")))?;
        let time: chrono::DateTime<chrono::Local> = stamp.into();
        Ok(format!("{name}\t{}", time.format("%Y-%m-%d %H:%M:%S%.9f %z")))
    } else {
        Ok(name.to_string())
    }
}

fn compare_diff_files(plan: &DiffPlan, left_name: &str, right_name: &str,
    left: DiffFile, right: DiffFile, nested: bool, output: &mut Vec<u8>) -> Result<bool, FlintError> {
    if left.0 == right.0 { return Ok(false); }
    let left_label = plan.labels.first().map(String::as_str).unwrap_or(left_name);
    let right_label = plan.labels.get(1).map(String::as_str).unwrap_or(right_name);
    if plan.mode == DiffMode::Brief {
        output.extend_from_slice(format!("Files {left_label} and {right_label} differ\n").as_bytes());
    } else if left.0.contains(&0) || right.0.contains(&0) {
        output.extend_from_slice(format!("Binary files {left_label} and {right_label} differ\n").as_bytes());
    } else {
        if nested {
            output.extend_from_slice(b"diff ");
            for option in &plan.options { output.extend_from_slice(option.as_bytes()); output.push(b' '); }
            output.extend_from_slice(format!("{left_name} {right_name}\n").as_bytes());
        }
        let a = &left.0;
        let b = &right.0;
        let unified = plan.mode == DiffMode::Unified;
        let (lh,rh) = if unified {
            (diff_header(left_name, plan.labels.first(), left.1.as_ref())?,
             diff_header(right_name, plan.labels.get(1), right.1.as_ref())?)
        } else { (String::new(), String::new()) };
        output.extend(render_diff(a, b, &lh, &rh, unified)?);
    }
    Ok(true)
}

fn diff_child_name(root: &str, relative: &Path) -> String {
    let suffix = relative.to_string_lossy().replace('\\', "/");
    if suffix.is_empty() { root.to_string() }
    else if root.ends_with('/') { format!("{root}{suffix}") }
    else { format!("{root}/{suffix}") }
}

fn compare_diff_directories(
    plan: &DiffPlan, context: &BuiltinContext<'_>,
    left_root: &super::io::FlintBoundReadTree, right_root: &super::io::FlintBoundReadTree,
    relative: &Path, output: &mut Vec<u8>,
) -> Result<bool, FlintError> {
    use std::collections::{BTreeMap, BTreeSet};
    let left = context.io.diff_tree_directory(left_root, relative)?.into_iter()
        .map(|e| (e.file_name(), e)).collect::<BTreeMap<_,_>>();
    let right = context.io.diff_tree_directory(right_root, relative)?.into_iter()
        .map(|e| (e.file_name(), e)).collect::<BTreeMap<_,_>>();
    let names = left.keys().chain(right.keys()).collect::<BTreeSet<_>>();
    let mut changed = false;
    for name in names {
        let path = relative.join(name);
        let a = diff_child_name(&plan.files[0], &path);
        let b = diff_child_name(&plan.files[1], &path);
        match (left.get(name), right.get(name)) {
            (Some(l), Some(r)) => {
                if l.is_reparse() || r.is_reparse() {
                    return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                        "diff refuses reparse entries during directory comparison"));
                }
                match (l.is_dir(), r.is_dir()) {
                    (true, true) if plan.recursive => {
                        changed |= compare_diff_directories(plan, context, left_root, right_root, &path, output)?;
                    }
                    (true, true) => output.extend_from_slice(format!("Common subdirectories: {a} and {b}\n").as_bytes()),
                    (false, false) => {
                        let (lb,lm) = context.io.diff_tree_file(left_root, &path)?;
                        let (rb,rm) = context.io.diff_tree_file(right_root, &path)?;
                        changed |= compare_diff_files(plan, &a, &b, (lb,Some(lm)), (rb,Some(rm)), true, output)?;
                    }
                    (true, false) => { output.extend_from_slice(format!("File {a} is a directory while file {b} is a regular file\n").as_bytes()); changed = true; }
                    (false, true) => { output.extend_from_slice(format!("File {a} is a regular file while file {b} is a directory\n").as_bytes()); changed = true; }
                }
            }
            (Some(_), None) => { output.extend_from_slice(format!("Only in {}: {}\n", diff_child_name(&plan.files[0], relative), name.to_string_lossy()).as_bytes()); changed = true; }
            (None, Some(_)) => { output.extend_from_slice(format!("Only in {}: {}\n", diff_child_name(&plan.files[1], relative), name.to_string_lossy()).as_bytes()); changed = true; }
            _ => unreachable!(),
        }
    }
    Ok(changed)
}

pub(crate) fn diff(
    plan: &DiffPlan, stdin: &[u8], context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    if plan.files.len() != 2 {
        // Exit 1 means a successful comparison found differences. Invalid
        // invocation is trouble (2), never a completed comparison.
        let mut failure = CommandResult::failure("diff: expected exactly two files\n");
        failure.status = 2;
        return Ok(failure);
    }
    let mut names = plan.files.clone();
    let is_directory = |name: &str| -> Result<bool, FlintError> {
        if name == "-" { Ok(false) }
        else { Ok(context.io.metadata(&resolve_path(context.cwd, name))?.is_dir()) }
    };
    let diagnostic=|name:&str,error:FlintError| -> Result<CommandResult,FlintError> {
        let mut result=operand_failure("diff",name,&OperandFailure::from_open_error(error)?);
        result.status=2;Ok(result)
    };
    let ld=match is_directory(&names[0]) {Ok(value)=>value,Err(error)=>return diagnostic(&names[0],error)};
    let rd=match is_directory(&names[1]) {Ok(value)=>value,Err(error)=>return diagnostic(&names[1],error)};
    let mut output = Vec::new();
    let changed = if ld && rd {
        let l = context.io.bind_read_tree(&resolve_path(context.cwd, &names[0]))?;
        let r = context.io.bind_read_tree(&resolve_path(context.cwd, &names[1]))?;
        compare_diff_directories(plan, context, &l, &r, Path::new(""), &mut output)?
    } else {
        if ld || rd {
            let directory = if ld {0} else {1};
            let file = 1-directory;
            if names[file] == "-" { return Err(diff_error("diff: cannot compare standard input to a directory")); }
            let path = resolve_path(context.cwd, &names[file]);
            let basename = path.file_name().ok_or_else(|| diff_error("diff: file has no basename"))?;
            names[directory] = diff_child_name(&names[directory], Path::new(basename));
        }
        let read = |name: &str| -> Result<DiffFile, FlintError> {
            if name == "-" { Ok((stdin.to_vec(), None)) }
            else {
                let (bytes, metadata) = context.io.read_with_metadata(&resolve_path(context.cwd, name))?;
                Ok((bytes,Some(metadata)))
            }
        };
        let left=match read(&names[0]) {Ok(value)=>value,Err(error)=>return diagnostic(&names[0],error)};
        let right=match read(&names[1]) {Ok(value)=>value,Err(error)=>return diagnostic(&names[1],error)};
        compare_diff_files(plan,&names[0],&names[1],left,right,false,&mut output)?
    };
    let mut result = CommandResult::success(output);
    result.status = i32::from(changed);
    Ok(result)
}

#[cfg(test)]
fn unified_diff(left: &str, right: &str, left_label: &str, right_label: &str) -> Result<String, FlintError> {
    render_diff(left.as_bytes(), right.as_bytes(), left_label, right_label, true).map(|bytes| String::from_utf8(bytes).expect("UTF-8 inputs and headers"))
}

fn render_diff(
    left: &[u8],
    right: &[u8],
    left_label: &str,
    right_label: &str,
    unified: bool,
) -> Result<Vec<u8>, FlintError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Op {
        Keep,
        Remove,
        Add,
    }
    let left_lines: Vec<&[u8]> = left.split_inclusive(|byte| *byte == b'\n').collect();
    let right_lines: Vec<&[u8]> = right.split_inclusive(|byte| *byte == b'\n').collect();
    if left_lines.len() > DIFF_MAX_LINES || right_lines.len() > DIFF_MAX_LINES {
        return Err(FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("diff inputs exceed the {DIFF_MAX_LINES}-line builtin cap"),
        ));
    }
    // LCS table.
    let n = left_lines.len();
    let m = right_lines.len();
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if left_lines[i] == right_lines[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if left_lines[i] == right_lines[j] {
            ops.push(Op::Keep);
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            ops.push(Op::Remove);
            i += 1;
        } else {
            ops.push(Op::Add);
            j += 1;
        }
    }
    ops.extend(std::iter::repeat_n(Op::Remove, n - i));
    ops.extend(std::iter::repeat_n(Op::Add, m - j));

    // GNU normal diff groups consecutive additions/deletions into one
    // command. Empty ranges use the number of preceding lines.
    if !unified {
        fn range(start: usize, count: usize) -> String {
            match count {
                0 => start.to_string(),
                1 => (start+1).to_string(),
                _ => format!("{},{}", start+1, start+count),
            }
        }
        fn line(out: &mut Vec<u8>, prefix: &str, text: &[u8]) {
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(text);
            if !text.ends_with(b"\n") { out.extend_from_slice(b"\n\\ No newline at end of file\n"); }
        }
        let (mut a, mut b, mut index) = (0usize,0usize,0usize);
        let mut output = Vec::new();
        while index < ops.len() {
            if ops[index] == Op::Keep { a+=1; b+=1; index+=1; continue; }
            let (la,lb) = (a,b);
            while index < ops.len() && ops[index] != Op::Keep {
                match ops[index] { Op::Remove => a+=1, Op::Add => b+=1, _ => unreachable!() }
                index+=1;
            }
            let code = if a==la {'a'} else if b==lb {'d'} else {'c'};
            output.extend_from_slice(format!("{}{code}{}\n", range(la,a-la), range(lb,b-lb)).as_bytes());
            for text in &left_lines[la..a] { line(&mut output,"< ",text); }
            if code=='c' { output.extend_from_slice(b"---\n"); }
            for text in &right_lines[lb..b] { line(&mut output,"> ",text); }
        }
        return Ok(output);
    }

    const CONTEXT: usize = 3;
    // Mark which op indices are inside a hunk (change ± context).
    let mut include = vec![false; ops.len()];
    for (index, op) in ops.iter().enumerate() {
        if *op != Op::Keep {
            let from = index.saturating_sub(CONTEXT);
            let to = (index + CONTEXT + 1).min(ops.len());
            for slot in include.iter_mut().take(to).skip(from) {
                *slot = true;
            }
        }
    }

    let left_missing_newline = !left.is_empty() && !left.ends_with(b"\n");
    let right_missing_newline = !right.is_empty() && !right.ends_with(b"\n");
    let mut out = format!("--- {left_label}\n+++ {right_label}\n").into_bytes();
    let mut index = 0usize;
    let (mut left_line, mut right_line) = (0usize, 0usize);
    while index < ops.len() {
        if !include[index] {
            match ops[index] {
                Op::Keep => {
                    left_line += 1;
                    right_line += 1;
                }
                Op::Remove => left_line += 1,
                Op::Add => right_line += 1,
            }
            index += 1;
            continue;
        }
        // Hunk: consume contiguous included ops.
        let hunk_start = index;
        let (hunk_left_start, hunk_right_start) = (left_line, right_line);
        let mut hunk_left_count = 0usize;
        let mut hunk_right_count = 0usize;
        let mut body = Vec::new();
        while index < ops.len() && include[index] {
            match ops[index] {
                Op::Keep => {
                    body.push(b' ');
                    body.extend_from_slice(left_lines[left_line].strip_suffix(b"\n").unwrap_or(left_lines[left_line]));
                    body.push(b'\n');
                    if !left_lines[left_line].ends_with(b"\n") {
                        body.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                    left_line += 1;
                    right_line += 1;
                    hunk_left_count += 1;
                    hunk_right_count += 1;
                }
                Op::Remove => {
                    body.push(b'-');
                    body.extend_from_slice(left_lines[left_line].strip_suffix(b"\n").unwrap_or(left_lines[left_line]));
                    body.push(b'\n');
                    if left_missing_newline && left_line == left_lines.len() - 1 {
                        body.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                    left_line += 1;
                    hunk_left_count += 1;
                }
                Op::Add => {
                    body.push(b'+');
                    body.extend_from_slice(right_lines[right_line].strip_suffix(b"\n").unwrap_or(right_lines[right_line]));
                    body.push(b'\n');
                    if right_missing_newline && right_line == right_lines.len() - 1 {
                        body.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                    right_line += 1;
                    hunk_right_count += 1;
                }
            }
            index += 1;
        }
        let _ = hunk_start;
        let render_side = |start: usize, count: usize| -> String {
            let display_start = if count == 0 { start } else { start + 1 };
            if count == 1 {
                format!("{display_start}")
            } else {
                // GNU renders zero-length sides as `N,0`.
                format!("{display_start},{count}")
            }
        };
        out.extend_from_slice(format!(
            "@@ -{} +{} @@\n",
            render_side(hunk_left_start, hunk_left_count),
            render_side(hunk_right_start, hunk_right_count)
        ).as_bytes());
        out.extend(body);
    }
    Ok(out)
}

// --- cut ---------------------------------------------------------------------

fn parse_list(raw: &str) -> Result<Vec<(usize, usize)>, FlintError> {
    let mut ranges = Vec::new();
    for part in raw.split(',') {
        let range = if let Some((from, to)) = part.split_once('-') {
            let from = if from.is_empty() { 1 } else { parse_field(from)? };
            let to = if to.is_empty() { usize::MAX } else { parse_field(to)? };
            (from, to)
        } else {
            let value = parse_field(part)?;
            (value, value)
        };
        ranges.push(range);
    }
    Ok(ranges)
}

fn parse_field(raw: &str) -> Result<usize, FlintError> {
    raw.parse::<usize>()
        .ok()
        .filter(|value| *value >= 1)
        .ok_or_else(|| {
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("cut: invalid field value: {raw}"),
            )
        })
}

fn in_ranges(ranges: &[(usize, usize)], position: usize) -> bool {
    ranges.iter().any(|(from, to)| position >= *from && position <= *to)
}

/// The interpretation `cut` will execute. Records attached-vs-separated option
/// values — `-d:` and `-d :` both land here as the same delimiter — a
/// distinction a census re-parsing the raw argv would have to guess at, and got
/// wrong three times before this layer existed.
pub struct ValidatedCut {
    pub delimiter: String,
    pub fields: Option<Vec<(usize, usize)>>,
    pub characters: Option<Vec<(usize, usize)>>,
    pub only_delimited: bool,
    pub files: Vec<String>,
}

pub fn parse_cut(args: &[String]) -> Result<ValidatedCut, FlintError> {
    let mut delimiter = "\t".to_string();
    let mut fields: Option<Vec<(usize, usize)>> = None;
    let mut characters: Option<Vec<(usize, usize)>> = None;
    let mut only_delimited = false;
    let mut files = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-d" | "--delimiter" => {
                index += 1;
                delimiter = args.get(index).cloned().ok_or_else(|| {
                    FlintError::runtime(FlintErrorCode::ExecutionFailed, "cut: -d requires a value")
                })?;
            }
            "-f" | "--fields" => {
                index += 1;
                fields = Some(parse_list(args.get(index).map(String::as_str).unwrap_or(""))?);
            }
            "-c" | "--characters" => {
                index += 1;
                characters = Some(parse_list(args.get(index).map(String::as_str).unwrap_or(""))?);
            }
            "-s" | "--only-delimited" => only_delimited = true,
            value if value.starts_with("-d") && value.len() > 2 => {
                delimiter = value[2..].to_string();
            }
            value if value.starts_with("-f") && value.len() > 2 => {
                fields = Some(parse_list(&value[2..])?);
            }
            value if value.starts_with("-c") && value.len() > 2 => {
                characters = Some(parse_list(&value[2..])?);
            }
            value if !value.starts_with('-') || value == "-" => files.push(value.to_string()),
            other => {
                return Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("cut supports -d -f -c -s; got {other}"),
                ))
            }
        }
        index += 1;
    }
    Ok(ValidatedCut { delimiter, fields, characters, only_delimited, files })
}

pub fn cut(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let ValidatedCut { delimiter, fields, characters, only_delimited, files } = parse_cut(args)?;
    if files.len()>1 {return Err(FlintError::unsupported("cut with multiple files",0));}
    let input=match read_one_input(files.first().map(String::as_str),stdin,context)? {
        InputRead::Bytes(bytes)=>bytes,
        InputRead::Failed{name,failure}=>return Ok(operand_failure("cut",&name,&failure)),
    };
    let mut out=Vec::new();
    for line in byte_records(&input) {
        if let Some(ranges)=&characters {
            out.extend(line.iter().copied().enumerate().filter(|(i,_)|in_ranges(ranges,i+1)).map(|(_,b)|b));
        } else if let Some(ranges)=&fields {
            let delim=delimiter.as_bytes();
            if delim.is_empty() {return Ok(CommandResult::failure("cut: delimiter must not be empty\n"));}
            let mut start=0;let mut parts=Vec::new();
            while let Some(at)=line[start..].windows(delim.len()).position(|w|w==delim) {
                let end=start+at;parts.push(&line[start..end]);start=end+delim.len();
            }
            if parts.is_empty() {
                if !only_delimited {out.extend_from_slice(line);out.push(b'\n');}
                continue;
            }
            parts.push(&line[start..]);
            let mut selected=0;
            for (i,field) in parts.into_iter().enumerate() {
                if in_ranges(ranges,i+1) {
                    if selected>0 {out.extend_from_slice(delim);}
                    out.extend_from_slice(field);selected+=1;
                }
            }
        } else {
            return Ok(CommandResult::failure("cut: you must specify a list of fields (-f) or characters (-c)\n"));
        }
        out.push(b'\n');
    }
    Ok(CommandResult::success(out))
}

// --- tr ----------------------------------------------------------------------

/// A parsed character set is byte-oriented, like GNU tr in the C locale.
/// In particular a complement is over 0..=255, not over Unicode scalar values.
fn expand_tr_set(raw: &str) -> Result<Vec<u8>, FlintError> {
    fn atom(bytes: &[u8], i: &mut usize) -> Vec<u8> {
        let ch = bytes[*i];
        *i += 1;
        if ch != b'\\' || *i == bytes.len() {
            return vec![ch];
        }
        let ch = bytes[*i];
        *i += 1;
        if (b'0'..=b'7').contains(&ch) {
            let mut value = u16::from(ch - b'0');
            for _ in 0..2 {
                if *i == bytes.len() || !(b'0'..=b'7').contains(&bytes[*i]) {
                    break;
                }
                let next = value * 8 + u16::from(bytes[*i] - b'0');
                if next > 255 {
                    break;
                }
                value = next;
                *i += 1;
            }
            return vec![value as u8];
        }
        vec![match ch {
            b'a' => 7, b'b' => 8, b'f' => 12, b'n' => 10,
            b'r' => 13, b't' => 9, b'v' => 11, other => other,
        }]
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"[:") {
            if let Some(close) = bytes[i+2..].windows(2).position(|w| w == b":]") {
                let end = i + 2 + close;
                let name = &raw[i+2..end];
                let members: Vec<u8> = match name {
                    "upper" => (b'A'..=b'Z').collect(),
                    "lower" => (b'a'..=b'z').collect(),
                    "digit" => (b'0'..=b'9').collect(),
                    "alpha" => (b'A'..=b'Z').chain(b'a'..=b'z').collect(),
                    "alnum" => (b'0'..=b'9').chain(b'A'..=b'Z').chain(b'a'..=b'z').collect(),
                    "space" => vec![9, 10, 11, 12, 13, 32],
                    "print" => (32..=126).collect(),
                    other => return Err(FlintError::runtime(
                        FlintErrorCode::UnsupportedConstruct,
                        format!("tr does not support the [:{other}:] class"),
                    )),
                };
                out.extend(members);
                i = end + 2;
                continue;
            }
        }
        let first = atom(bytes, &mut i)[0];
        if i + 1 < bytes.len() && bytes[i] == b'-' {
            let mut end = i + 1;
            let last = atom(bytes, &mut end)[0];
            if first <= last {
                out.extend(first..=last);
                i = end;
                continue;
            }
        }
        out.push(first);
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ValidatedTr {
    delete: bool,
    from: Option<Vec<u8>>,
    to: Option<Vec<u8>>,
}

/// The same interpretation is used by the non-executing census and dispatch.
/// Unknown flags and character classes are refused here, not later at runtime.
pub fn parse_tr(args: &[String]) -> Result<ValidatedTr, FlintError> {
    let mut delete = false;
    let mut complement = false;
    let mut operands_only = false;
    let mut sets = Vec::new();
    for arg in args {
        if operands_only {
            sets.push(arg.as_str());
            continue;
        }
        match arg.as_str() {
            "--" => operands_only = true,
            "--delete" => delete = true,
            "--complement" => complement = true,
            a if a.starts_with('-') && a.len() > 1 => {
                if !a[1..].chars().all(|c| matches!(c, 'c' | 'C' | 'd')) {
                    return Err(FlintError::runtime(
                        FlintErrorCode::UnsupportedConstruct,
                        format!("tr supports SET1 SET2, -d and -c; got {arg}"),
                    ));
                }
                delete |= a.contains('d');
                complement |= a.contains('c') || a.contains('C');
            }
            _ => sets.push(arg.as_str()),
        }
    }
    // Missing operands retain their existing command-level failure. Interpret
    // every supplied, used set here so a runtime parser cannot disagree.
    let mut from = sets.first().map(|s| expand_tr_set(s)).transpose()?;
    if complement {
        if let Some(set) = &mut from {
            let mut present = [false; 256];
            for &b in set.iter() { present[b as usize] = true; }
            *set = (0..=255u8).filter(|&b| !present[b as usize]).collect();
        }
    }
    let to = if delete { None } else { sets.get(1).map(|s| expand_tr_set(s)).transpose()? };
    Ok(ValidatedTr { delete, from, to })
}

pub fn tr(args: &[String], stdin: &[u8]) -> Result<CommandResult, FlintError> {
    let ValidatedTr { delete, from, to } = parse_tr(args)?;
    let Some(from) = from else {
        return Ok(CommandResult::failure("tr: missing operand\n"));
    };
    if delete {
        let mut present = [false; 256];
        for b in from { present[b as usize] = true; }
        return Ok(CommandResult::success(stdin.iter().copied().filter(|&b| !present[b as usize]).collect::<Vec<_>>()));
    }
    let Some(mut to) = to else {
        return Ok(CommandResult::failure("tr: missing operand\n"));
    };
    if to.is_empty() {
        return Ok(CommandResult::failure("tr: when not truncating set1, string2 must be non-empty\n"));
    }
    if to.len() < from.len() {
        to.resize(from.len(), *to.last().unwrap());
    }
    let mut translation = std::array::from_fn::<_, 256, _>(|i| i as u8);
    for (a, b) in from.into_iter().zip(to) { translation[a as usize] = b; }
    Ok(CommandResult::success(stdin.iter().map(|&b| translation[b as usize]).collect::<Vec<_>>()))
}

// --- tee ---------------------------------------------------------------------

pub fn tee(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    super::builtins::reject_unknown_flags_for("tee", args, &["-a", "--append"])?;
    let append = args.iter().any(|arg| arg == "-a" || arg == "--append");
    let mut result=CommandResult::success(stdin.to_vec());
    for file in operands(args, &[]) {
        if let Err(error)=context.io.write(&resolve_path(context.cwd,file),stdin,append) {
            let failure=OperandFailure::from_open_error(error)?;
            let err=operand_failure("tee",file,&failure);
            result.status=err.status;result.stderr.extend(err.stderr);
        }
    }
    Ok(result)
}

// --- which / type ------------------------------------------------------------

// Interrogation is not command resolution. Do not acquire capabilities,
// search ambient PATH, or report denied or unhealthy grants as alternatives.
fn lookup_manifest_path<'a>(name: &str, context: &'a BuiltinContext<'_>) -> Option<&'a Path> {
    if context.manifest.denied.contains_key(name) || context.host.deny_approved_program(name) {
        return None;
    }
    context.manifest.executable_for(name, context.host).map(|path| path.as_path())
}

// Both queries support -a within the one-pinned-path-per-name manifest.
// Only which accepts --all. Never silently discard unsupported options.
fn lookup_args<'a>(command: &str, args: &'a [String]) -> Result<(bool, Vec<&'a str>), CommandResult> {
    let mut all = false;
    let mut names = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && (arg == "-a" || (command == "which" && arg == "--all")) {
            all = true;
        } else if options && arg.starts_with('-') && arg != "-" {
            let mut failure = CommandResult::failure(format!("{command}: unsupported option: {arg}\n"));
            failure.status = 2;
            return Err(failure);
        } else {
            names.push(arg.as_str());
            if command == "type" {
                options = false;
            }
        }
    }
    Ok((all, names))
}

pub fn which(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let (_, names) = match lookup_args("which", args) {
        Ok(parsed) => parsed,
        Err(failure) => return Ok(failure),
    };
    let mut out = String::new();
    let mut stderr = String::new();
    let mut missing = 0i32;
    let empty = names.is_empty();
    for name in names {
        if let Some(capability) = lookup_manifest_path(name, context) {
            out.push_str(&capability.to_string_lossy());
            out.push('\n');
        } else if super::builtins::is_builtin(name) {
            // Preserve Flint's builtin-only success convention.
            stderr.push_str(&format!("which: {name} is a Flint builtin, not a file\n"));
        } else {
            stderr.push_str(&format!("which: {name}: not found in Flint manifest\n"));
            // Do not wrap 256 missing names into a successful shell exit.
            missing = (missing + 1).min(255);
        }
    }
    Ok(CommandResult {
        status: if empty { 1 } else { missing },
        native_status: None,
        stdout: out.into_bytes(),
        stderr: stderr.into_bytes(),
        network: None,
    })
}

pub fn type_builtin(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let (all, names) = match lookup_args("type", args) {
        Ok(parsed) => parsed,
        Err(failure) => return Ok(failure),
    };
    let mut out = String::new();
    let mut status = 0;
    for name in names {
        let builtin = super::builtins::is_builtin(name);
        if builtin {
            out.push_str(&format!("{name} is a Flint builtin\n"));
        }
        if !builtin || all {
            if let Some(capability) = lookup_manifest_path(name, context) {
                out.push_str(&format!("{name} is {}\n", capability.to_string_lossy()));
            } else if !builtin {
                out.push_str(&format!("{name}: not found\n"));
                status = 1;
            }
        }
    }
    Ok(CommandResult {
        status,
        native_status: None,
        stdout: out.into_bytes(),
        stderr: Vec::new(),
        network: None,
    })
}

pub fn command_v(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    if args.first().map(String::as_str) != Some("-v") {
        return Ok(CommandResult::failure(
            "command: only `command -v NAME...` is supported\n",
        ));
    }
    if args.len() == 1 {
        return Ok(CommandResult::failure("command: -v: missing operand\n"));
    }

    let mut stdout = String::new();
    let mut status = 0;
    for name in &args[1..] {
        if super::builtins::is_builtin(name) {
            stdout.push_str(name);
            stdout.push('\n');
        } else if let Some(path) = context.manifest.executable_for(name, context.host) {
            stdout.push_str(&path.to_string_lossy());
            stdout.push('\n');
        } else if let Some(path) = context.host.find_executable_on_path(name) {
            stdout.push_str(&path.to_string_lossy());
            stdout.push('\n');
        } else {
            status = 1;
        }
    }
    Ok(CommandResult {
        status,
        native_status: None,
        stdout: stdout.into_bytes(),
        stderr: Vec::new(),
        network: None,
    })
}

// --- env (bare) --------------------------------------------------------------

pub fn env_print(env: &std::collections::BTreeMap<String, String>, exported: &std::collections::BTreeSet<String>) -> CommandResult {
    let mut out = String::new();
    for (key, value) in env.iter().filter(|(key, _)| exported.contains(*key)) {
        out.push_str(&format!("{key}={value}\n"));
    }
    CommandResult::success(out.into_bytes())
}

// --- sleep -------------------------------------------------------------------

/// `sleep` runs long without touching the filesystem, so the broker's deadline
/// check (FLINT-TIMEOUT-001) never sees it. It waits in short slices and asks
/// between them, which is what makes `timeout 1 sleep 30` return 124 instead of
/// sleeping for thirty seconds.
///
/// It is not the only builtin that can spend time between checkpoints — CPU
/// work and in-memory stdin processing can too — it is the one where the gap is
/// the entire point of the command. See `FlintIo::assert_within_deadline` for
/// what cooperative enforcement does and does not cover.
// One finite duration grammar for sleep and timeout; no NaN/negative
// values can reach Duration's panicking constructors.
pub(super) fn duration_seconds(raw: &str) -> Option<f64> {
    let (number, scale) = match raw.as_bytes().last() {
        Some(b's') => (&raw[..raw.len()-1], 1.0),
        Some(b'm') => (&raw[..raw.len()-1], 60.0),
        Some(b'h') => (&raw[..raw.len()-1], 3600.0),
        Some(b'd') => (&raw[..raw.len()-1], 86400.0),
        _ => (raw, 1.0),
    };
    let seconds = number.parse::<f64>().ok()? * scale;
    (seconds.is_finite() && seconds >= 0.0).then_some(seconds)
}

pub fn sleep_builtin(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    if args.is_empty() {
        return Ok(CommandResult::failure("sleep: missing operand\nTry 'sleep --help' for more information.\n"));
    }
    let mut seconds = 0.0;
    for raw in args {
        if raw.starts_with('-') {
            let option = raw.chars().nth(1).unwrap_or('-');
            return Ok(CommandResult::failure(&format!("sleep: unknown option -- {option}\nTry 'sleep --help' for more information.\n")));
        }
        let Some(value) = duration_seconds(raw) else {
            return Ok(CommandResult::failure(&format!("sleep: invalid time interval '{raw}'\nTry 'sleep --help' for more information.\n")));
        };
        seconds += value;
    }
    let cap = std::time::Duration::from_secs(300);
    // Preserve the existing resource ceiling without silently reporting that
    // a longer requested wait completed. An earlier deadline may interrupt it.
    let (bound, _) = context.io.effective_timeout(None);
    let requested = if seconds > cap.as_secs_f64() {
        if !bound.is_some_and(|limit| limit <= cap) {
            return Ok(CommandResult::failure("sleep: requested duration exceeds Flint's 300-second maximum\n"));
        }
        cap
    } else { std::time::Duration::from_secs_f64(seconds) };
    let started = std::time::Instant::now();
    let slice = std::time::Duration::from_millis(25);
    loop {
        context.io.assert_within_deadline_public()?;
        let remaining = requested.saturating_sub(started.elapsed());
        if remaining.is_zero() { break; }
        let (bound, _) = context.io.effective_timeout(None);
        std::thread::sleep(remaining.min(slice).min(bound.unwrap_or(slice)));
    }
    context.io.assert_within_deadline_public()?;
    Ok(CommandResult::success(Vec::new()))
}

// --- date --------------------------------------------------------------------

pub fn date(args: &[String]) -> Result<CommandResult, FlintError> {
    use chrono::{DateTime, Local, Utc};
    let utc = args.iter().any(|arg| arg == "-u" || arg == "--utc");
    let format = args
        .iter()
        .find(|arg| arg.starts_with('+'))
        .map(|arg| arg[1..].to_string());
    for arg in args {
        if !matches!(arg.as_str(), "-u" | "--utc") && !arg.starts_with('+') {
            return Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                format!("date supports -u and +FORMAT; got {arg}"),
            ));
        }
    }
    let now_utc: DateTime<Utc> = Utc::now();
    let rendered = if utc {
        render_date(&now_utc, format.as_deref())?
    } else {
        render_date(&now_utc.with_timezone(&Local), format.as_deref())?
    };
    Ok(CommandResult::success(format!("{rendered}\n").into_bytes()))
}

pub(super) fn render_date<Tz: chrono::TimeZone>(
    now: &chrono::DateTime<Tz>,
    format: Option<&str>,
) -> Result<String, FlintError>
where
    Tz::Offset: std::fmt::Display,
{
    let Some(format) = format else {
        return Ok(now.format("%a %b %e %H:%M:%S %Z %Y").to_string());
    };
    // Whitelisted specifier translation keeps unknown specifiers a structured
    // rejection instead of a chrono formatting panic.
    const SUPPORTED: &[char] = &[
        'Y', 'y', 'm', 'd', 'e', 'H', 'M', 'S', 's', 'j', 'a', 'A', 'b', 'B', 'T', 'D', 'F', 'R',
        'z', 'Z', 'N', 'u', '%',
    ];
    let mut chars = format.chars();
    let mut translated = String::new();
    while let Some(ch) = chars.next() {
        if ch != '%' { translated.push(ch); continue; }
        let specifier = chars.next().unwrap_or('%');
        if !SUPPORTED.contains(&specifier) {
            return Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                format!("date does not support %{specifier}"),
            ));
        }
        translated.push('%');
        translated.push(if specifier == 'N' { 'f' } else { specifier });
    }
    let mut rendered = String::new();
    use std::fmt::Write as _;
    write!(&mut rendered, "{}", now.format(&translated)).map_err(|_| FlintError::runtime(
        FlintErrorCode::UnsupportedConstruct, "unsupported date format"))?;
    Ok(rendered)
}

// --- seq ---------------------------------------------------------------------

pub fn seq(args: &[String]) -> Result<CommandResult, FlintError> {
    // Operands are parsed directly: a negative increment like `-1` is a
    // number here, never a flag.
    let numbers: Result<Vec<f64>, _> = args.iter().map(|value| value.parse::<f64>()).collect();
    let numbers = numbers.map_err(|_| {
        FlintError::runtime(FlintErrorCode::ExecutionFailed, "seq: invalid numeric operand")
    })?;
    let (first, increment, last) = match numbers.as_slice() {
        [last] => (1.0, 1.0, *last),
        [first, last] => (*first, 1.0, *last),
        [first, increment, last] => (*first, *increment, *last),
        _ => return Ok(CommandResult::failure("seq: expected 1-3 numeric operands\n")),
    };
    if increment == 0.0 {
        return Ok(CommandResult::failure("seq: increment must not be zero\n"));
    }
    let integral =
        first.fract() == 0.0 && increment.fract() == 0.0 && last.fract() == 0.0;
    let mut out = String::new();
    let mut current = first;
    let mut steps = 0u64;
    while (increment > 0.0 && current <= last) || (increment < 0.0 && current >= last) {
        if integral {
            out.push_str(&format!("{}\n", current as i64));
        } else {
            out.push_str(&format!("{current}\n"));
        }
        current += increment;
        steps += 1;
        if steps > 1_000_000 {
            return Err(FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                "seq output exceeds the 1,000,000-line builtin cap",
            ));
        }
    }
    Ok(CommandResult::success(out.into_bytes()))
}

// --- Tier 3 text utilities ---------------------------------------------------

pub fn nl(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    // `-ba` numbers blank lines too. The default leaves the number field blank
    // for them, which is what the pinned reference does.
    //
    // Options are parsed explicitly rather than through `operands`, which drops
    // anything option-shaped: that would silently swallow an unknown option and
    // would also read `-ba` as a flag even after `--`, where it is a filename.
    let mut number_all = false;
    let mut files = Vec::new();
    let mut options = true;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if options && arg == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && arg == "-ba" {
            number_all = true;
            index += 1;
            continue;
        }
        if options && arg.len() > 1 && arg.starts_with('-') && arg != "-" {
            return Ok(CommandResult::failure(format!("nl: unrecognized option '{arg}'\n")));
        }
        files.push(arg.to_string());
        index += 1;
    }
    // Numbering runs continuously across files, so this takes every operand
    // rather than the single-input path the other builtins use. Inputs are read
    // per-file: a file with no trailing newline keeps its last line separate
    // from the first line of the next operand.
    let mut result=CommandResult::success(Vec::new());
    let mut number=0usize;
    let mut remaining=stdin;
    if files.is_empty() {files.push("-".to_string());}
    for file in files {
        let source=if matches!(file.as_str(),"-"|"/dev/stdin") {std::mem::take(&mut remaining)} else {&[]};
        match read_one_input(Some(&file),source,context)? {
            InputRead::Failed{name,failure}=>{
                let err=operand_failure("nl",&name,&failure);
                result.status=err.status;result.stderr.extend(err.stderr);
            }
            InputRead::Bytes(bytes)=>for line in byte_records(&bytes) {
                if line.is_empty() && !number_all {result.stdout.extend_from_slice(b"       \n");}
                else {number+=1;result.stdout.extend_from_slice(format!("{number:>6}\t").as_bytes());
                    result.stdout.extend_from_slice(line);result.stdout.push(b'\n');}
            }
        }
    }
    Ok(result)
}

pub fn rev(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    // Options are parsed explicitly rather than through `operands`, which drops
    // anything option-shaped and would silently swallow an unknown one. `--`
    // ends option parsing, so a later `-ba` is a filename.
    let mut files = Vec::new();
    let mut options = true;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if options && arg == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && arg.len() > 1 && arg.starts_with('-') && arg != "-" {
            return Ok(CommandResult::failure(format!("rev: unrecognized option '{arg}'\n")));
        }
        files.push(arg.to_string());
        index += 1;
    }
    // `rev` accepts several inputs and reverses each in turn, so this reads them
    // per-file rather than through the single-input path other builtins use.
    let inputs = read_each_input(&files, stdin, context)?;
    let mut out = String::new();
    for bytes in inputs {
        let text = String::from_utf8_lossy(&bytes);
        // An unterminated final line stays unterminated, so the terminator is
        // re-applied per line rather than by splitting on it.
        let unterminated = !text.is_empty() && !text.ends_with('\n');
        // `split` leaves a trailing empty piece after a final '\n'; that is the
        // terminator, not a line, so it is dropped.
        let mut lines: Vec<&str> = text.split('\n').collect();
        if !unterminated {
            lines.pop();
        }
        let last = lines.len().saturating_sub(1);
        for (position, line) in lines.into_iter().enumerate() {
            // Characters are reversed within each line; line order is kept.
            out.extend(line.chars().rev());
            // The final line of an unterminated input must stay unterminated.
            if !unterminated || position != last {
                out.push('\n');
            }
        }
    }
    Ok(CommandResult::success(out.into_bytes()))
}

/// Expand a `paste -d` delimiter list into separator strings.
///
/// The four escapes verified against GNU coreutils 8.32 are supported. Any
/// other backslash form -- an unknown letter, a digit starting an octal escape,
/// or a trailing backslash -- is refused rather than silently reinterpreted,
/// because guessing at those would produce a separator the user never asked
/// for. An empty list is meaningful: it yields empty separators, which is not
/// the same as falling back to a tab.
fn expand_delimiters(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut chars = raw.chars();
    while let Some(value) = chars.next() {
        if value != '\\' {
            out.push(value.to_string());
            continue;
        }
        match chars.next() {
            Some('t') => out.push("\t".to_string()),
            Some('n') => out.push("\n".to_string()),
            Some('r') => out.push("\r".to_string()),
            Some('\\') => out.push("\\".to_string()),
            Some(other) if other.is_ascii_digit() => {
                return Err(format!(
                    "delimiter list contains an unsupported octal escape: \\{other}"
                ))
            }
            Some(other) => {
                return Err(format!("delimiter list contains an unsupported escape: \\{other}"))
            }
            None => return Err("delimiter list ends with an unescaped backslash".to_string()),
        }
    }
    Ok(out)
}

/// The separator for a given gap between fields.
///
/// The list cycles, so `-d ab` alternates gaps, and an empty list yields empty
/// separators rather than silently reverting to a tab.
fn separator_at(delimiters: &[String], position: usize) -> &str {
    if delimiters.is_empty() {
        return "";
    }
    delimiters[position % delimiters.len()].as_str()
}

/// A single interpretation of paste options, shared by dispatch and
/// effect declaration. The remainder of a short cluster after d is the
/// delimiter argument, never another flag or a file operand.
pub(super) struct PastePlan {
    pub(super) files: Vec<String>,
    delimiters: Vec<String>,
    serial: bool,
}

pub(super) fn parse_paste_args(args: &[String]) -> Result<PastePlan, CommandResult> {
    let mut delimiters = vec!["\t".to_string()];
    let mut serial = false;
    let mut files = Vec::new();
    let mut index = 0usize;
    let mut options = true;
    while index < args.len() {
        let arg = args[index].as_str();
        if !options || arg == "-" || !arg.starts_with('-') {
            files.push(arg.to_string());
        } else if arg == "--" {
            options = false;
        } else if arg == "--serial" {
            serial = true;
        } else if arg == "--delimiters" || arg.starts_with("--delimiters=") {
            let raw = if let Some(value) = arg.strip_prefix("--delimiters=") {
                value
            } else {
                index += 1;
                args.get(index).map(String::as_str).ok_or_else(||
                    CommandResult::failure("paste: option requires an argument -- 'd'\n"))?
            };
            delimiters = expand_delimiters(raw).map_err(|reason| CommandResult::failure(format!("paste: {reason}\n")))?;
        } else if !arg.starts_with("--") {
            let mut flags = arg[1..].char_indices().peekable();
            while let Some((at, flag)) = flags.next() {
                match flag {
                    's' => serial = true,
                    'd' => {
                        let suffix = &arg[1 + at + flag.len_utf8()..];
                        let raw = if suffix.is_empty() {
                            index += 1;
                            args.get(index).map(String::as_str).ok_or_else(||
                                CommandResult::failure("paste: option requires an argument -- 'd'\n"))?
                        } else {
                            suffix
                        };
                        delimiters = expand_delimiters(raw).map_err(|reason| CommandResult::failure(format!("paste: {reason}\n")))?;
                        break;
                    }
                    _ => return Err(CommandResult::failure(format!("paste: unrecognized option '{arg}'\n"))),
                }
            }
        } else {
            return Err(CommandResult::failure(format!("paste: unrecognized option '{arg}'\n")));
        }
        index += 1;
    }
    if files.is_empty() {
        files.push("-".to_string());
    }
    Ok(PastePlan { files, delimiters, serial })
}

pub fn paste(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let PastePlan { files, delimiters, serial } = match parse_paste_args(args) {
        Ok(plan) => plan,
        Err(failure) => return Ok(failure),
    };
    // Each named file owns a separate cursor, but every "-" reads the
    // same stdin stream. In parallel mode columns consume one line at a
    // time; in serial mode the first "-" consumes the remainder.
    let mut shared=byte_records(stdin);
    let mut result=CommandResult::success(Vec::new());
    let mut contents = Vec::with_capacity(files.len());
    for file in &files {
        if file == "-" {
            contents.push(None);
        } else {
            match read_one_input(Some(file), &[], context)? {
                InputRead::Bytes(bytes)=>contents.push(Some(byte_records(&bytes).map(<[u8]>::to_vec).collect::<Vec<_>>().into_iter())),
                InputRead::Failed{name,failure}=>{
                    let err=operand_failure("paste",&name,&failure);
                    if !matches!(failure,OperandFailure::IsDirectory) {return Ok(err);}
                    result.status=err.status;result.stderr.extend(err.stderr);
                    contents.push(Some(Vec::<Vec<u8>>::new().into_iter()));
                }
            }
        }
    }
    let mut out = Vec::new();
    if serial {
        for column in &mut contents {
            let mut position=0;
            loop {
                let line=match column {
                    Some(lines)=>lines.next(),
                    None=>shared.next().map(<[u8]>::to_vec),
                };
                let Some(line)=line else {break;};
                if position>0 {out.extend_from_slice(separator_at(&delimiters,position-1).as_bytes());}
                out.extend_from_slice(&line);
                position+=1;
            }
            out.push(b'\n');
        }
    } else {
        loop {
            let mut any=false;
            let mut row=Vec::new();
            for (index,column) in contents.iter_mut().enumerate() {
                if index>0 {row.extend_from_slice(separator_at(&delimiters,index-1).as_bytes());}
                let line=match column {
                    Some(lines)=>lines.next(),
                    None=>shared.next().map(<[u8]>::to_vec),
                };
                if let Some(line)=line {any=true;row.extend_from_slice(&line);}
            }
            if !any {break;}
            out.extend_from_slice(&row);
            out.push(b'\n');
        }
    }
    result.stdout=out;
    Ok(result)
}

/// When `comm` reports disordered input.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderCheck {
    /// Report disorder only once the merge has produced an unpairable line.
    ///
    /// This is the default, and it is why two identical unsorted files stay
    /// silent: every line pairs, so checking never activates. The gate is
    /// global across both inputs, so one unpairable line enables checking for
    /// both from that point on.
    Default,
    /// Always report disorder, and treat a report as fatal rather than a
    /// warning, so processing stops at the first disorder.
    Always,
    /// Never report disorder.
    Never,
}

/// One `comm` input plus the two-deep line history GNU keeps for it.
///
/// `current` is the line under comparison, `previous` the one before it and
/// `before_previous` the one before that. The history is required because at
/// end-of-file the last two lines are re-checked: an unpairable line may have
/// been discovered since the previous refill, which is what activates the check.
struct CommInput {
    lines: Vec<Vec<u8>>,
    /// Index of the next unread line.
    cursor: usize,
    shared_stdin: bool,
    current: Option<Vec<u8>>,
    previous: Option<Vec<u8>>,
    before_previous: Option<Vec<u8>>,
    warned: bool,
}

impl CommInput {
    fn load<'a>(context: &BuiltinContext<'_>, stdin: &mut impl Iterator<Item = &'a [u8]>, name: &str) -> Result<Result<Self, CommandResult>, FlintError> {
        let shared_stdin = name == "-";
        let bytes = if shared_stdin {
            Vec::new()
        } else {
            match read_one_input(Some(name),&[],context)? {
                InputRead::Bytes(bytes)=>bytes,
                InputRead::Failed{name,failure}=>return Ok(Err(operand_failure("comm",&name,&failure))),
            }
        };
        let lines:Vec<Vec<u8>>=byte_records(&bytes).map(<[u8]>::to_vec).collect();
        // The opening read is not order-checked, so seed `current` directly
        // rather than going through `advance`.
        let current = if shared_stdin { stdin.next().map(<[u8]>::to_vec) } else { lines.first().cloned() };
        let cursor = usize::from(current.is_some() && !shared_stdin);
        Ok(Ok(Self { lines, cursor, shared_stdin, current, previous: None, before_previous: None, warned: false }))
    }

    /// Take the next line, rotating the history the way GNU rotates its buffers.
    ///
    /// `current` becomes `None` once the input is exhausted.
    fn advance<'a>(&mut self, stdin: &mut impl Iterator<Item = &'a [u8]>) {
        self.before_previous = self.previous.take();
        self.previous = self.current.take();
        if self.shared_stdin {
            self.current = stdin.next().map(<[u8]>::to_vec);
        } else {
            self.current = self.lines.get(self.cursor).cloned();
            if self.current.is_some() {self.cursor += 1;}
        }
    }

    /// The pair to order-check after a refill: the last two lines at EOF, and
    /// the previous and current lines otherwise.
    fn check_pair(&self) -> (Option<&[u8]>, Option<&[u8]>) {
        if self.current.is_some() {
            (self.previous.as_deref(), self.current.as_deref())
        } else {
            (self.before_previous.as_deref(), self.previous.as_deref())
        }
    }
}

/// Whether a refill of `input` should be reported as disordered.
///
/// Returns false without looking at the lines when checking is off, when the
/// input has already been reported once, or -- in the default mode -- before
/// any unpairable line has been seen.
fn is_disordered(
    mode: OrderCheck,
    seen_unpairable: bool,
    input: &CommInput,
    pair: (Option<&[u8]>, Option<&[u8]>),
) -> bool {
    if mode == OrderCheck::Never || input.warned {
        return false;
    }
    if mode == OrderCheck::Default && !seen_unpairable {
        return false;
    }
    let (Some(previous), Some(current)) = pair else { return false; };
    // Byte order, matching memcmp2 rather than locale collation.
    previous > current
}

pub fn comm(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let mut suppress1 = false;
    let mut suppress2 = false;
    let mut suppress3 = false;
    let mut order_check = OrderCheck::Default;
    let mut files: Vec<String> = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg == "--check-order" {
            order_check = OrderCheck::Always;
            continue;
        }
        if options && arg == "--nocheck-order" {
            order_check = OrderCheck::Never;
            continue;
        }
        // Column selectors may be bundled, as in `-12`.
        let is_column_selector = options
            && arg.len() > 1
            && arg.starts_with('-')
            && arg[1..].bytes().all(|byte| matches!(byte, b'1' | b'2' | b'3'));
        if is_column_selector {
            for byte in arg[1..].bytes() {
                match byte {
                    b'1' => suppress1 = true,
                    b'2' => suppress2 = true,
                    _ => suppress3 = true,
                }
            }
            continue;
        }
        if options && arg.len() > 1 && arg.starts_with('-') {
            return Ok(CommandResult::failure(format!("comm: unrecognized option '{arg}'\n")));
        }
        files.push(arg.clone());
    }
    if files.len() != 2 {
        return Ok(CommandResult::failure("comm: expected exactly two files\n"));
    }
    let mut shared=byte_records(stdin);
    let left=match CommInput::load(context,&mut shared,&files[0])? {Ok(v)=>v,Err(failure)=>return Ok(failure)};
    let right=match CommInput::load(context,&mut shared,&files[1])? {Ok(v)=>v,Err(failure)=>return Ok(failure)};
    let mut inputs=[left,right];
    let column2_prefix = if suppress1 { "" } else { "\t" };
    let column3_prefix = match (suppress1, suppress2) {
        (false, false) => "\t\t",
        (true, true) => "",
        _ => "\t",
    };
    let mut out = Vec::new();
    let mut stderr = String::new();
    let mut seen_unpairable = false;

    while inputs[0].current.is_some() || inputs[1].current.is_some() {
        // GNU orders an exhausted input as if it held an infinitely large line,
        // so the surviving input's lines all become unpairable.
        let order = match (&inputs[0].current, &inputs[1].current) {
            (None, _) => 1,
            (_, None) => -1,
            (Some(left), Some(right)) => match left.cmp(right) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            },
        };

        let refill;
        if order == 0 {
            if !suppress3 {
                let line = inputs[0].current.clone().unwrap_or_default();
                out.extend_from_slice(column3_prefix.as_bytes());out.extend_from_slice(&line);out.push(b'\n');
            }
            refill = [true, true];
        } else {
            seen_unpairable = true;
            if order < 0 {
                if !suppress1 {
                    let line = inputs[0].current.clone().unwrap_or_default();
                    out.extend_from_slice(&line);out.push(b'\n');
                }
                refill = [true, false];
            } else {
                if !suppress2 {
                    let line = inputs[1].current.clone().unwrap_or_default();
                    out.extend_from_slice(column2_prefix.as_bytes());out.extend_from_slice(&line);out.push(b'\n');
                }
                refill = [false, true];
            }
        }

        for (index, fill) in refill.iter().enumerate() {
            if !fill {
                continue;
            }
            inputs[index].advance(&mut shared);
            if is_disordered(order_check, seen_unpairable, &inputs[index], inputs[index].check_pair()) {
                inputs[index].warned = true;
                stderr.push_str(&format!("comm: file {} is not in sorted order\n", index + 1));
                // --check-order makes the first disorder fatal, which is why the
                // trailing "input is not in sorted order" never appears for it.
                if order_check == OrderCheck::Always {
                    return Ok(CommandResult {
                        status: 1,
                        native_status: None,
                        stdout: out,
                        stderr: stderr.into_bytes(),
                        network: None,
                    });
                }
            }
        }
    }

    // Deferred to the very end, so the default mode reports the disorder as a
    // warning per file and fails once, here.
    let status = if inputs.iter().any(|input| input.warned) {
        stderr.push_str("comm: input is not in sorted order\n");
        1
    } else {
        0
    };
    Ok(CommandResult {
        status,
        native_status: None,
        stdout: out,
        stderr: stderr.into_bytes(),
        network: None,
    })
}

// --- du / df / realpath / readlink / stat ------------------------------------

pub(super) fn validate_du_args(args: &[String]) -> Result<(), FlintError> {
    super::builtins::reject_unknown_flags_for("du", args, &["-s", "--summarize", "-sh"])
}

pub fn du(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    validate_du_args(args)?;
    let human_readable = args.iter().any(|arg| arg == "-sh");
    let summarize = human_readable || args.iter().any(|arg| arg == "-s" || arg == "--summarize");
    let targets = operands(args, &[]);
    let targets: Vec<&str> = if targets.is_empty() { vec!["."] } else { targets };
    let mut out = String::new();
    for target in targets {
        let root = resolve_path(context.cwd, target);
        let mut lines = Vec::new();
        let total = du_walk(context, &root, target.trim_end_matches(['/', '\\']), summarize, &mut lines)?;
        if !summarize {
            lines.pop(); // The walker includes the root; append it once below.
            out.push_str(&lines.join(""));
        }
        let size = if human_readable {
            human_size(total)
        } else {
            total.div_ceil(1024).to_string()
        };
        out.push_str(&format!("{size}\t{}\n", target.trim_end_matches(['/', '\\'])));
    }
    Ok(CommandResult::success(out.into_bytes()))
}

fn du_walk(
    context: &mut BuiltinContext<'_>,
    absolute: &Path,
    display: &str,
    summarize: bool,
    lines: &mut Vec<String>,
) -> Result<u64, FlintError> {
    let metadata = context.io.metadata(absolute)?;
    if metadata.is_file() {
        return Ok(metadata.len());
    }
    let mut entries = context
        .io
        .read_dir(absolute)?
        .into_iter()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                entry.followable() && !entry.is_reparse(),
            )
        })
        .collect::<Vec<_>>();
    entries.sort();
    let mut total = 0u64;
    for (entry, followable) in entries {
        // A link the broker will not follow contributes what the reference says
        // it contributes: the link, not the tree behind it. `du` does not
        // traverse a symlink without `-L`, so counting the target here would
        // both overstate the directory and require resolving out of it.
        if !followable {
            continue;
        }
        let child = absolute.join(&entry);
        let child_display = format!("{display}/{entry}");
        let child_metadata = context.io.metadata(&child)?;
        if child_metadata.is_dir() {
            total += du_walk(context, &child, &child_display, summarize, lines)?;
        } else {
            total += child_metadata.len();
        }
    }
    if !summarize {
        lines.push(format!("{}\t{display}\n", total.div_ceil(1024)));
    }
    Ok(total)
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return bytes.to_string();
    }
    const UNITS: &[&str] = &["K", "M", "G", "T", "P"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1}{}", UNITS[unit])
    } else {
        format!("{:.0}{}", value.ceil(), UNITS[unit])
    }
}

/// One df argument interpretation for validation, effects and dispatch.
pub(super) fn df_args(args: &[String]) -> Result<(bool,Vec<&str>), FlintError> {
    let mut human = false;
    let mut options = true;
    let mut targets = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--" if options => options=false,
            "-h"|"--human-readable" if options => human=true,
            "-k" if options => human=false,
            value if options && value.starts_with('-') && value!="-" =>
                return Err(FlintError::unsupported(format!("df option {value}"),0)),
            value => targets.push(value),
        }
    }
    if targets.is_empty() {targets.push(".");}
    Ok((human,targets))
}

// Round upwards for df's human-readable display (not nearest, which can
// understate used space). Use integers so very large volumes stay precise.
fn df_human(bytes:u64)->String {
    if bytes<1024{return bytes.to_string();}
    let mut unit=1024u128;
    let units=["K","M","G","T","P","E"];
    let mut i=0;
    let n=bytes as u128;
    while i+1<units.len() && n>=unit*1024 {unit*=1024;i+=1;}
    if n<unit*10 {
        let tenths=(n*10).div_ceil(unit);
        if tenths<100{return format!("{}.{}{}",tenths/10,tenths%10,units[i]);}
    }
    let rounded=n.div_ceil(unit);
    if rounded>=1024 && i+1<units.len() {return format!("1.0{}",units[i+1]);}
    format!("{}{}",rounded,units[i])
}

pub fn df(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let (human,targets)=df_args(args)?;
    let mut out=if human {
        "Filesystem      Size       Used      Avail Use% Mounted on\n".to_string()
    }else{
        "Filesystem     1K-blocks       Used  Available Use% Mounted on\n".to_string()
    };
    for target in targets {
        let path=resolve_path(context.cwd,target);
        let (total,free)=context.io.disk_space(&path)?;
        let used=total.saturating_sub(free);
        let percent=if total==0{0}else{(used as u128*100).div_ceil(total as u128)};
        let size=|bytes:u64|if human{df_human(bytes)}else{(bytes/1024).to_string()};
        out.push_str(&format!("{:<14} {:>9} {:>10} {:>10} {:>3}% {}\n",
            "volume",size(total),size(used),size(free),percent,path.display()));
    }
    Ok(CommandResult::success(out.into_bytes()))
}

pub fn realpath(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let mut out = String::new();
    for target in operands(args, &[]) {
        let resolved = context.io.canonicalize(&resolve_path(context.cwd, target))?;
        out.push_str(&strip_verbatim(&resolved));
        out.push('\n');
    }
    Ok(CommandResult::success(out.into_bytes()))
}

pub fn readlink(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let canonical = args.iter().any(|arg| arg == "-f" || arg == "--canonicalize");
    let targets = operands(args, &[]);
    let Some(target) = targets.first() else {
        return Ok(CommandResult::failure("readlink: missing operand\n"));
    };
    let path = resolve_path(context.cwd, target);
    if canonical {
        let resolved = context.io.canonicalize(&path)?;
        return Ok(CommandResult::success(
            format!("{}\n", strip_verbatim(&resolved)).into_bytes(),
        ));
    }
    match context.io.read_link(&path)? {
        Some(link_target) => Ok(CommandResult::success(
            format!("{}\n", link_target.display()).into_bytes(),
        )),
        None => Ok(CommandResult::failure("")),
    }
}

pub fn stat(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let mut out = String::new();
    let mut result = CommandResult::success(Vec::new());
    let paths = operands(args, &[]);
    if paths.is_empty() { return Ok(CommandResult::failure("stat: missing operand\nTry 'stat --help' for more information.\n")); }
    for target in paths {
        let path = resolve_path(context.cwd, target);
        let metadata = match context.io.metadata_for_stat(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                let failure = super::builtins::OperandFailure::from_open_error(error)?;
                result.status = 1;
                result.stderr.extend(format!("stat: cannot stat '{target}': {}\n", failure.reason()).into_bytes());
                continue;
            }
        };
        let kind = if metadata.is_dir() {
            "directory"
        } else {
            "regular file"
        };
        let modified = metadata
            .modified()
            .ok()
            .map(|modified| chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339())
            .unwrap_or_else(|| "unknown".to_string());
        out.push_str(&format!(
            "  File: {target}\n  Size: {}\t{kind}\nModify: {modified}\nAccess: {}\n",
            metadata.len(),
            if metadata.readonly() {
                "read-only"
            } else {
                "read-write"
            }
        ));
    }
    result.stdout = out.into_bytes();
    Ok(result)
}

fn strip_verbatim(path: &Path) -> String {
    let rendered = path.to_string_lossy();
    rendered
        .strip_prefix("\\\\?\\")
        .unwrap_or(&rendered)
        .to_string()
}

// --- ps / kill (Flint children only) -----------------------------------------

pub(super) fn validate_ps_args(args: &[String]) -> Result<(),FlintError> {
    if !args.is_empty() && args!=["--"] {
        return Err(FlintError::unsupported("ps options: Flint only lists its own registered children",0));
    }
    Ok(())
}

pub fn ps(args:&[String],context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    validate_ps_args(args)?;
    context.io.inspect_processes()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    let mut out = String::from("  PID ELAPSED CMD\n");
    for child in host::list_children() {
        let elapsed_secs = now_ms.saturating_sub(child.started_at_ms) / 1_000;
        out.push_str(&format!(
            "{:>5} {:>7} {}\n",
            child.pid, elapsed_secs, child.program
        ));
    }
    Ok(CommandResult::success(out.into_bytes()))
}

pub fn kill(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let mut stderr = String::new();
    let mut status = 0;
    let pids = operands(args, &[]);
    if pids.is_empty() {
        return Ok(CommandResult::failure("kill: missing pid operand\n"));
    }
    for raw in pids {
        let Ok(pid) = raw.parse::<u32>() else {
            stderr.push_str(&format!("kill: invalid pid: {raw}\n"));
            status = 1;
            continue;
        };
        context.io.signal_process(pid)?;
        if let Err(reason) = host::kill_child(pid) {
            stderr.push_str(&format!("kill: {reason}\n"));
            status = 1;
        }
    }
    Ok(CommandResult {
        status,
        native_status: None,
        stdout: Vec::new(),
        stderr: stderr.into_bytes(),
        network: None,
    })
}

// --- shared helpers ----------------------------------------------------------

/// Read every input in order, `-` meaning stdin, keeping the files separate.
///
/// Used by builtins whose numbering continues across operands. Each input is
/// returned as its own chunk so a file lacking a trailing newline does not run
/// into the first line of the next one, and returns `None` when there are no
/// operands and stdin is the sole input.
fn read_each_input(
    files: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<Vec<Vec<u8>>, FlintError> {
    if files.is_empty() {
        return Ok(vec![stdin.to_vec()]);
    }
    let mut out = Vec::new();
    let mut remaining_stdin = stdin;
    for file in files {
        let bytes = if file == "-" {
            std::mem::take(&mut remaining_stdin).to_vec()
        } else {
            context.io.read(&resolve_path(context.cwd, file))?
        };
        out.push(bytes);
    }
    Ok(out)
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// The shared C44 behavioral fixture, captured from GNU coreutils 8.32.
    ///
    /// The same file drives the Standalone implementation, so the two are held
    /// to one set of expectations rather than each restating them.
    #[derive(serde::Deserialize)]
    #[cfg(code_dweller_internal_flint_oracle)]
    struct C44Fixture {
        files: std::collections::BTreeMap<String, String>,
        cases: Vec<C44Case>,
        #[serde(default)]
        refusals: Vec<C44Refusal>,
    }

    /// A form outside the owned scope. Both implementations must refuse it the
    /// same way, so the expectation is the shared contract rather than a
    /// capture from the reference.
    #[derive(serde::Deserialize)]
    #[cfg(code_dweller_internal_flint_oracle)]
    struct C44Refusal {
        id: String,
        builtin: String,
        args: Vec<String>,
        #[serde(default)]
        stderr: Option<String>,
    }

    #[derive(serde::Deserialize)]
    #[cfg(code_dweller_internal_flint_oracle)]
    struct C44Case {
        id: String,
        builtin: String,
        args: Vec<String>,
        expected: C44Expected,
    }

    #[derive(serde::Deserialize)]
    #[cfg(code_dweller_internal_flint_oracle)]
    struct C44Expected {
        status: i32,
        stdout: String,
        stderr: String,
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    fn c44_fixture() -> C44Fixture {
        serde_json::from_str(include_str!("../../flint-oracle/c44-cases-v1.json"))
            .expect("C44 fixture parses")
    }

    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn comm_and_nl_match_the_pinned_gnu_fixture() {
        let fixture = c44_fixture();
        assert!(fixture.cases.len() >= 9, "fixture lost cases");

        for case in &fixture.cases {
            // Every builtin is executed: skipping any of them would let the two
            // implementations drift while the fixture blobs still matched.
            assert!(
                matches!(case.builtin.as_str(), "comm" | "nl" | "paste" | "rev"),
                "{}: fixture names an unexpected builtin",
                case.id
            );
            let workspace = tempfile::tempdir().unwrap();
            for (name, content) in &fixture.files {
                std::fs::write(workspace.path().join(name), content).unwrap();
            }
            let host = crate::flint::host::StandaloneHost::with_effective_path([]);
            let io = crate::flint::io::FlintIo::new(&host);
            let manifest =
                crate::flint::manifest::CapabilityManifest::load(workspace.path(), &io).unwrap();
            for name in case.args.iter().filter(|arg| fixture.files.contains_key(*arg)) {
                io.authorize(crate::flint::io::AuthorizedPathEffect {
                    kind: crate::flint::io::EffectKind::Read,
                    path: workspace.path().join(name),
                    recursive: false,
                });
            }
            let mut cwd = workspace.path().to_path_buf();
            let mut env = std::collections::BTreeMap::new();
            let mut pending_exit = None;
            let mut context = BuiltinContext {
                io: &io,
                cwd: &mut cwd,
                logical_cwd: None,
                env: &mut env,
                host: &host,
                manifest: &manifest,
                pending_exit: &mut pending_exit,
            };
            let args: Vec<String> = case.args.clone();
            let result = match case.builtin.as_str() {
                "comm" => comm(&args, b"", &mut context),
                "nl" => nl(&args, b"", &mut context),
                "paste" => paste(&args, b"", &mut context),
                "rev" => rev(&args, b"", &mut context),
                other => panic!("unhandled builtin {other}"),
            }
            .unwrap_or_else(|error| panic!("{} returned error: {error:?}", case.id));

            assert_eq!(
                result.status, case.expected.status,
                "{}: status mismatch (stderr {:?})",
                case.id, String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&result.stdout),
                case.expected.stdout,
                "{}: stdout mismatch",
                case.id
            );
            assert_eq!(
                String::from_utf8_lossy(&result.stderr),
                case.expected.stderr,
                "{}: stderr mismatch",
                case.id
            );
        }

        for refusal in &fixture.refusals {
            let workspace = tempfile::tempdir().unwrap();
            for (name, content) in &fixture.files {
                std::fs::write(workspace.path().join(name), content).unwrap();
            }
            let host = crate::flint::host::StandaloneHost::with_effective_path([]);
            let io = crate::flint::io::FlintIo::new(&host);
            let manifest =
                crate::flint::manifest::CapabilityManifest::load(workspace.path(), &io).unwrap();
            for name in refusal.args.iter().filter(|arg| fixture.files.contains_key(*arg)) {
                io.authorize(crate::flint::io::AuthorizedPathEffect {
                    kind: crate::flint::io::EffectKind::Read,
                    path: workspace.path().join(name),
                    recursive: false,
                });
            }
            let mut cwd = workspace.path().to_path_buf();
            let mut env = std::collections::BTreeMap::new();
            let mut pending_exit = None;
            let mut context = BuiltinContext {
                io: &io,
                cwd: &mut cwd,
                logical_cwd: None,
                env: &mut env,
                host: &host,
                manifest: &manifest,
                pending_exit: &mut pending_exit,
            };
            let result = match refusal.builtin.as_str() {
                "comm" => comm(&refusal.args, b"", &mut context),
                "nl" => nl(&refusal.args, b"", &mut context),
                "paste" => paste(&refusal.args, b"", &mut context),
                "rev" => rev(&refusal.args, b"", &mut context),
                other => panic!("unhandled builtin {other}"),
            }
            .unwrap_or_else(|error| panic!("{} returned error: {error:?}", refusal.id));

            // A refusal must be a shell failure -- status 1, empty stdout, and
            // the agreed stderr -- not a silent success and not a runtime error.
            assert_eq!(result.status, 1, "{}: refusal must set status 1", refusal.id);
            assert_eq!(
                result.stdout.len(),
                0,
                "{}: refusal must not write stdout",
                refusal.id
            );
            let want = refusal.stderr.clone().unwrap_or_default();
            if !want.is_empty() {
                assert_eq!(
                    String::from_utf8_lossy(&result.stderr),
                    want,
                    "{}: refusal stderr mismatch",
                    refusal.id
                );
            }
        }
    }

    #[test]
    fn nl_numbers_blanks_with_ba_and_continues_across_files() {
        let workspace = tempfile::tempdir().unwrap();
        let host = crate::flint::host::StandaloneHost::with_effective_path([]);
        let io = crate::flint::io::FlintIo::new(&host);
        let manifest = crate::flint::manifest::CapabilityManifest::load(workspace.path(), &io)
            .unwrap();
        let f1 = workspace.path().join("one.txt");
        let f2 = workspace.path().join("two.txt");
        std::fs::write(&f1, b"one\n\nthree").unwrap();
        std::fs::write(&f2, b"alpha\nbeta").unwrap();
        // `nl` reads its operands, so authority for those reads must be declared
        // before the call -- Flint refuses undeclared effects.
        for path in [&f1, &f2] {
            io.authorize(crate::flint::io::AuthorizedPathEffect {
                kind: crate::flint::io::EffectKind::Read,
                path: path.clone(),
                recursive: false,
            });
        }
        let mut cwd = workspace.path().to_path_buf();
        let mut env = std::collections::BTreeMap::new();
        let mut pending_exit = None;
        let mut context = BuiltinContext {
            io: &io,
            cwd: &mut cwd,
            logical_cwd: None,
            env: &mut env,
            host: &host,
            manifest: &manifest,
            pending_exit: &mut pending_exit,
        };

        // Default: blank lines are skipped and leave the number field empty.
        let plain = nl(&argv(&["one.txt"]), b"", &mut context).unwrap();
        assert_eq!(String::from_utf8(plain.stdout).unwrap(), "     1\tone\n       \n     2\tthree\n");

        // `-ba`: every line is numbered, blanks included.
        let all = nl(&argv(&["-ba", "one.txt"]), b"", &mut context).unwrap();
        assert_eq!(String::from_utf8(all.stdout).unwrap(), "     1\tone\n     2\t\n     3\tthree\n");

        // Multiple operands: numbering continues rather than restarting.
        let multi = nl(&argv(&["one.txt", "two.txt"]), b"", &mut context).unwrap();
        assert_eq!(
            String::from_utf8(multi.stdout).unwrap(),
            "     1\tone\n       \n     2\tthree\n     3\talpha\n     4\tbeta\n"
        );
    }

    #[test]
    fn du_formats_sizes_in_postorder_and_honors_read_effects() {
        let workspace = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("Alpha/a")).unwrap();
        std::fs::create_dir_all(workspace.path().join("Alpha/z")).unwrap();
        std::fs::create_dir(workspace.path().join("Beta")).unwrap();
        std::fs::write(workspace.path().join("Alpha/a/one.bin"), vec![b'a'; 512]).unwrap();
        std::fs::write(workspace.path().join("Alpha/z/two.bin"), vec![b'z'; 1024]).unwrap();
        std::fs::write(workspace.path().join("Beta/three.bin"), vec![b'b'; 1024]).unwrap();
        std::fs::write(workspace.path().join("outside.bin"), vec![b'x'; 1536]).unwrap();

        let host = crate::flint::host::StandaloneHost::with_effective_path([bin.path().to_path_buf()]);
        let io = crate::flint::io::FlintIo::new(&host);
        for target in [workspace.path().join("Alpha"), workspace.path().join("Beta")] {
            io.authorize(crate::flint::io::AuthorizedPathEffect {
                kind: crate::flint::io::EffectKind::Read,
                path: target,
                recursive: true,
            });
        }
        let manifest = crate::flint::manifest::CapabilityManifest::load(workspace.path(), &io).unwrap();
        let mut cwd = workspace.path().to_path_buf();
        let mut env = std::collections::BTreeMap::new();
        let mut pending_exit = None;
        let mut context = BuiltinContext {
            io: &io,
            cwd: &mut cwd,
            logical_cwd: None,
            env: &mut env,
            host: &host,
            manifest: &manifest,
            pending_exit: &mut pending_exit,
        };

        let human = du(&argv(&["-sh", "Alpha"]), &mut context).unwrap();
        assert_eq!(human.stdout, b"1.5K\tAlpha\n");

        let unapproved = du(&argv(&["-sh", "outside.bin"]), &mut context).unwrap_err();
        assert!(unapproved.message.contains("undeclared Read effect"), "{unapproved:?}");

        let postorder = du(&argv(&["Alpha"]), &mut context).unwrap();
        assert_eq!(postorder.stdout, b"1\tAlpha/a\n1\tAlpha/z\n2\tAlpha\n");

        let summaries = du(&argv(&["-s", "Alpha", "Beta"]), &mut context).unwrap();
        assert_eq!(summaries.stdout, b"2\tAlpha\n1\tBeta\n");
        let long_summaries = du(&argv(&["--summarize", "Alpha", "Beta"]), &mut context).unwrap();
        assert_eq!(long_summaries.stdout, summaries.stdout);
    }

    #[test]
    fn command_v_reports_path_without_resolving_or_requesting_capability() {
        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let cargo = if cfg!(windows) {
            bin_dir.join("cargo.exe")
        } else {
            bin_dir.join("cargo")
        };
        std::fs::write(&cargo, b"cargo fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&cargo).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&cargo, permissions).unwrap();
        }

        let host = crate::flint::host::StandaloneHost::with_effective_path([bin_dir]);
        let io = crate::flint::io::FlintIo::new(&host);
        let manifest = crate::flint::manifest::CapabilityManifest::load(temp.path(), &io).unwrap();
        let mut cwd = temp.path().to_path_buf();
        let mut env = std::collections::BTreeMap::new();
        let mut pending_exit = None;
        let mut context = BuiltinContext {
            io: &io,
            cwd: &mut cwd,
            logical_cwd: None,
            env: &mut env,
            host: &host,
            manifest: &manifest,
            pending_exit: &mut pending_exit,
        };

        let result = command_v(&argv(&["-v", "cargo"]), &mut context).unwrap();
        assert_eq!(result.status, 0);
        assert_eq!(result.stdout, format!("{}\n", cargo.display()).into_bytes());
        assert!(host.drain_capability_requests().is_empty());
    }

    // --- find: the parser ---------------------------------------------------

    #[test]
    fn find_precedence_matches_the_reference() {
        // GNU binds NOT tightest, then AND (implicit or -a), then OR. These
        // shapes are pinned byte-for-byte against findutils 4.10 output in
        // the probe bench; here the PARSE must agree with that contract.
        let or = parse_find(&argv(&[".", "-name", "a", "-o", "-name", "b"])).unwrap();
        assert!(matches!(or.expr, FindExpr::Or(..)), "{:?}", or.expr);

        // `find . -type f -name x -o -name y` is ((type AND name) OR name):
        // the precedence trap. An OR of a bare name and an AND would flip
        // which entries print.
        let trap = parse_find(&argv(&[".", "-type", "f", "-name", "x", "-o", "-name", "y"]))
            .unwrap();
        match trap.expr {
            FindExpr::Or(left, right) => {
                assert!(matches!(*left, FindExpr::And(..)), "{left:?}");
                assert!(matches!(*right, FindExpr::Predicate(..)), "{right:?}");
            }
            other => panic!("expected Or at the top, got {other:?}"),
        }

        let not = parse_find(&argv(&[".", "!", "-name", "x", "-type", "f"])).unwrap();
        match not.expr {
            FindExpr::And(left, _) => assert!(matches!(*left, FindExpr::Not(..)), "{left:?}"),
            other => panic!("expected Not bound tighter than AND, got {other:?}"),
        }

        // Explicit spellings are the same operators.
        for spelling in [
            vec![".", "-name", "a", "-a", "-type", "f"],
            vec![".", "-name", "a", "-and", "-type", "f"],
            vec![".", "-not", "-name", "x"],
        ] {
            let parsed = parse_find(&argv(&spelling)).unwrap();
            assert!(
                matches!(parsed.expr, FindExpr::And(..)) || matches!(parsed.expr, FindExpr::Not(..)),
                "{spelling:?} -> {:?}",
                parsed.expr
            );
        }

        // A group overrides precedence: `( name a -o name b ) -type f`.
        let grouped = parse_find(&argv(&[
            ".",
            "(",
            "-name",
            "a",
            "-o",
            "-name",
            "b",
            ")",
            "-type",
            "f",
        ]))
        .unwrap();
        match grouped.expr {
            FindExpr::And(left, right) => {
                assert!(matches!(*left, FindExpr::Or(..)), "{left:?}");
                assert!(matches!(*right, FindExpr::Predicate(..)), "{right:?}");
            }
            other => panic!("grouped alternation misparsed: {other:?}"),
        }
    }

    #[test]
    fn find_default_print_wraps_only_when_no_action_exists() {
        // No action anywhere -> implicit print over the WHOLE expression.
        assert!(parse_find(&argv(&[".", "-name", "a", "-o", "-name", "b"])).unwrap().default_print);
        // -prune does not count as an action for this rule.
        assert!(parse_find(&argv([".", "-prune"].as_ref())).unwrap().default_print);
        // Any explicit action disables it.
        assert!(!parse_find(&argv(&[".", "-name", "a", "-print"])).unwrap().default_print);
        assert!(
            !parse_find(&argv(&[".", "-print", "-o", "-name", "b"])).unwrap().default_print,
            "an action in ONE branch still disables the implicit whole-expression print"
        );
    }

    #[test]
    fn find_maxdepth_is_global_wherever_it_appears() {
        let early = parse_find(&argv(&[".", "-maxdepth", "2", "-name", "a"])).unwrap();
        assert_eq!(early.max_depth, Some(2));
        // Late placement is legal, applies globally, and the last one wins
        // (pinned against findutils 4.10, which warns about nothing here).
        let late = parse_find(&argv(&[
            ".", "-maxdepth", "3", "-name", "a", "-o", "-maxdepth", "1", "-name", "b",
        ]))
        .unwrap();
        assert_eq!(late.max_depth, Some(1));
    }

    #[test]
    fn find_newermt_accepts_exactly_the_observed_timestamp_forms() {
        for form in ["2026-08-04", "2026-08-04 13:20", "2026-08-04 13:20:30"] {
            assert!(
                parse_find(&argv(&[".", "-newermt", form])).is_ok(),
                "{form} is observed demand"
            );
        }
        // Anything else is refused BEFORE traversal: no partial listing.
        let error = parse_find(&argv(&[".", "-newermt", "garbage"])).unwrap_err();
        assert!(error.message.contains("cannot interpret"), "{error:?}");
        assert!(parse_find(&argv(&[".", "-newermt", "2026-13-99"])).is_err());
    }

    #[test]
    fn find_structured_refusals_survive() {
        // Policy: execution stays outside enumeration.
        for denied in [
            vec![".", "-exec", "wc", "-c", "{}", ";"],
            vec![".", "-delete"],
        ] {
            let error = parse_find(&argv(&denied)).unwrap_err();
            assert!(error.message.contains("only enumerates"), "{error:?}");
        }
        // Deferred formatting language, with its own steer.
        let printf = parse_find(&argv(&[".", "-printf", "%s\\t%p\\n"])).unwrap_err();
        assert!(printf.message.contains("deferred"), "{printf:?}");
        // Unknown predicates stay named.
        let unknown = parse_find(&argv(&[".", "-lname", "x"])).unwrap_err();
        assert!(unknown.message.contains("-lname"), "{unknown:?}");
        // Paths cannot follow the expression.
        let late_path = parse_find(&argv(&[".", "-name", "a", "b"])).unwrap_err();
        assert!(late_path.message.contains("paths must precede"), "{late_path:?}");
    }

    /// Every distinct `find` argv the roadmap census recorded as REFUSED,
    /// normalized to real argv (shell escapes resolved, sanitizer ellipses
    /// replaced by benign words). Each must now either PARSE or refuse through
    /// its own structured path -- never the generic unsupported wall. This is
    /// the stale-refusal guard for the whole batch: if one starts failing,
    /// demand this was built for has regressed.
    #[test]
    fn every_observed_refused_find_shape_is_now_serviceable_or_honestly_refused() {
        const OBSERVED: &[&[&str]] = &[
            &[".", "-name", "*.ts", "-o", "-name", "*.tsx"],
            &[".", "-path", "*/src/*.ts", "-type", "f", "-not", "-path", "*/node_modules/*"],
            &[".", "-maxdepth", "2", "-type", "f", "(", "-name", "package.json", "-o", "-name", "Cargo.toml", ")"],
            &["C:\\Users\\alice\\.codedweller\\sessions", "-maxdepth", "1", "-type", "f", "-printf", "%T@ %p\\n"],
            &[".", "-name", "*task*", "-o", "-name", "*sched*", "-o", "-name", "*status*"],
            &["C:\\Users\\alice\\.codedweller", "-name", "*.sqlite", "-o", "-name", "*.db"],
            &[".", "-name", "oauth-providers.json", "-not", "-path", "*/node_modules/*"],
            &["E:/experimental", "-maxdepth", "3", "-type", "d", "-name", "models", "-not", "-path", "*/node_modules/*"],
            &["config", "-type", "f", "-printf", "%s\\t%p\\n"],
            &["sessions", "-type", "f", "-printf", "%s\\t%p\\n"],
            &[".", "-path", "./venv", "-prune", "-o", "-name", "streamer.py", "-path", "*vibevoice*", "-print"],
            &["E:/.codedweller", "-iname", "*profile*", "-o", "-iname", "*model*.json"],
            &["E:/.codedweller", "-name", "*.log", "-newermt", "2026-06-18"],
            &["src", "-maxdepth", "2", "-name", "main.tsx", "-o", "-maxdepth", "2", "-name", "App.tsx"],
            &[".", "-maxdepth", "2", "-type", "d", "-not", "-path", "*/node_modules/*", "-not", "-path", "*/.git/*"],
            &["/e", "-maxdepth", "2", "-iname", "*commandcode*", "-o", "-maxdepth", "2", "-iname", "*command-code*"],
            &["$USERPROFILE/.codedweller", "-maxdepth", "4", "-iname", "*server*.exe", "-o", "-maxdepth", "4", "-iname", "llama*.exe"],
            &["$LOCALAPPDATA", "-iname", "*.dmp", "-newermt", "2026-08-10"],
            &["$LOCALAPPDATA", "C:/Users/alice/.codedweller", "E:/.codedweller", "-maxdepth", "6", "-iname", "*Crashpad*", "-o", "-maxdepth", "6", "-iname", "EBWebView"],
            &[".", "-name", "corpus-v1.json", "-not", "-path", "*/node_modules/*"],
            &[".", "-iname", "*soul*", "-not", "-path", "*/node_modules/*", "-not", "-path", "*/target/*"],
            &[".", "-iname", "*flint_standalone*", "-o", "-iname", "*flint-standalone*"],
            &["C:/Users/alice/AppData/Local/antigravity", "(", "-iname", "*brain*", "-o", "-iname", "*cascade*", ")"],
            &["src-tauri/flint-oracle", "-name", "*.json", "-o", "-name", "*.toml", "-o", "-name", "*.yaml"],
            &[".", "-newermt", "2026-08-04 13:20", "-not", "-path", "./node_modules/*", "-not", "-path", "./.git/*", "-type", "f"],
            &["~/.codex", "-name", "*.jsonl", "-newermt", "2026-08-04 12:00"],
            &["~/.t3", "-maxdepth", "3", "(", "-name", "*.sqlite*", "-o", "-name", "*.db*", ")", "-exec", "ls", "-la", "{}", ";"],
            &["/e/sample_project/.superpowers", "-type", "f", "-newermt", "2026-08-04 12:00"],
            &["/e/sample_project", "-name", "*.md", "-newermt", "2026-08-04 15:00", "-not", "-path", "*/node_modules/*", "-not", "-path", "*/target/*"],
            &["/e/.codedweller/sessions/anchors", "-name", "*.jsonl", "-newermt", "2026-08-04"],
            &[".", "-iname", "*parity*", "-not", "-path", "./target/*"],
            &[".", "-maxdepth", "2", "-type", "f", "-newermt", "2026-08-01"],
            &["$LOCALAPPDATA", "-iname", "*.db", "-o", "-iname", "*.sqlite*"],
            &["C:/Users/alice/.codedweller", "-iname", "*.db", "-o", "-iname", "*.sqlite*"],
            &[".", "-iname", "*.patch", "-not", "-path", "./node_modules/*", "-not", "-path", "./.git/*"],
            &[".", "-iname", "*manifest*", "-not", "-path", "./node_modules/*", "-not", "-path", "./.git/*"],
            &[".", "-name", "*opt-in-dependency*", "-not", "-path", "./.git/*"],
            &[".", "-type", "d", "-iname", "*corpus*", "-not", "-path", "./node_modules/*", "-not", "-path", "./.git/*"],
            &[".", "-name", "*session-owned*", "-not", "-path", "./node_modules/*", "-not", "-path", "./.git/*"],
            &[".", "-path", "*spec*", "-name", "*.md", "-not", "-path", "./node_modules/*", "-not", "-path", "./.git/*"],
            &["/e/sample_project", "-maxdepth", "1", "-name", "scratch_snapshot_script.js", "-exec", "wc", "-c", "{}", ";"],
            &["~/.codedweller/models", "-name", "*.gguf", "-printf", "%f\\n"],
            &["$USERPROFILE/.codedweller", "-maxdepth", "2", "-iname", "*ledger*", "-o", "-maxdepth", "2", "-iname", "*account*"],
            &[".", "-maxdepth", "3", "-iname", "*token*", "-o", "-maxdepth", "3", "-iname", "*.jsonl"],
            &[".", "-maxdepth", "2", "-iname", "*fix*list*", "-o", "-maxdepth", "2", "-iname", "*fixes*.md"],
            &[".", "-type", "f", "-exec", "wc", "-l", "{}", "+"],
            &[".", "-path", "./node_modules", "-prune", "-o", "(", "-iname", "*oracle*", "-o", "-iname", "*corpus*", ")", "-print"],
            &["E:/.codedweller", "-maxdepth", "2", "-iname", "*usage*", "-o", "-maxdepth", "2", "-iname", "*ledger*"],
            &["E:/.codedweller", "-maxdepth", "2", "-mmin", "-20", "-type", "f"],
            &["E:/sample_project/the_cave", "E:/.codedweller", "-iname", "*history-audit*", "-o", "-iname", "*continuity-implementation*"],
            &["E:/sample_project/the_cave", "-mmin", "-90"],
            &["/e/sample_project", "-iname", "*.patch", "-o", "-iname", "*llama*patch*"],
            &["/e/code_dweller_dev", "-maxdepth", "2", "-iname", "LICENSE*", "-o", "-maxdepth", "2", "-iname", "*EULA*", "-o", "-maxdepth", "2", "-iname", "NOTICE*"],
            &["/e/code_dweller_dev/src/assets", "-iname", "*.txt", "-o", "-iname", "*.md", "-o", "-iname", "*license*"],
            &["/e/code_dweller_stable", "-iname", "*.TTF", "-o", "-iname", "*.otf", "-o", "-iname", "*.woff*"],
            &["/e/sample_project/src", "/e/sample_project/public", "-iname", "*.ttf", "-o", "-iname", "*.woff*", "-o", "-iname", "*.otf"],
            &["/e/.codedweller/deps/llama-runtime", "-maxdepth", "3", "-iname", "*.json", "-o", "-maxdepth", "3", "-iname", "*version*"],
            &["src", "-name", "*chatHistory*test*", "-o", "-name", "*.test.ts", "-path", "*store*"],
            &[".", "-path", "./node_modules", "-prune", "-o", "-name", "*.test.ts", "-print"],
            &[".", "-maxdepth", "3", "-iname", "*fix*list*", "-o", "-maxdepth", "3", "-iname", "*fixes*.md"],
            &["/c/Users/alice/.claude/projects", "-name", "*.jsonl", "-newermt", "2026-07-29", "!", "-newermt", "2026-07-30"],
            &["/e/.codedweller", "-name", "*ledger*", "-o", "-name", "*frontier*"],
            &["/e/sample_project", "-maxdepth", "3", "-iname", "*caveman*", "-o", "-maxdepth", "3", "-iname", "*.prompt*"],
            &[".", "-path", "./.git", "-prune", "-o", "-type", "f", "-print"],
            &[".", "-path", "./.git", "-prune", "-o", "(", "-name", "*.rs", "-o", "-name", "*.ts", "-o", "-name", "*.tsx", "-o", "-name", "*.md", ")", "-type", "f", "-print"],
            &[".", "-path", "./node_modules", "-prune", "-o", "-type", "f", "(", "-name", "*.ts", "-o", "-name", "*.tsx", ")", "-print"],
            &["src", "-name", "*.test.ts", "-o", "-name", "*.test.tsx", "-o", "-name", "*.browser.test.ts"],
        ];
        assert_eq!(OBSERVED.len(), 67, "the census recorded 67 distinct refused shapes");
        let mut serviceable = 0;
        for shape in OBSERVED {
            let args: Vec<String> = shape.iter().map(|w| w.to_string()).collect();
            match parse_find(&args) {
                Ok(_parsed) => serviceable += 1,
                Err(error) => {
                    let honest = error.message.contains("deferred")
                        || error.message.contains("only enumerates");
                    assert!(
                        honest,
                        "shape {shape:?} fell to the generic wall: {error:?}"
                    );
                }
            }
        }
        assert_eq!(
            serviceable, 60,
            "60 of 67 shapes are implemented; 4 printf + 3 exec stay honestly refused"
        );
    }

    // --- find: the evaluator ------------------------------------------------

    fn stamped_file(dir: &Path, name: &str, modified: SystemTime) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"contents").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        path
    }

    #[test]
    fn find_time_predicates_floor_units_and_compare_strictly() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(3 * 86_400 + 3600); // 3 days + 1h ago
        stamped_file(dir, "old.txt", old);
        stamped_file(dir, "fresh.txt", now - Duration::from_secs(30));

        let eval_name = |validated: &ValidatedFind, entry: &str| -> bool {
            let metadata = FileMetadata::physical(std::fs::metadata(dir.join(entry)).unwrap());
            let file_name = entry;
            let mut out = String::new();
            let mut eval = FindEval {
                entry: FindEntry {
                    display: entry,
                    file_name,
                    is_dir: metadata.is_dir(),
                    is_file: metadata.is_file(),
                    metadata: Some(&metadata),
                },
                now: SystemTime::now(),
                pruned: false,
                output: &mut out,
            };
            eval.eval(&validated.expr)
        };

        // Age floors FIRST: 3d+1h is 3 whole days, so -mtime +2 selects it
        // and -mtime +3 does not.
        let plus_two = parse_find(&argv(&[".", "-mtime", "+2"])).unwrap();
        assert!(eval_name(&plus_two, "old.txt"));
        let plus_three = parse_find(&argv(&[".", "-mtime", "+3"])).unwrap();
        assert!(!eval_name(&plus_three, "old.txt"));

        // Minutes compare RAW SECONDS on this host (pinned empirically):
        // a 30-second-old file is inside `-mmin -1`, selected by `+0`,
        // and NOT older than one minute.
        let mmin = parse_find(&argv(&[".", "-mmin", "-1"])).unwrap();
        assert!(eval_name(&mmin, "fresh.txt"));
        let mmin_zero_plus = parse_find(&argv(&[".", "-mmin", "+0"])).unwrap();
        assert!(eval_name(&mmin_zero_plus, "fresh.txt"), "any positive age is > 0 minutes");
        // Bare n selects the whole-minute window ENDING at n: exact-1 is
        // [0,60), so the 30-second file IS "1 minute ago" to the reference.
        let mmin_exact_one = parse_find(&argv(&[".", "-mmin", "1"])).unwrap();
        assert!(eval_name(&mmin_exact_one, "fresh.txt"));
        let mmin_exact_two = parse_find(&argv(&[".", "-mmin", "2"])).unwrap();
        assert!(!eval_name(&mmin_exact_two, "fresh.txt"));
        // While DAYS truncate before comparing (the classic contract):
        // 3d+1h old is 3 whole days, so +3 does not select it.
        let plus_three = parse_find(&argv(&[".", "-mtime", "+3"])).unwrap();
        assert!(!eval_name(&plus_three, "old.txt"));
    }

    #[test]
    fn find_short_circuit_and_prune_side_effects_behave_like_the_reference() {
        // Print placement observes evaluation order without any filesystem:
        // `name x -print -o name y` prints only where the LEFT branch runs.
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(dir.join("x.txt"), b"").unwrap();

        let run = |words: &[&str], display: &str, is_dir: bool, name: &str| -> (bool, String) {
            let validated = parse_find(&argv(words)).unwrap();
            let mut out = String::new();
            let mut eval = FindEval {
                entry: FindEntry { display, file_name: name, is_dir, is_file: !is_dir, metadata: None },
                now: SystemTime::now(),
                pruned: false,
                output: &mut out,
            };
            let matched = eval.eval(&validated.expr);
            (matched && validated.default_print, out)
        };

        // OR short-circuits on true: the right branch's print never runs.
        let (_, printed) = run(
            &[".", "-name", "x.txt", "-print", "-o", "-name", "y", "-print"],
            "./x.txt", false, "x.txt",
        );
        assert_eq!(printed, "./x.txt\n");

        // AND short-circuits on false: prune after a failing test never fires.
        let (matched, printed) = run(
            &[".", "-name", "nope", "-prune", "-print"],
            "./d", true, "d",
        );
        assert!(!matched);
        assert_eq!(printed, "", "short-circuited print must not run");
        let pruned_flag = {
            let validated = parse_find(&argv(&[".", "-name", "nope", "-prune"])).unwrap();
            let mut out = String::new();
            let mut eval = FindEval {
                entry: FindEntry { display: "./d", file_name: "d", is_dir: true, is_file: false, metadata: None },
                now: SystemTime::now(),
                pruned: false,
                output: &mut out,
            };
            eval.eval(&validated.expr);
            eval.pruned
        };
        assert!(!pruned_flag, "an unevaluated prune has no side effect");

        // An evaluated prune marks descent suppression even when the branch
        // containing it is negated away: `! ( name d -prune )` is false for
        // the entry, but the prune RAN, so descent still stops.
        let negated = {
            let validated =
                parse_find(&argv(&[".", "!", "(", "-name", "d", "-prune", ")"])).unwrap();
            let mut out = String::new();
            let mut eval = FindEval {
                entry: FindEntry { display: "./d", file_name: "d", is_dir: true, is_file: false, metadata: None },
                now: SystemTime::now(),
                pruned: false,
                output: &mut out,
            };
            let matched = eval.eval(&validated.expr);
            (matched, eval.pruned)
        };
        assert_eq!(
            negated,
            (false, true),
            "the inner prune fired and returned true, ! flipped the result, descent still stops"
        );
    }

    #[test]
    fn glob_match_covers_star_question_and_sets() {
        assert!(glob_match("*.txt", "notes.txt"));
        assert!(!glob_match("*.txt", "notes.rs"));
        assert!(glob_match("a?c", "abc"));
        assert!(glob_match("[a-c]1", "b1"));
        assert!(!glob_match("[!a-c]1", "b1"));
        assert!(glob_match("./sub/*.rs", "./sub/lib.rs"));
    }

    #[test]
    fn unified_diff_matches_gnu_shape() {
        let body = unified_diff("a\nb\nc\n", "a\nx\nc\n", "left", "right").unwrap();
        assert_eq!(
            body,
            "--- left\n+++ right\n@@ -1,3 +1,3 @@\n a\n-b\n+x\n c\n"
        );
    }

    #[test]
    fn tr_sets_expand_ranges_and_classes() {
        assert_eq!(expand_tr_set("a-c").unwrap(), vec![b'a', b'b', b'c']);
        assert_eq!(expand_tr_set("\\n").unwrap(), vec![b'\n']);
        assert!(expand_tr_set("[:upper:]").unwrap().contains(&b'Q'));
    }

    #[test]
    fn seq_renders_integer_ranges() {
        let result = seq(&["3".to_string()]).unwrap();
        assert_eq!(result.stdout, b"1\n2\n3\n");
        let reverse = seq(&["3".to_string(), "-1".to_string(), "1".to_string()]).unwrap();
        assert_eq!(reverse.stdout, b"3\n2\n1\n");
    }

    #[test]
    fn cut_field_lists_parse_ranges() {
        assert_eq!(parse_list("1,3").unwrap(), vec![(1, 1), (3, 3)]);
        assert_eq!(parse_list("2-").unwrap(), vec![(2, usize::MAX)]);
        assert_eq!(parse_list("1-3").unwrap(), vec![(1, 3)]);
    }
}

/// FLINT-ENV-001: report the environment-filtering policy itself.
///
/// Flint clears the environment and repopulates from an allowlist. That is the
/// right default, and it is invisible: a variable the host defines but Flint
/// withholds reads exactly like a variable the machine has never had. The agent
/// that hit this could not have discovered the truth, because the probe it used
/// to check ran inside the same filtered environment.
pub fn env_policy() -> CommandResult {
    let mut out = String::new();
    out.push_str(
        "Flint runs commands in a sanitized environment: the host environment is\n\
         cleared and repopulated from a fixed allowlist. A variable absent here may\n\
         still be defined on the host. This is a filter, not a missing tool.\n\n\
         Allowed through to child processes:\n",
    );
    for name in super::manifest::ENVIRONMENT_ALLOWLIST {
        out.push_str("  ");
        out.push_str(name);
        out.push('\n');
    }
    out.push_str(
        "\nPATH contains Flint command aliases, healthy approved program directories,\n\
         and Windows system directories for native child-tool discovery. Flint\n\
         command heads still require their own manifest grants. The host PATH is\n\
         not inherited; native descendants retain the root process restrictions.\n\
         FLINT_ENV_FILTERED=1 marks any environment Flint has filtered.\n",
    );
    CommandResult::success(out.into_bytes())
}
