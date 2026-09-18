//! Semantic proof keys: the smallest class a differential fixture may promote.
//!
//! # Why flags plus input mode is not enough
//!
//! A fixture proves the behaviour it exercised. Grading proof transfer by flag
//! set treats every invocation sharing a flag set as one behaviour, which is
//! false for every tool that interprets an argument:
//!
//! ```text
//!   grep -E 'foo'          proves literal matching in ERE
//!   grep -E 'a(b|c)+$'     alternation, grouping, quantifier, anchor
//!                          -> same flag set, four untested constructs
//! ```
//!
//! So the key is built from the **interpreted structure Flint produced**, taken
//! from [`ValidatedInvocation`] wherever the validator exposes it, rather than
//! re-derived from raw argv by a second parser that could disagree with it.
//!
//! # Why a key also carries observables
//!
//! A class can be well-defined and still unprovable, because the defining
//! behaviour is invisible to the comparison being run. The differential oracle
//! compares stdout, stderr, exit code and the resulting filesystem tree. It does
//! not measure time.
//!
//! ```text
//!   sleep 2     stdout ""   stderr ""   exit 0   tree unchanged
//!   sleep 0     stdout ""   stderr ""   exit 0   tree unchanged
//! ```
//!
//! Those are identical in all four compared dimensions, so a passing `sleep`
//! fixture proves that `sleep` exits silently with status 0 — not that it
//! sleeps. Grading it TRUE NATIVE would state, on the strength of evidence that
//! cannot distinguish the two, that Flint's `sleep` is correct.
//!
//! A key therefore declares the observables its claim depends on, and a fixture
//! may promote it only when the oracle compares **all** of them.

use super::{
    builtins::{
        AwkAction, AwkExpr, AwkPattern, AwkProgram, AwkRule, AwkRulePattern, AwkStatement,
        AwkValue, SedAction, SedAddress, SedProgram, ValidatedGrep,
    },
    coreutils::{FindExpr, FindPredicate},
    validate::ValidatedInvocation,
};

/// A dimension of observable behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observable {
    Stdout,
    Stderr,
    ExitCode,
    /// Paths and file contents after the command runs.
    FileTree,
    /// How long the command took. Not compared.
    ElapsedTime,
    /// Permissions, ownership, timestamps. Not compared.
    FileMetadata,
    /// Reads the host clock, so two correct runs disagree. Not comparable at
    /// all by a differential, rather than merely uncompared today.
    WallClock,
}

/// What the differential oracle actually compares, and the whole of it.
pub const ORACLE_COMPARES: &[Observable] = &[
    Observable::Stdout,
    Observable::Stderr,
    Observable::ExitCode,
    Observable::FileTree,
];

/// The smallest class a fixture may promote, plus what proving it requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofKey {
    pub tool: String,
    /// The semantic equivalence class, as interpreted structure.
    pub class: String,
    pub requires: Vec<Observable>,
}

impl ProofKey {
    /// Whether a passing differential fixture can establish this key at all.
    ///
    /// False means the oracle cannot see the behaviour the key names. Such a
    /// key is reported `UNPROVEN — unmeasured observable`, never proven and
    /// never quietly dropped from the denominator.
    pub fn provable_by_oracle(&self) -> bool {
        self.requires.iter().all(|o| ORACLE_COMPARES.contains(o))
    }

    pub fn unmeasured(&self) -> Vec<Observable> {
        self.requires
            .iter()
            .copied()
            .filter(|o| !ORACLE_COMPARES.contains(o))
            .collect()
    }

    /// Stable identity for matching a fixture's key against an observed key.
    pub fn id(&self) -> String {
        format!("{}::{}", self.tool, self.class)
    }
}

fn io(piped: bool) -> &'static str {
    if piped {
        "in=pipe"
    } else {
        "in=direct"
    }
}

/// Flags present, as a sorted deduplicated list of canonical short forms.
fn flag_set(args: &[String]) -> Vec<String> {
    let mut flags: Vec<String> = Vec::new();
    for arg in args {
        if !arg.starts_with('-') || arg == "-" || arg == "--" {
            continue;
        }
        if arg.starts_with("--") {
            flags.push(arg.split('=').next().unwrap_or(arg).to_string());
            continue;
        }
        if arg.is_char_boundary(1) && arg[1..].chars().all(|c| c.is_ascii_digit()) {
            flags.push("-NUM".to_string());
            continue;
        }
        for ch in arg.chars().skip(1).filter(|c| c.is_ascii_alphabetic()) {
            flags.push(format!("-{ch}"));
        }
    }
    flags.sort();
    flags.dedup();
    flags
}

fn has(args: &[String], short: char, long: &str) -> bool {
    args.iter().any(|a| {
        a == long
            || (a.starts_with('-')
                && !a.starts_with("--")
                && a.chars().skip(1).any(|c| c == short))
    })
}

/// Which regex constructs a pattern uses, in the dialect Flint will read it as.
///
/// This is the difference between "a `grep -E` fixture passed" and "ERE
/// alternation works". Constructs are dialect-sensitive: in BRE, `+` and `|`
/// are ordinary characters, so a BRE pattern containing them exercises literal
/// matching and must not be credited with quantifier or alternation support.
fn regex_constructs(pattern: &str, dialect: &str) -> Vec<&'static str> {
    if dialect == "fixed" {
        return vec!["literal"];
    }
    let extended = dialect == "ere";
    let mut found: Vec<&'static str> = Vec::new();
    let mut chars = pattern.chars().peekable();
    let mut escaped_next = false;
    while let Some(ch) = chars.next() {
        if escaped_next {
            // A backslash-escaped character. In BRE the escape is what *turns
            // on* the construct; in ERE it turns it off.
            match ch {
                '+' | '?' | '|' | '(' | ')' | '{' if !extended => found.push(match ch {
                    '+' | '?' | '{' => "quantifier",
                    '|' => "alternation",
                    _ => "group",
                }),
                'd' | 'w' | 's' | 'b' | '<' | '>' => found.push("escape-class"),
                _ => found.push("escaped-literal"),
            }
            escaped_next = false;
            continue;
        }
        match ch {
            '\\' => escaped_next = true,
            '^' | '$' => found.push("anchor"),
            '[' => found.push("char-class"),
            '.' => found.push("any-char"),
            '*' => found.push("quantifier"),
            '+' | '?' | '{' if extended => found.push("quantifier"),
            '|' if extended => found.push("alternation"),
            '(' if extended => found.push("group"),
            _ => {}
        }
    }
    if found.is_empty() {
        found.push("literal");
    }
    found.sort_unstable();
    found.dedup();
    found
}

fn grep_dialect(args: &[String]) -> &'static str {
    if has(args, 'F', "--fixed-strings") {
        "fixed"
    } else if has(args, 'E', "--extended-regexp") {
        "ere"
    } else {
        "bre"
    }
}

/// The first operand that is not a flag or a flag's value.
fn first_operand<'a>(args: &'a [String], value_flags: &[&str]) -> Option<&'a str> {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            continue;
        }
        return Some(arg);
    }
    None
}

/// The **classification** key: which general mechanism an invocation exercises.
///
/// This groups demand. It does **not** authorize proof transfer — see
/// [`transfer_key`]. Conflating the two is how three `cd` fixtures came to
/// stand for 7,362 observed `cd` invocations against arbitrary path operands.
///
/// Tool-specific by design. One universal signature would have to be the
/// coarsest tool's, and every finer tool would inherit proof it had not earned.
pub fn classification_key(
    name: &str,
    validated: &ValidatedInvocation,
    args: &[String],
    piped: bool,
) -> ProofKey {
    let base = vec![Observable::Stdout, Observable::Stderr, Observable::ExitCode];
    let writes = vec![
        Observable::Stdout,
        Observable::Stderr,
        Observable::ExitCode,
        Observable::FileTree,
    ];

    let (class, requires) = match (name, validated) {
        // ---- structured interpretations, read from the validator ------------
        ("sed", ValidatedInvocation::Sed(sed)) => {
            let program = match &sed.program {
                // The key is unchanged: it always named the FLAGS, never the
                // delimiter or the pattern, so `s|a|b|` and `s/a/b/` are the
                // same operation written two ways and share one proof.
                SedProgram::Substitute(command) => format!(
                    "substitute(global={},insensitive={})",
                    command.global, command.insensitive
                ),
                // A chain is not a substitution: each command sees what the
                // previous one produced, so the sequence is the operation. The
                // count is dropped and that transfer is licensed by
                // `sed-substitution-chain`.
                SedProgram::Substitutions(_) => "substitute-chain".to_string(),
                SedProgram::PrintLine(_) => "print-line".to_string(),
                // The endpoints are dropped from the key, so one proof would
                // otherwise cover every N and M in the corpus -- up to
                // 23,890..23,990. That transfer is licensed by
                // `sed-line-range`, a PROPERTY certificate over a generated
                // domain, not by these two words.
                SedProgram::LineRange { .. } => "line-range".to_string(),
                // S-MULTIRANGE. Both the endpoints AND the clause count are
                // dropped, so one proof would otherwise cover every
                // arrangement of clauses there is -- including the overlapping
                // and duplicate ones, whose output is not a union and is the
                // part an implementation gets wrong. That transfer is licensed
                // by `sed-line-selection`, a PROPERTY certificate over
                // generated clause lists, not by these two words.
                SedProgram::LineSelection(_) => "line-selection".to_string(),
                // S-RANGESEARCH. The regexes and the line numbers are dropped;
                // what stays is the SHAPE -- how many clauses, whether their
                // addresses are patterns, whether they open ranges, and which
                // action they run. A regex address is stateful, so a clause
                // that opens a range is a different operation from one that
                // does not, and that transfer is licensed by
                // `sed-regex-address`.
                SedProgram::AddressedClauses(ref clauses) => format!(
                    "addressed({} clause(s),ranged={},regex={},action={})",
                    clauses.len(),
                    clauses.iter().any(|c| c.end.is_some()),
                    clauses.iter().any(|c| matches!(c.start, SedAddress::Regex(_))
                        || matches!(c.end, Some(SedAddress::Regex(_)))),
                    if clauses.iter().any(|c| c.action == SedAction::Delete) { "delete" } else { "print" }
                ),
                SedProgram::DeleteLine(_) => "delete-line".to_string(),
                SedProgram::Missing => "missing-program".to_string(),
            };
            let place = match &sed.in_place {
                Some(Some(_)) => "in-place-backup",
                Some(None) => "in-place",
                None => "stream",
            };
            (
                format!("{program}/{place}/{}", io(piped)),
                if sed.in_place.is_some() { writes.clone() } else { base.clone() },
            )
        }
        ("sort", ValidatedInvocation::Sort(s)) => (
            format!(
                "comparator(numeric={},reverse={},unique={})/{}",
                s.numeric,
                s.reverse,
                s.unique,
                io(piped)
            ),
            base.clone(),
        ),
        ("cut", ValidatedInvocation::Cut(c)) => {
            let mode = if c.characters.is_some() { "chars" } else { "fields" };
            let ranges = c
                .fields
                .as_ref()
                .or(c.characters.as_ref())
                .map(|r| if r.len() > 1 { "multi-range" } else { "single-range" })
                .unwrap_or("no-range");
            (
                format!(
                    "{mode}/{ranges}/delim={}/only-delimited={}/{}",
                    if c.delimiter == "\t" { "default" } else { "custom" },
                    c.only_delimited,
                    io(piped)
                ),
                base.clone(),
            )
        }
        ("find", ValidatedInvocation::Find(f)) => {
            // Derived from the SAME tree execution consumes: operators seen,
            // predicate kinds selected, and whether a time predicate makes
            // metadata part of the claim.
            #[derive(Default)]
            struct Scan {
                and: bool,
                or: bool,
                not: bool,
                prune: bool,
                print: bool,
                time: bool,
                predicates: Vec<&'static str>,
            }
            fn scan(expr: &FindExpr, acc: &mut Scan) {
                match expr {
                    FindExpr::True => {}
                    FindExpr::And(l, r) => {
                        acc.and = true;
                        scan(l, acc);
                        scan(r, acc);
                    }
                    FindExpr::Or(l, r) => {
                        acc.or = true;
                        scan(l, acc);
                        scan(r, acc);
                    }
                    FindExpr::Not(i) => {
                        acc.not = true;
                        scan(i, acc);
                    }
                    FindExpr::Prune => acc.prune = true,
                    FindExpr::Print => acc.print = true,
                    FindExpr::Predicate(p) => {
                        let (name, is_time) = match p {
                            FindPredicate::Name { .. } => ("name", false),
                            FindPredicate::Path { .. } => ("path", false),
                            FindPredicate::Type(_) => ("type", false),
                            FindPredicate::Mtime(..) => ("mtime", true),
                            FindPredicate::Mmin(..) => ("mmin", true),
                            FindPredicate::Size(..) => ("size", false),
                            FindPredicate::NewerMt(_) => ("newermt", true),
                        };
                        if !acc.predicates.contains(&name) {
                            acc.predicates.push(name);
                        }
                        if is_time {
                            acc.time = true;
                        }
                    }
                }
            }
            let mut acc = Scan::default();
            scan(&f.expr, &mut acc);
            if f.default_print && !acc.print {
                // The implicit print is part of the interpretation.
                acc.print = true;
            }
            let mut ops: Vec<&str> = Vec::new();
            if acc.and {
                ops.push("and");
            }
            if acc.or {
                ops.push("or");
            }
            if acc.not {
                ops.push("not");
            }
            if acc.prune {
                ops.push("prune");
            }
            if acc.print {
                ops.push("print");
            }
            let predicates: String = if acc.predicates.is_empty() {
                "none".to_string()
            } else {
                acc.predicates.join("+")
            };
            let requires = if acc.time || acc.predicates.contains(&"size") {
                // Time and size select on metadata the fixture tree cannot pin
                // to a value the oracle compares; the claim extends there.
                let mut r = base.clone();
                r.push(Observable::FileMetadata);
                r
            } else {
                base.clone()
            };
            (
                format!(
                    "expr({})/predicates({predicates})/starts={}",
                    if ops.is_empty() { "true".to_string() } else { ops.join("+") },
                    if f.starts.len() > 1 { "multi" } else { "single" }
                ),
                requires,
            )
        }
        ("xargs", ValidatedInvocation::Xargs(x)) => {
            let child = x
                .command_argv
                .first()
                .map(|c| c.rsplit(['/', '\\']).next().unwrap_or(c).to_string())
                .unwrap_or_else(|| "echo".to_string());
            (
                format!(
                    "batch={}/replace={}/null={}/child={child}",
                    x.batch_size.map(|n| n.to_string()).unwrap_or_else(|| "none".into()),
                    x.replace_token.is_some(),
                    x.null_separated
                ),
                writes.clone(),
            )
        }
        ("timeout", ValidatedInvocation::Timeout(t)) => {
            let child = t
                .as_ref()
                .and_then(|t| t.child_argv.first())
                .map(|c| c.rsplit(['/', '\\']).next().unwrap_or(c).to_string())
                .unwrap_or_else(|| "missing".into());
            let mut requires = writes.clone();
            // The whole point of `timeout` is that the child is killed at a
            // deadline. Exit status 124 can be produced without any deadline
            // being honoured, so status alone cannot establish it.
            requires.push(Observable::ElapsedTime);
            (format!("deadline/child={child}"), requires)
        }
        ("tar", ValidatedInvocation::Tar(t)) => {
            let op = if t.create {
                "create"
            } else if t.extract {
                "extract"
            } else if t.list {
                "list"
            } else {
                "none"
            };
            (
                format!("{op}/gzip={}/members={}", t.gzip, !t.members.is_empty()),
                writes.clone(),
            )
        }
        ("printf", ValidatedInvocation::Printf(p)) => {
            // One format verb does not prove another. `%d` and `%s` are
            // different conversions with different failure modes.
            let mut verbs: Vec<String> = p.verbs.iter().map(|c| c.to_string()).collect();
            verbs.sort();
            verbs.dedup();
            (
                format!(
                    "verbs({})",
                    if verbs.is_empty() { "none".to_string() } else { verbs.join("") }
                ),
                base.clone(),
            )
        }
        ("awk", ValidatedInvocation::Awk(a)) => {
            // A line-range program has neither a guard nor a field, so it would
            // otherwise key identically to a bare `{print}` -- two different
            // programs sharing one proof. Read the validated shape instead.
            if let AwkProgram::LineRange { .. } = a.program {
                (
                    format!("line-range/separator={}/{}", a.separator.is_some(), io(piped)),
                    base.clone(),
                )
            } else if let AwkProgram::Rules(rules) = &a.program {
                // A stateful program's SHAPE is which phases it has, how many
                // record rules, and whether it assigns, computes or
                // concatenates. Names, numbers and regexes are dropped, and
                // that transfer is earned by `awk-stateful-rules`.
                (
                    format!(
                        "rules({})/separator={}/{}",
                        awk_rules_shape(rules),
                        a.separator.is_some(),
                        io(piped)
                    ),
                    base.clone(),
                )
            } else if let AwkProgram::Select { pattern, action } = &a.program {
                // Read the VALIDATED SHAPE, not the program text. The old key
                // counted `$` characters and looked for a leading `/`, which
                // made `/a$/{print $1}` a two-field program with no guard --
                // and it is the same text-scanning that made the executor
                // print the wrong field. One parse, one key.
                (
                    format!(
                        "select({}/{})/separator={}/{}",
                        awk_pattern_shape(pattern),
                        awk_action_shape(action),
                        a.separator.is_some(),
                        io(piped)
                    ),
                    base.clone(),
                )
            } else {
            let program = first_operand(args, &["-F", "-v", "-f"]).unwrap_or("");
            let guard = if program.trim_start().starts_with('/') { "regex-guard" } else { "no-guard" };
            let fields = program.matches('$').count();
            (
                format!(
                    "{guard}/print-fields={}/separator={}/{}",
                    if fields == 0 { "record" } else if fields == 1 { "one" } else { "many" },
                    a.separator.is_some(),
                    io(piped)
                ),
                base.clone(),
            )
            }
        }

        // ---- flag-guarded builtins ------------------------------------------
        ("grep", _) => {
            let dialect = grep_dialect(args);
            let pattern = first_operand(args, value_flags_for("grep")).unwrap_or("");
            let mut behaviour: Vec<&str> = Vec::new();
            for (ch, long, label) in [
                ('i', "--ignore-case", "ignore-case"),
                ('v', "--invert-match", "invert"),
                ('n', "--line-number", "line-number"),
                ('c', "--count", "count-only"),
                ('l', "--files-with-matches", "names-only"),
                ('r', "--recursive", "recursive"),
                ('w', "--word-regexp", "word"),
                ('x', "--line-regexp", "whole-line"),
            ] {
                if has(args, ch, long) {
                    behaviour.push(label);
                }
            }
            // G-CONTEXT. A context request changes the output SHAPE -- extra
            // lines, `--` separators, a `-` prefix where a match would carry
            // `:` -- so a context invocation must not share a proof key with a
            // plain one. The numeric value is dropped, exactly as `print-line`
            // drops its line number, and that transfer is earned by the
            // `grep-context-window` property certificate rather than by this
            // label.
            let ValidatedGrep { context_requested, .. } = match validated {
                ValidatedInvocation::Grep(g) => g.clone(),
                _ => ValidatedGrep {
                    before_context: 0,
                    after_context: 0,
                    context_requested: false,
                    include_patterns: Vec::new(),
                    exclude_patterns: Vec::new(),
                    only_matching: false,
                    binary_as_text: false,
                },
            };
            if context_requested {
                behaviour.push("context-window");
            }
            // G-FILTER. A path filter changes WHICH FILES are searched, so a
            // filtered search and an unfiltered one over the same tree are
            // different operations and may not share a proof key. The patterns
            // themselves are dropped, and that transfer is earned by the
            // `grep-path-filter` property certificate.
            if let ValidatedInvocation::Grep(g) = validated {
                if !g.include_patterns.is_empty() {
                    behaviour.push("include-filter");
                }
                if !g.exclude_patterns.is_empty() {
                    behaviour.push("exclude-filter");
                }
                // G-ONLYMATCH. The unit printed changes from a line to a match
                // span, so a `-o` invocation is a different operation from the
                // same search without it. The pattern is already in the key;
                // this records the rendering.
                if g.only_matching {
                    behaviour.push("only-matching");
                }
                // G-BINARY. `-a` decides whether NUL-bearing input is a set of
                // lines or a single `Binary file X matches`, so the same
                // search with and without it are different operations over the
                // same operands and must not share a proof key. Which of the
                // two answers is right depends on the FILE, not on the argv,
                // and that is exactly what a key may not silently generalize.
                if g.binary_as_text {
                    behaviour.push("binary-as-text");
                }
            }
            if behaviour.is_empty() {
                behaviour.push("plain");
            }
            (
                format!(
                    "{dialect}/constructs({})/{}/{}",
                    regex_constructs(pattern, dialect).join("+"),
                    behaviour.join("+"),
                    io(piped)
                ),
                base.clone(),
            )
        }
        ("head" | "tail", _) => {
            let unit = if has(args, 'c', "--bytes") { "bytes" } else { "lines" };
            let numeric_flag = |a: &String| {
                a.len() > 1
                    && a.is_char_boundary(1)
                    && a.starts_with('-')
                    && a[1..].chars().all(|c| c.is_ascii_digit())
            };
            let count = if args
                .iter()
                .any(|a| a == "-n" || a.starts_with("--lines") || numeric_flag(a))
            {
                "explicit"
            } else {
                "default"
            };
            (format!("{unit}/{count}/{}", io(piped)), base.clone())
        }
        ("wc", _) => {
            let mut counts: Vec<&str> = Vec::new();
            for (ch, long, label) in [
                ('l', "--lines", "lines"),
                ('w', "--words", "words"),
                ('c', "--bytes", "bytes"),
                ('m', "--chars", "chars"),
            ] {
                if has(args, ch, long) {
                    counts.push(label);
                }
            }
            if counts.is_empty() {
                counts.push("all");
            }
            (format!("counts({})/{}", counts.join("+"), io(piped)), base.clone())
        }
        ("tee", _) => (
            format!("append={}/{}", has(args, 'a', "--append"), io(piped)),
            writes.clone(),
        ),
        ("rm" | "cp" | "mv" | "mkdir", _) => (
            format!("flags({})", flag_set(args).join("")),
            writes.clone(),
        ),
        ("touch", _) => (
            "create-or-stamp".to_string(),
            // `touch` on an existing path changes only its timestamp, which the
            // tree comparison cannot see.
            {
                let mut r = writes.clone();
                r.push(Observable::FileMetadata);
                r
            },
        ),
        ("sleep", _) => (
            "duration".to_string(),
            // Everything the oracle compares is identical for `sleep 2` and
            // `sleep 0`.
            vec![Observable::ExitCode, Observable::ElapsedTime],
        ),
        ("date", _) => (
            "format".to_string(),
            vec![Observable::Stdout, Observable::WallClock],
        ),
        ("stat" | "ls", _) => {
            let long = has(args, 'l', "--long");
            let mut requires = base.clone();
            if long || name == "stat" {
                // Long listings print size, mode and mtime.
                requires.push(Observable::FileMetadata);
            }
            (format!("flags({})/{}", flag_set(args).join(""), io(piped)), requires)
        }

        // ---- everything else -------------------------------------------------
        _ => (
            format!("flags({})/{}", flag_set(args).join(""), io(piped)),
            base.clone(),
        ),
    };

    ProofKey { tool: name.to_string(), class, requires }
}


// ---------------------------------------------------------------------------
// Proof transfer
// ---------------------------------------------------------------------------

/// How far a piece of differential evidence is allowed to propagate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofScope {
    /// One fixture, one form. The default, and the only scope available
    /// without a generalization certificate.
    Exact,
    /// A parameterized differential established invariance across a declared
    /// parameter over a sampled domain.
    Property,
    /// A differential covered a finite domain completely.
    Exhaustive,
    /// A differential matrix established the declared parameter-invariant
    /// contract across the cross-product of its axes.
    Matrix,
}

impl ProofScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Property => "property",
            Self::Exhaustive => "exhaustive",
            Self::Matrix => "matrix",
        }
    }
}

/// The shape of a path operand, which is a semantic parameter even though the
/// characters of a filename are not.
///
/// `cd ..` and `cd sub` reach different resolution paths and different failure
/// modes; `cat a.txt` and `cat b.txt` do not. So operand identity is normalized
/// away and operand *form* is retained.
fn path_form(operand: &str) -> &'static str {
    if operand == "-" {
        return "dash";
    }
    if operand == "." {
        return "dot";
    }
    if operand == ".." {
        return "dotdot";
    }
    if operand.contains(char::is_whitespace) {
        return "spaced";
    }
    if operand.contains('*') || operand.contains('?') || operand.contains('[') {
        return "glob";
    }
    let absolute = operand.starts_with('/')
        || operand.starts_with('\\')
        || operand.as_bytes().get(1).is_some_and(|b| *b == b':');
    if absolute {
        return "absolute";
    }
    if operand.starts_with("..") {
        return "up-relative";
    }
    if operand.contains('/') || operand.contains('\\') {
        return "nested-relative";
    }
    "relative"
}

fn operand_forms(args: &[String], value_flags: &[&str]) -> String {
    let mut skip = false;
    let mut forms: Vec<&'static str> = Vec::new();
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            skip = true;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            continue;
        }
        forms.push(path_form(arg));
    }
    if forms.is_empty() {
        "none".to_string()
    } else {
        forms.join("+")
    }
}

/// Which flags consume the next argument, **per tool**.
///
/// A global list is wrong in both directions and silently so. `-v` takes a
/// value for `awk` and none for `grep`, so a shared list made `grep -v foo`
/// read as having no pattern at all — collapsing 217 distinct observed patterns
/// into one proof key and handing them a single fixture's evidence. `-n` and
/// `-c` have the same split between `head` and `grep`.
fn value_flags_for(tool: &str) -> &'static [&'static str] {
    match tool {
        "grep" => &["-m", "-A", "-B", "-C", "-e", "-f", "--include", "--exclude-dir", "--exclude"],
        "head" | "tail" => &["-n", "-c", "--lines", "--bytes"],
        "awk" => &["-F", "-v", "-f"],
        "sed" => &["-e", "-f", "--expression"],
        "sort" => &["-t", "-k", "-o", "-S"],
        "cut" => &["-d", "-f", "-c", "-b"],
        "xargs" => &["-n", "-I", "-P", "-d", "-s"],
        "tar" => &["-f", "-C"],
        "find" => &[
            "-name", "-iname", "-path", "-ipath", "-type", "-maxdepth", "-mtime", "-mmin",
            "-size", "-newermt",
        ],
        "timeout" => &["-s", "--signal"],
        _ => &[],
    }
}

/// The **proof transfer** key: exactly how far one fixture's evidence reaches.
///
/// Default is the exact normalized form. Every parameter that can alter
/// semantics stays concrete — the count in `head -20`, the pattern in `grep`,
/// the program in `sed`, the format in `printf`, the predicate values in
/// `find`, the batch size in `xargs`. Only operand *identity* is normalized, to
/// its path form, because the letters of a filename cannot change meaning while
/// its shape can.
///
/// A broader class may be proven only by a [`Certificate`].
pub fn transfer_key(
    name: &str,
    validated: &ValidatedInvocation,
    args: &[String],
    piped: bool,
) -> String {
    let concrete = match (name, validated) {
        ("sed", ValidatedInvocation::Sed(sed)) => {
            format!("program={:?}", first_operand(&sed.normalized, &[]).unwrap_or(""))
        }
        ("awk", _) => format!(
            "program={:?}",
            first_operand(args, &["-F", "-v", "-f"]).unwrap_or("")
        ),
        ("grep", _) => format!(
            "pattern={:?}",
            first_operand(args, value_flags_for("grep")).unwrap_or("")
        ),
        ("printf", _) => format!(
            "format={:?}/argc={}",
            args.first().map(String::as_str).unwrap_or(""),
            args.len().saturating_sub(1)
        ),
        ("find", ValidatedInvocation::Find(f)) => format!(
            "expr={:?}/depth={:?}/default-print={}/composed={}",
            f.expr,
            f.max_depth,
            f.default_print,
            f.composed
        ),
        ("xargs", ValidatedInvocation::Xargs(x)) => format!(
            "batch={:?}/replace={:?}/null={}/norun={}/child={:?}",
            x.batch_size,
            x.replace_token,
            x.null_separated,
            x.no_run_if_empty,
            x.command_argv.first().map(String::as_str).unwrap_or("echo")
        ),
        ("cut", ValidatedInvocation::Cut(c)) => format!(
            "fields={:?}/chars={:?}/delim={:?}/only={}",
            c.fields, c.characters, c.delimiter, c.only_delimited
        ),
        ("tar", ValidatedInvocation::Tar(t)) => format!(
            "create={}/extract={}/list={}/gzip={}/members={}",
            t.create,
            t.extract,
            t.list,
            t.gzip,
            t.members.len()
        ),
        ("sort", ValidatedInvocation::Sort(s)) => format!(
            "numeric={}/reverse={}/unique={}",
            s.numeric, s.reverse, s.unique
        ),
        // Everything else: the flag set is the whole interpretation. The
        // concrete flag text is kept because its value is a parameter —
        // `head -20` is not `head -5`.
        _ => "flag-set".to_string(),
    };
    let mut raw: Vec<&str> = args
        .iter()
        .filter(|a| a.starts_with('-') && a.len() > 1)
        .map(String::as_str)
        .collect();
    raw.sort_unstable();
    format!(
        "{name}::{concrete}/flags=[{}]/operands={}/{}",
        raw.join(","),
        operand_forms(args, value_flags_for(name)),
        io(piped)
    )
}

// ---------------------------------------------------------------------------
// Dynamic state
// ---------------------------------------------------------------------------

/// How a piece of evidence stands with respect to one runtime-state axis.
#[derive(Debug, Clone, Copy)]
pub enum StateCoverage {
    /// The matrix varies this axis and passes on every value it takes.
    ///
    /// `witnesses` are substrings that must each appear in at least one case,
    /// so "generalized" is checked against the cases rather than asserted. A
    /// single-valued axis cannot be declared generalized.
    Generalized { witnesses: &'static [&'static str] },
    /// The evidence fixed this axis to one value. Transfer requires that value
    /// to hold at run time — which the corpus, being command text, cannot show.
    Precondition { requires: &'static str },
}

/// A property of runtime input or pre-state that a proof depends on.
#[derive(Debug, Clone, Copy)]
pub struct StateAxis {
    pub name: &'static str,
    pub coverage: StateCoverage,
}

/// The runtime-state axes a tool's semantics actually depend on.
///
/// **Derived from demonstrated divergences and from what the tool reads**, not
/// from a universal list. A failed differential reveals an axis whether or not
/// any certificate declared it: `cd nope` diverging proves target existence is
/// an axis of `cd` semantics, and no axis list written before that divergence
/// gets to exclude it.
pub fn tool_state_axes(tool: &str) -> &'static [&'static str] {
    match tool {
        // Reads nothing but its own argv. Nothing at run time can change the
        // answer, so proof about the form is proof about every execution.
        "echo" | "printf" | "true" | "false" | ":" | "exit" | "seq" | "basename"
        | "dirname" => &[],
        // Resolves a path and changes the cwd. FLINT-CD-002.
        "cd" => &["target-state"],
        // Read a stream, and their output depends on its bytes. FLINT-TAIL-002
        // (trailing newline) and FLINT-SORT-002 (numeric-ness) are both here.
        "cat" | "head" | "tail" | "wc" | "sort" | "uniq" | "grep" | "sed" | "awk"
        | "cut" | "tr" | "comm" | "paste" | "nl" | "rev" | "diff" | "tee" | "xargs" => {
            // `operand-type` is here because every one of these diverges on a
            // directory operand (FLINT-DIRREAD-001, FLINT-GREP-002), not
            // because a list said file readers ought to have it.
            &["input-shape", "operand-state", "operand-type"]
        }
        // Touch the filesystem without reading a stream.
        _ => &["operand-state"],
    }
}

/// How far a TRUE-NATIVE award is grounded with respect to runtime state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateScope {
    /// The tool reads no runtime state; the static form settles it.
    Independent,
    /// A differential proved correct behaviour across every state axis.
    Generalized,
    /// The corpus itself established the required precondition.
    Observed,
    /// Required state was never established. **Never TRUE NATIVE.**
    Unknown,
}

impl StateScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Independent => "state-independent",
            Self::Generalized => "state-generalized",
            Self::Observed => "state-observed",
            Self::Unknown => "state-unknown",
        }
    }
}

/// Whether the corpus can establish a precondition about run-time state.
///
/// It cannot, and saying so plainly matters more than the mechanism: the corpus
/// is **sanitized command text**. It records what was typed, never whether a
/// directory existed, whether a file ended in a newline, or what bytes came
/// down a pipe. So `StateScope::Observed` is unreachable from this corpus and
/// its bucket is structurally zero — not zero by coincidence.
///
/// A corpus carrying pre-state snapshots could return true here, and the rest
/// of the machinery would award on it without further change.
pub fn corpus_can_establish(_axis: &str) -> bool {
    false
}

/// The state scope of an award, given the evidence backing it.
///
/// `certificate` is the certificate awarding transfer, if any. Exact-form
/// evidence from a single fixture generalizes nothing: one fixture ran with one
/// filesystem state, so for a state-dependent tool it settles that state only.
pub fn state_scope(tool: &str, certificate: Option<&Certificate>) -> StateScope {
    let axes = tool_state_axes(tool);
    if axes.is_empty() {
        return StateScope::Independent;
    }
    let Some(certificate) = certificate else {
        // A fixture is a one-case certificate that declares no axes. It cannot
        // prove behaviour across state it never varied.
        return StateScope::Unknown;
    };
    for axis in axes {
        match certificate.state_axes.iter().find(|a| a.name == *axis) {
            Some(StateAxis { coverage: StateCoverage::Generalized { .. }, .. }) => {}
            Some(StateAxis { coverage: StateCoverage::Precondition { requires }, .. }) => {
                if !corpus_can_establish(requires) {
                    return StateScope::Unknown;
                }
            }
            // An axis the tool has and the certificate never mentions is the
            // `cd nope` hole: silence is not coverage.
            None => return StateScope::Unknown,
        }
    }
    StateScope::Generalized
}

// ---------------------------------------------------------------------------
// Generalization certificates
// ---------------------------------------------------------------------------

/// What kind of differential backs a certificate.
///
/// The distinction is load-bearing, and "property" is the one that gets abused:
/// a fixed hand-picked list is a **matrix**, however many entries it has, and
/// calling it a property claims generality the cases never establish.
pub enum Evidence {
    /// A declared cross-product of axes, enumerated by hand.
    Matrix { cases: fn() -> Vec<String> },
    /// A finite domain covered completely.
    Exhaustive { cases: fn() -> Vec<String> },
    /// A **generated** domain with a declared invariant, sampled
    /// deterministically and including the domain's boundary values.
    ///
    /// `partitions` is the part that makes this more than hygiene. Case count
    /// and uniqueness say the generator ran; only a declared partition list,
    /// asserted against the cases, says the generator covered the domain it
    /// claims. A partition may also assert ABSENCE, which is how a domain
    /// states what it deliberately does not generalize over.
    Property {
        domain: &'static str,
        invariant: &'static str,
        partitions: &'static [Partition],
        generate: fn() -> Vec<String>,
    },
}

/// Whether a declared partition must appear in the generated cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// The generator must produce at least one case in this partition.
    AtLeastOne,
    /// The generator must produce NONE — the domain excludes it, and the
    /// certificate does not generalize over it.
    None,
}

/// A semantic partition of a property certificate's domain.
pub struct Partition {
    pub name: &'static str,
    pub expect: Expect,
    pub hit: fn(&str) -> bool,
}

impl Evidence {
    pub fn cases(&self) -> Vec<String> {
        match self {
            Self::Matrix { cases } | Self::Exhaustive { cases } => cases(),
            Self::Property { generate, .. } => generate(),
        }
    }

    pub fn scope(&self) -> ProofScope {
        match self {
            Self::Matrix { .. } => ProofScope::Matrix,
            Self::Exhaustive { .. } => ProofScope::Exhaustive,
            Self::Property { .. } => ProofScope::Property,
        }
    }
}

/// A licence to transfer proof across a declared parameter.
///
/// Earned by differential evidence, never by source inspection. Its cases run
/// against the reference shell by
/// `generalization_certificates_are_earned_by_differential`; a single
/// divergence fails the test, so a certificate cannot outlive its evidence.
pub struct Certificate {
    pub id: &'static str,
    pub parameters: &'static str,
    pub evidence: Evidence,
    /// Runtime-state axes this evidence covers or requires. An axis the tool
    /// has and this list omits makes the certificate unawardable — silence is
    /// not coverage.
    pub state_axes: &'static [StateAxis],
    pub applies: fn(&str, &ValidatedInvocation, &[String], bool) -> bool,
}

impl Certificate {
    pub fn scope(&self) -> ProofScope {
        self.evidence.scope()
    }
}

// --- deterministic generation ----------------------------------------------

/// A tiny LCG. Generation must be reproducible: a property certificate that
/// samples differently on every run is not evidence anyone can re-check.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next() as usize) % items.len()]
    }

    fn range(&mut self, low: usize, high: usize) -> usize {
        low + (self.next() as usize) % (high - low + 1)
    }
}

/// Characters safe inside single quotes and inert to both shells.
const SAFE: &[&str] = &[
    "a", "b", "c", "z", "A", "Q", "0", "7", "9", "-", "_", ".", ",", ":", ";", "+", "=", "/", "@",
    "#", "!", "~", "^", "&", "(", ")", "{", "}", "<", ">", "|", " ",
];

fn word(rng: &mut Rng, min: usize, max: usize) -> String {
    let len = rng.range(min, max);
    let text: String = (0..len).map(|_| *rng.pick(SAFE)).collect();
    // A word beginning with `-` is a flag, not a literal argument. Generating
    // one would put cases in the domain that the certificate does not claim.
    if text.starts_with('-') {
        format!("a{text}")
    } else {
        text
    }
}

fn echo_property() -> Vec<String> {
    // Boundary values first: the empty argument list, an empty string, an
    // argument that is only whitespace, a long argument, and multi-byte text.
    let mut out: Vec<String> = vec![
        "echo".to_string(),
        "echo ''".to_string(),
        "echo '   '".to_string(),
        "echo '' ''".to_string(),
        "echo 'a' '' 'b'".to_string(),
        format!("echo '{}'", "x".repeat(1000)),
        "echo 'naïve café ünïcødé'".to_string(),
        "echo 'a  b   c'".to_string(),
        "echo 'a-n'".to_string(),
        "echo 'x' 'y-z'".to_string(),
    ];
    // Then the generated domain: argument vectors of varying arity, each
    // argument a random string over the safe alphabet.
    let mut rng = Rng(0x5eed_1234);
    for _ in 0..50 {
        let arity = rng.range(1, 6);
        let args: Vec<String> = (0..arity).map(|_| format!("'{}'", word(&mut rng, 1, 14))).collect();
        out.push(format!("echo {}", args.join(" ")));
    }
    out
}

fn cat_property() -> Vec<String> {
    // Boundary values: empty file, no trailing newline, a lone newline, blank
    // lines, CR bytes, a long line, a path that does not exist, and a
    // directory operand.
    let mut out: Vec<String> = vec![
        "printf '' > f && cat f".to_string(),
        "printf 'no trailing newline' > f && cat f".to_string(),
        "printf '\\n' > f && cat f".to_string(),
        "printf 'a\\n\\n\\nb\\n' > f && cat f".to_string(),
        "printf 'a\\r\\nb\\r\\n' > f && cat f".to_string(),
        format!("printf '{}\\n' > f && cat f", "y".repeat(2000)),
        "cat missing.txt".to_string(),
        "printf 'a\\n' > f && printf 'b\\n' > g && cat f g".to_string(),
        "mkdir -p sub && printf 'x\\n' > sub/f && cat sub/f".to_string(),
        // Back in the domain now that FLINT-DIRREAD-001 is fixed. It was
        // removed while the defect stood, because a certificate may not ship a
        // case it knows diverges.
        "mkdir -p d && cat d".to_string(),
    ];
    let mut rng = Rng(0xc0ff_ee01);
    for _ in 0..30 {
        let lines = rng.range(1, 6);
        let body: Vec<String> = (0..lines).map(|_| word(&mut rng, 0, 18)).collect();
        // Half the generated files end without a newline: the shape that
        // FLINT-TAIL-002 turns on, so the domain must contain it.
        let terminator = if rng.range(0, 1) == 1 { "\\n" } else { "" };
        out.push(format!("printf '{}{terminator}' > f && cat f", body.join("\\n")));
    }
    out
}

fn cd_cases() -> Vec<String> {
    // The cwd is observed through WHERE A FILE LANDS, not through `pwd`: the
    // two shells run in different temp directories, so `pwd` output can never
    // agree, and on Windows Flint emits an extended-length path where Git bash
    // emits a POSIX one. Both are true of `pwd`; neither is the parameter here.
    //
    // The failing cases suppress cd's diagnostic. That is not a weakened
    // comparison: `cd` is a SHELL BUILTIN, so the reference prefixes its
    // message with the shell's own path and line number
    // (`/usr/bin/bash: line 1: cd: nope: …`), which is exactly the
    // environment-specific dimension a differential must not pin. Everything
    // that is not the prefix is still compared -- stdout, exit status, and the
    // resulting file tree -- and the diagnostic's own stable tail is pinned
    // separately, byte for byte, in `a_denied_cd_aborts_while_a_missing_one_is
    // _a_command_failure`.
    //
    // Each failing case also contains a SUCCEEDING `cd`, so the certificate's
    // predicate still reaches every case, and so the assertion is the sharper
    // one: the failed transition did not disturb the successful one.
    let setup = "mkdir -p sub/deep && mkdir -p 'two words' && printf x > afile && ";
    [
        // target exists and is a directory
        "cd . && touch marker",
        "cd sub && touch marker",
        "cd sub/deep && touch marker",
        "cd sub && cd .. && touch marker",
        "cd 'two words' && touch marker",
        "cd sub && cd ../sub/deep && touch marker",
        "cd sub/ && touch marker",
        // target does not exist
        "cd sub && cd missing 2>/dev/null; touch marker",
        "cd sub && cd missing/ 2>/dev/null; touch marker",
        "cd sub && cd deep/missing 2>/dev/null; touch marker",
        // target exists and is not a directory
        "cd sub && cd ../afile 2>/dev/null; touch marker",
        // a component of the path is not a directory
        "cd sub && cd ../afile/deeper 2>/dev/null; touch marker",
        // the failure is not a one-way door: the shell can still move
        "cd sub && cd missing 2>/dev/null; cd deep && touch marker",
        // an empty operand is refused rather than read as the current directory
        "cd sub && cd '' 2>/dev/null; touch marker",
    ]
    .iter()
    .map(|c| format!("{setup}{c}"))
    .collect()
}

fn wc_cases() -> Vec<String> {
    let mut out = Vec::new();
    // Both state axes are varied: input shape (trailing newline, empty) and
    // operand state (present, missing). Without those the certificate could
    // only ever carry a precondition the corpus cannot establish.
    for setup in [
        "printf 'alpha beta\\ngamma\\n' > f && ",
        "printf 'alpha beta\\ngamma' > f && ",
        "printf '' > f && ",
    ] {
        for flags in ["", "-l", "-w", "-c"] {
            out.push(format!("{setup}wc {flags} f"));
            out.push(format!("{setup}cat f | wc {flags}"));
        }
    }
    for flags in ["", "-l", "-w", "-c"] {
        out.push(format!("wc {flags} missing.txt"));
        out.push(format!("mkdir -p d && wc {flags} d"));
    }
    out
}

fn sort_cases() -> Vec<String> {
    let mut out = Vec::new();
    for setup in [
        "printf 'b\\na\\nc\\na\\n' > f && ",
        "printf '10\\n9\\n100\\n9\\n' > f && ",
        "printf 'b\\na\\nc' > f && ",
        "printf '' > f && ",
    ] {
        for flags in ["", "-r", "-u", "-ru"] {
            out.push(format!("{setup}sort {flags} f"));
            out.push(format!("{setup}cat f | sort {flags}"));
        }
    }
    for flags in ["", "-r", "-u"] {
        out.push(format!("sort {flags} missing.txt"));
        out.push(format!("mkdir -p d && sort {flags} d"));
    }
    out
}

// --- predicates -------------------------------------------------------------

/// Operands, not counting a value consumed by a preceding flag.
fn operand_count(args: &[String], value_flags: &[&str]) -> usize {
    let mut skip = false;
    let mut count = 0;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            skip = true;
            continue;
        }
        if !arg.starts_with('-') || arg.len() == 1 {
            count += 1;
        }
    }
    count
}

fn single_operand(args: &[String]) -> Option<&str> {
    let operands: Vec<&String> = args
        .iter()
        .filter(|a| !a.starts_with('-') || a.len() == 1)
        .collect();
    if operands.len() == 1 {
        Some(operands[0].as_str())
    } else {
        None
    }
}

/// `echo` with literal arguments only.
///
/// Excludes anything the shell acts on before `echo` sees it. Expansion and
/// globbing are the shell's behaviour, not `echo`'s, and `$?` in particular is
/// a known defect — a certificate that swept it up would launder it.
fn echo_literal(name: &str, _v: &ValidatedInvocation, args: &[String], _p: bool) -> bool {
    name == "echo"
        && !args.iter().any(|a| {
            a.contains('$')
                || a.contains('*')
                || a.contains('?')
                || a.contains('[')
                || a.contains('`')
        })
        && !args.iter().any(|a| a.starts_with('-') && a.len() > 1)
}

/// What KIND of pattern this is, with the literals dropped.
///
/// The regex itself and the numbers in a comparison are dropped, exactly as
/// `line-range` drops its endpoints, and that transfer is earned by the
/// `awk-record-selection` property certificate rather than by these words.
fn awk_pattern_shape(pattern: &AwkPattern) -> String {
    match pattern {
        AwkPattern::Always => "always".to_string(),
        AwkPattern::Match { negated: false, .. } => "match".to_string(),
        AwkPattern::Match { negated: true, .. } => "not-match".to_string(),
        AwkPattern::Compare { left, right, .. } => {
            format!("compare({}-{})", awk_value_shape(left), awk_value_shape(right))
        }
        AwkPattern::And(left, right) => {
            format!("and({},{})", awk_pattern_shape(left), awk_pattern_shape(right))
        }
        AwkPattern::Or(left, right) => {
            format!("or({},{})", awk_pattern_shape(left), awk_pattern_shape(right))
        }
    }
}

/// Which SORT of thing a value is. The index of a field and the text of a
/// string are dropped; whether it is a field at all is not, because that is
/// what decides numeric versus string comparison.
fn awk_value_shape(value: &AwkValue) -> &'static str {
    match value {
        AwkValue::Field(0) => "record",
        AwkValue::Field(_) => "field",
        AwkValue::LastField => "last-field",
        AwkValue::RecordNumber => "nr",
        AwkValue::FileRecordNumber => "fnr",
        AwkValue::FieldCount => "nf",
        AwkValue::RecordLength => "length",
        AwkValue::FileName => "filename",
        AwkValue::Number(_) => "number",
        AwkValue::Text(_) => "string",
    }
}

/// The SHAPE of a print action: how many comma groups, and whether any of them
/// concatenates. Both change the output layout, so neither may be dropped.
fn awk_action_shape(action: &AwkAction) -> String {
    match action {
        AwkAction::PrintRecord => "print-record".to_string(),
        AwkAction::Print(groups) => format!(
            "print({} group(s),concat={})",
            groups.len(),
            groups.iter().any(|g| g.len() > 1)
        ),
    }
}

/// The shape of a rule list: its phases, and what its actions DO.
fn awk_rules_shape(rules: &[AwkRule]) -> String {
    let begin = rules.iter().filter(|r| matches!(r.pattern, AwkRulePattern::Begin)).count();
    let end = rules.iter().filter(|r| matches!(r.pattern, AwkRulePattern::End)).count();
    let record = rules.len() - begin - end;
    let mut assigns = false;
    let mut arithmetic = false;
    let mut concat = false;
    for rule in rules {
        for statement in &rule.statements {
            match statement {
                AwkStatement::Assign { value, .. } => {
                    assigns = true;
                    awk_expr_shape(value, &mut arithmetic, &mut concat);
                }
                AwkStatement::Print(groups) => {
                    for group in groups {
                        awk_expr_shape(group, &mut arithmetic, &mut concat);
                    }
                }
                AwkStatement::PrintRecord => {}
            }
        }
    }
    format!(
        "record={record},begin={begin},end={end},assign={assigns},arith={arithmetic},concat={concat}"
    )
}

fn awk_expr_shape(expr: &AwkExpr, arithmetic: &mut bool, concat: &mut bool) {
    match expr {
        AwkExpr::Binary { left, right, .. } => {
            *arithmetic = true;
            awk_expr_shape(left, arithmetic, concat);
            awk_expr_shape(right, arithmetic, concat);
        }
        AwkExpr::Negate(inner) => {
            *arithmetic = true;
            awk_expr_shape(inner, arithmetic, concat);
        }
        AwkExpr::Concat(parts) => {
            *concat = true;
            for part in parts {
                awk_expr_shape(part, arithmetic, concat);
            }
        }
        AwkExpr::Value(_) | AwkExpr::Variable(_) => {}
    }
}

/// An `awk` program that carries state across records.
fn awk_rules_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "awk"
        && matches!(validated, ValidatedInvocation::Awk(a)
            if matches!(a.program, AwkProgram::Rules(_)))
}

/// An `awk` program that selects records without carrying state across them.
fn awk_select_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "awk"
        && matches!(validated, ValidatedInvocation::Awk(a)
            if matches!(a.program, AwkProgram::Select { .. }))
}

/// A `wc` invocation naming more than one operand.
fn wc_multi_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "wc" && matches!(validated, ValidatedInvocation::Wc(w) if w.files.len() > 1)
}

/// Whether the parsed find expression selects on modification time or size.
fn find_has_time_predicate(expr: &FindExpr) -> bool {
    match expr {
        FindExpr::True | FindExpr::Prune | FindExpr::Print => false,
        FindExpr::Predicate(p) => matches!(
            p,
            FindPredicate::Mtime(..) | FindPredicate::Mmin(..) | FindPredicate::NewerMt(_)
        ),
        FindExpr::And(l, r) | FindExpr::Or(l, r) => {
            find_has_time_predicate(l) || find_has_time_predicate(r)
        }
        FindExpr::Not(inner) => find_has_time_predicate(inner),
    }
}

/// A `find` expression that composes tests -- alternation, negation, explicit
/// AND, groups -- or prunes traversal, without time predicates (those belong
/// to the time-window certificate).
fn find_expression_applies(
    name: &str,
    validated: &ValidatedInvocation,
    _a: &[String],
    _p: bool,
) -> bool {
    name == "find"
        && matches!(validated, ValidatedInvocation::Find(f)
            if f.composed && !find_has_time_predicate(&f.expr))
}

/// A `find` expression that selects on a time window.
fn find_time_window_applies(
    name: &str,
    validated: &ValidatedInvocation,
    _a: &[String],
    _p: bool,
) -> bool {
    name == "find"
        && matches!(validated, ValidatedInvocation::Find(f)
            if find_has_time_predicate(&f.expr))
}

/// A `sed` program whose addresses are not all line numbers.
fn sed_address_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "sed"
        && matches!(validated, ValidatedInvocation::Sed(s)
            if matches!(s.program, SedProgram::AddressedClauses(_)))
}

/// A `sed` program that selects lines with more than one clause.
fn sed_selection_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "sed"
        && matches!(validated, ValidatedInvocation::Sed(s)
            if matches!(s.program, SedProgram::LineSelection(_)))
}

/// A `sed` program that chains more than one `s` command.
///
/// Deliberately NOT extended to a single `s` command. This certificate's
/// evidence is about delimiters and sequencing; granting it to every lone
/// substitution in the corpus would generalize across PATTERNS, which the
/// domain samples rather than covers.
fn sed_chain_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "sed"
        && matches!(validated, ValidatedInvocation::Sed(s)
            if matches!(s.program, SedProgram::Substitutions(_)))
}

/// A `grep` invocation that asked for binary input to be read as text.
fn grep_binary_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "grep" && matches!(validated, ValidatedInvocation::Grep(g) if g.binary_as_text)
}

/// A `grep` invocation that asked for only-matching output.
fn grep_only_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "grep" && matches!(validated, ValidatedInvocation::Grep(g) if g.only_matching)
}

/// A `grep` invocation that applied a path filter, read from the validator.
fn grep_filter_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "grep"
        && matches!(validated, ValidatedInvocation::Grep(g)
            if !g.include_patterns.is_empty() || !g.exclude_patterns.is_empty())
}

/// A `grep` invocation that asked for context, read from the validator.
fn grep_context_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "grep"
        && matches!(validated, ValidatedInvocation::Grep(g) if g.context_requested)
}

/// An `awk` invocation whose program is a line range, read from the validator.
fn awk_line_range_applies(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "awk"
        && matches!(
            validated,
            ValidatedInvocation::Awk(awk)
                if matches!(awk.program, AwkProgram::LineRange { .. })
        )
}

/// A `sed` invocation whose program is a line range, read from the validator
/// rather than re-parsed.
fn sed_line_range(name: &str, validated: &ValidatedInvocation, _a: &[String], _p: bool) -> bool {
    name == "sed"
        && matches!(
            validated,
            ValidatedInvocation::Sed(sed)
                if matches!(sed.program, SedProgram::LineRange { .. })
        )
}

fn cd_single_path(name: &str, _v: &ValidatedInvocation, args: &[String], _p: bool) -> bool {
    name == "cd" && single_operand(args).is_some_and(|o| path_form(o) != "glob")
}

fn cat_files(name: &str, _v: &ValidatedInvocation, args: &[String], _p: bool) -> bool {
    name == "cat" && !args.iter().any(|a| a.starts_with('-') && a.len() > 1)
}

/// `wc` asking for at most ONE count.
///
/// The matrix that earned this certificate also refuted the multi-flag case:
/// `wc -lw f` prints bytes as well, which no fixture had ever asked. That is
/// FLINT-WC-002, and the certificate is narrowed to the region its evidence
/// supports rather than dropped or quietly widened.
fn wc_counts(name: &str, _v: &ValidatedInvocation, args: &[String], _p: bool) -> bool {
    if name != "wc" || operand_count(args, &[]) > 1 {
        return false;
    }
    let flags: Vec<char> = args
        .iter()
        .filter(|a| a.starts_with('-') && a.len() > 1)
        .flat_map(|a| a.chars().skip(1))
        .collect();
    !args.iter().any(|a| a.starts_with("--"))
        && flags.iter().all(|c| "lwc".contains(*c))
        && flags.len() <= 1
}

/// `sort` without numeric comparison.
///
/// `-n` is excluded because the matrix refuted it: on non-numeric input Flint
/// returns the lines unchanged where GNU sorts them (FLINT-SORT-002).
fn sort_comparators(name: &str, v: &ValidatedInvocation, args: &[String], _p: bool) -> bool {
    name == "sort"
        && matches!(v, ValidatedInvocation::Sort(s) if !s.numeric)
        && operand_count(args, &[]) <= 1
}


/// What `echo`'s generated domain must contain, and what it must not.
///
/// The absent partitions are the point: this certificate proves `echo` given an
/// argv, so anything the SHELL would still act on is excluded by declaration
/// rather than by luck. A leading-dash argument is excluded too, because bash's
/// `echo` reads it as a flag and that is a different behaviour than printing it.
const ECHO_PARTITIONS: &[Partition] = &[
    Partition { name: "no arguments", expect: Expect::AtLeastOne, hit: |c| c.trim() == "echo" },
    Partition { name: "single argument", expect: Expect::AtLeastOne, hit: |c| echo_arity(c) == 1 },
    Partition { name: "multiple arguments", expect: Expect::AtLeastOne, hit: |c| echo_arity(c) > 2 },
    Partition { name: "empty argument", expect: Expect::AtLeastOne, hit: |c| c.contains("''") },
    Partition {
        name: "internal whitespace",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("  ") && c.contains('\''),
    },
    Partition {
        name: "long argument (>=1000 chars)",
        expect: Expect::AtLeastOne,
        hit: |c| c.len() >= 1000,
    },
    Partition {
        name: "multi-byte text",
        expect: Expect::AtLeastOne,
        hit: |c| !c.is_ascii(),
    },
    Partition {
        name: "punctuation and shell-inert symbols",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains('!') || c.contains('@') || c.contains('^'),
    },
    // --- deliberately NOT generalized over ---
    Partition {
        name: "leading-dash argument (out of scope: bash reads it as a flag)",
        expect: Expect::None,
        hit: |c| c.split_whitespace().skip(1).any(|w| w.trim_matches('\'').starts_with('-')),
    },
    Partition {
        name: "shell-active characters (out of scope: proves echo, not expansion)",
        expect: Expect::None,
        hit: |c| {
            let args = c.strip_prefix("echo").unwrap_or(c);
            args.contains('$') || args.contains('*') || args.contains('`') || args.contains('?')
        },
    },
    Partition {
        name: "backslash escapes (out of scope: XSI vs bash echo differ)",
        expect: Expect::None,
        hit: |c| c.contains('\\'),
    },
];

/// What `cat`'s generated content domain must contain.
/// `awk` line-range programs over a generated domain.
///
/// Separate evidence from `sed-line-range` on purpose: the two runtimes agree
/// on WHICH lines are selected and disagree on how the last one is terminated,
/// so one certificate covering both would be claiming an invariant neither
/// tool has.
fn awk_range_property() -> Vec<String> {
    let five = "l1\\nl2\\nl3\\nl4\\nl5\\n";
    let mut out: Vec<String> = vec![
        "printf '' > f && awk 'NR>=1 && NR<=3' f".to_string(),
        "printf 'a\\nb\\nc' > f && awk 'NR>=1 && NR<=3' f".to_string(),
        "printf 'a\\nb\\nc' > f && awk 'NR>=2 && NR<=3' f".to_string(),
        format!("printf '{five}' > f && awk 'NR>=2 && NR<=4' f"),
        format!("printf '{five}' > f && awk 'NR>=3 && NR<=3' f"),
        format!("printf '{five}' > f && awk 'NR>=4 && NR<=99' f"),
        format!("printf '{five}' > f && awk 'NR>=9 && NR<=99' f"),
        format!("printf '{five}' > f && awk 'NR>=4 && NR<=2' f"),
        format!("printf '{five}' > f && awk 'NR<=2 && NR>=1' f"),
        format!("printf '{five}' > f && awk 'NR==3' f"),
        format!("printf '{five}' > f && awk 'NR>3' f"),
        format!("printf '{five}' > f && awk 'NR<3' f"),
        format!("printf '{five}' > f && awk 'NR>=2 && NR<=4 {{print}}' f"),
        format!("printf '{five}' > f && awk 'NR>=2 && NR<=4 {{print $0}}' f"),
        format!("printf '{five}' | awk 'NR>=2 && NR<=4'"),
        "printf 'a\\nb\\nc' | awk 'NR>=1 && NR<=3'".to_string(),
        "printf '' | awk 'NR>=1 && NR<=3'".to_string(),
        format!("printf '{five}' > f && awk 'NR>=23890 && NR<=23990' f"),
    ];
    let mut rng = Rng(0x0a3c_1247);
    for _ in 0..30 {
        let count = rng.range(1, 8);
        let body: Vec<String> = (1..=count).map(|i| format!("L{i}")).collect();
        let terminator = if rng.range(0, 1) == 1 { "\\n" } else { "" };
        let start = rng.range(1, count + 3);
        let end = rng.range(1, count + 3);
        out.push(format!(
            "printf '{}{terminator}' > f && awk 'NR>={start} && NR<={end}' f",
            body.join("\\n"),
        ));
    }
    out.push("seq 1 12000 > f && awk 'NR>=10000 && NR<=10004' f".to_string());
    out.push("seq 1 12000 > f && awk 'NR>=11998 && NR<=12003' f".to_string());
    out
}

/// The awk range program's endpoints.
fn awk_endpoints(case: &str) -> Option<(usize, Option<usize>)> {
    let at = case.find("awk '")? + "awk '".len();
    let rest = &case[at..];
    let close = rest.find('\'')?;
    let body = &rest[..close];
    let num = |t: &str| t.trim().trim_end_matches('}').trim().parse::<usize>().ok();
    if let Some((l, r)) = body.split_once("&&") {
        let lo = l.trim().strip_prefix("NR>=").and_then(num);
        let hi = r.trim().strip_prefix("NR<=").and_then(|v| num(v.split('{').next()?));
        if let (Some(lo), Some(hi)) = (lo, hi) { return Some((lo, Some(hi))); }
        let hi2 = l.trim().strip_prefix("NR<=").and_then(num);
        let lo2 = r.trim().strip_prefix("NR>=").and_then(num);
        if let (Some(lo2), Some(hi2)) = (lo2, hi2) { return Some((lo2, Some(hi2))); }
        return None;
    }
    if let Some(v) = body.trim().strip_prefix("NR==") { return Some((num(v)?, Some(num(v)?))); }
    if let Some(v) = body.trim().strip_prefix("NR>") { return Some((num(v)? + 1, None)); }
    if let Some(v) = body.trim().strip_prefix("NR<") { return Some((1, Some(num(v)?.saturating_sub(1)))); }
    None
}

const AWK_RANGE_PARTITIONS: &[Partition] = &[
    Partition { name: "N == M", expect: Expect::AtLeastOne, hit: |c| awk_endpoints(c).is_some_and(|(n, m)| m == Some(n)) },
    Partition { name: "N < M", expect: Expect::AtLeastOne, hit: |c| awk_endpoints(c).is_some_and(|(n, m)| m.is_some_and(|m| n < m)) },
    Partition { name: "N > M (reversed, selects nothing)", expect: Expect::AtLeastOne, hit: |c| awk_endpoints(c).is_some_and(|(n, m)| m.is_some_and(|m| n > m)) },
    Partition { name: "open-ended upper bound (NR>N)", expect: Expect::AtLeastOne, hit: |c| awk_endpoints(c).is_some_and(|(_, m)| m.is_none()) },
    Partition { name: "M beyond the input", expect: Expect::AtLeastOne, hit: |c| c.contains("NR<=99") || c.contains("NR<=23990") },
    Partition { name: "N beyond the input", expect: Expect::AtLeastOne, hit: |c| c.contains("NR>=9 ") || c.contains("NR>=23890") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' ") },
    Partition { name: "input without a trailing newline", expect: Expect::AtLeastOne, hit: |c| input_unterminated(c) },
    Partition { name: "explicit default-print action", expect: Expect::AtLeastOne, hit: |c| c.contains("{print") },
    Partition { name: "reversed operand order (NR<=M && NR>=N)", expect: Expect::AtLeastOne, hit: |c| c.contains("NR<=2 && NR>=1") },
    Partition { name: "large endpoints (>= 10000)", expect: Expect::AtLeastOne, hit: |c| awk_endpoints(c).is_some_and(|(n, m)| n >= 10_000 || m.is_some_and(|m| m >= 10_000)) },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| awk") },
    Partition { name: "file operand", expect: Expect::AtLeastOne, hit: |c| c.contains("' f") },
    // A /regex/ guard, a field action or an END block is a different
    // capability entry and must not appear in this domain.
    Partition { name: "regex guard", expect: Expect::None, hit: |c| c.contains("awk '/") },
    Partition { name: "field action", expect: Expect::None, hit: |c| c.contains("print $1") || c.contains("print $2") },
    Partition { name: "END block", expect: Expect::None, hit: |c| c.contains("END") },
];

/// `grep` context windows over a generated domain of (before, after, layout).
///
/// G-CONTEXT. The classification key records THAT context was requested and
/// drops the numbers, so one proof would otherwise cover every N in the corpus
/// -- observed values run 1..25. The domain varies both dimensions against
/// layouts that exercise the grouping rule: overlapping windows, touching
/// windows, disjoint windows, matches on the first and last line, and none.
fn grep_context_property() -> Vec<String> {
    let body = "L1\\nL2\\nM1\\nL4\\nL5\\nM2\\nL7\\nL8\\nL9\\nL10\\nL11\\nL12\\n";
    let edge = "M1\\nL2\\nL3\\nL4\\nM2\\n";
    let mut out: Vec<String> = vec![
        format!("printf '{body}' > f && grep -A0 M f"),
        format!("printf '{body}' > f && grep -n -A0 M f"),
        format!("printf '{body}' > f && grep -n -A1 M f"),
        format!("printf '{body}' > f && grep -n -A2 M f"),
        format!("printf '{body}' > f && grep -n -A3 M f"),
        format!("printf '{body}' > f && grep -n -B1 M f"),
        format!("printf '{body}' > f && grep -n -B5 M f"),
        format!("printf '{body}' > f && grep -n -C1 M f"),
        format!("printf '{body}' > f && grep -n -B3 -A2 M f"),
        format!("printf '{body}' > f && grep -A99 M f"),
        format!("printf '{body}' > f && grep -B99 M f"),
        format!("printf '{body}' > f && grep -n -A2 NOPE f"),
        format!("printf '{edge}' > f && grep -n -C2 M f"),
        format!("printf '{edge}' > f && grep -n -B2 M1 f"),
        format!("printf '{edge}' > f && grep -n -A2 M2 f"),
        format!("printf '' > f && grep -A2 M f"),
        format!("printf 'a\\nM\\nb' > f && grep -A2 M f"),
        format!("printf 'a\\nM\\nb' > f && grep -n -B1 M f"),
        format!("printf '{body}' | grep -n -A1 M"),
        format!("printf '{body}' | grep -n -B2 M"),
        format!("printf '{body}' | grep -A2 M"),
        format!("printf '{body}' > f && grep -c -A2 M f"),
        format!("printf '{body}' > f && grep -n -v -A1 M f"),
        format!("printf '{body}' > f && grep -i -A1 m2 f"),
        format!("printf '{body}' > f && grep -nA3 M f"),
        format!("printf '{body}' > f && grep -nB2 M f"),
    ];
    let mut rng = Rng(0x67e9_c04a);
    for _ in 0..34 {
        let before = rng.range(0, 7);
        let after = rng.range(0, 7);
        let flags = match rng.range(0, 2) {
            0 => format!("-B{before} -A{after}"),
            1 => format!("-n -B{before} -A{after}"),
            _ => format!("-n -B {before} -A {after}"),
        };
        out.push(format!("printf '{body}' > f && grep {flags} M f"));
    }
    for n in [12usize, 20, 25] {
        out.push(format!("printf '{body}' > f && grep -n -A{n} M f"));
        out.push(format!("printf '{body}' > f && grep -n -B{n} M f"));
    }
    out
}

/// The (before, after) a generated context case asks for.
fn grep_context_counts(case: &str) -> (usize, usize) {
    let (mut before, mut after) = (0usize, 0usize);
    let words: Vec<&str> = case.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        let Some(body) = word.strip_prefix('-') else { continue };
        let Some(at) = body.rfind(['A', 'B', 'C']) else { continue };
        let letter = body.as_bytes()[at] as char;
        let digits = &body[at + 1..];
        let value = if digits.is_empty() {
            words.get(i + 1).and_then(|v| v.parse().ok())
        } else {
            digits.parse().ok()
        };
        let Some(value) = value else { continue };
        match letter {
            'A' => after = value,
            'B' => before = value,
            _ => {
                before = value;
                after = value;
            }
        }
    }
    (before, after)
}

const GREP_CONTEXT_PARTITIONS: &[Partition] = &[
    Partition { name: "before = 0", expect: Expect::AtLeastOne, hit: |c| grep_context_counts(c).0 == 0 },
    Partition { name: "before small", expect: Expect::AtLeastOne, hit: |c| (1..=5).contains(&grep_context_counts(c).0) },
    Partition { name: "before beyond the input", expect: Expect::AtLeastOne, hit: |c| grep_context_counts(c).0 > 12 },
    Partition { name: "after = 0", expect: Expect::AtLeastOne, hit: |c| grep_context_counts(c).1 == 0 },
    Partition { name: "after small", expect: Expect::AtLeastOne, hit: |c| (1..=5).contains(&grep_context_counts(c).1) },
    Partition { name: "after beyond the input", expect: Expect::AtLeastOne, hit: |c| grep_context_counts(c).1 > 12 },
    Partition { name: "disjoint windows (separator)", expect: Expect::AtLeastOne, hit: |c| c.contains("-A1 M f") || c.contains("-A0 M f") },
    Partition { name: "touching windows (merged)", expect: Expect::AtLeastOne, hit: |c| c.contains("-A2 M f") },
    Partition { name: "overlapping windows", expect: Expect::AtLeastOne, hit: |c| c.contains("-A3 M f") || c.contains("-A99") },
    Partition { name: "match on the first line", expect: Expect::AtLeastOne, hit: |c| c.contains("-B2 M1 f") },
    Partition { name: "no match", expect: Expect::AtLeastOne, hit: |c| c.contains("NOPE") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' > f") },
    Partition { name: "no trailing newline", expect: Expect::AtLeastOne, hit: |c| c.contains("a\\nM\\nb") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| grep") },
    Partition { name: "file operand", expect: Expect::AtLeastOne, hit: |c| c.contains("M f") },
    Partition { name: "line numbers", expect: Expect::AtLeastOne, hit: |c| c.contains("grep -n") },
    Partition { name: "attached numeric spelling", expect: Expect::AtLeastOne, hit: |c| c.contains("-nA3") || c.contains("-nB2") },
    // --include / --exclude are a different capability and must not appear.
    Partition { name: "path filtering", expect: Expect::None, hit: |c| c.contains("--include") || c.contains("--exclude") },
];

/// `grep --include` / `--exclude` over a generated domain of trees and patterns.
///
/// G-FILTER. The classification key records THAT a filter was applied and drops
/// the patterns, so one proof would otherwise cover every pattern in the corpus
/// -- 910 weighted instances across 16 distinct globs. The domain varies the
/// pattern, the polarity, the number of filters, and which files match content
/// versus which match the filter, so a filter that silently ignored one of its
/// inputs could not pass.
fn grep_filter_property() -> Vec<String> {
    let tree = "mkdir -p src/sub gen && printf 'hit\\n' > a.rs && printf 'hit\\n' > b.ts && printf 'hit\\n' > c.txt && printf 'hit\\n' > src/d.rs && printf 'hit\\n' > src/sub/e.rs && printf 'hit\\n' > gen/f.rs && printf 'nope\\n' > src/g.rs && ";
    let extensions = ["rs", "ts", "txt", "zzz"];
    let mut out: Vec<String> = vec![
        format!("{tree}grep -rl hit --include=*.rs ."),
        format!("{tree}grep -rl hit --include=*.ts ."),
        format!("{tree}grep -rl hit --include=*.rs --include=*.ts ."),
        format!("{tree}grep -rl hit --include=*.rs --include=*.ts --include=*.txt ."),
        format!("{tree}grep -rn hit --include=*.rs ."),
        format!("{tree}grep -rn -A1 hit --include=*.rs ."),
        format!("{tree}grep -rni HIT --include=*.rs ."),
        format!("{tree}grep -rlE h.t --include=*.rs ."),
        format!("{tree}grep -rl hit --include=*.zzz ."),
        format!("{tree}grep -rl hit --include=*.RS ."),
        format!("{tree}grep -rl hit --include=[ab].rs ."),
        format!("{tree}grep -rl hit --include=?.rs ."),
        format!("{tree}grep -rl hit --include=a.rs ."),
        format!("{tree}grep -rl hit --include=* ."),
        format!("{tree}grep -rl hit --include=*.rs src"),
        format!("{tree}grep -rn hit --include=*.rs --exclude-dir=gen ."),
        // Filters apply to explicitly named operands, not only to recursive
        // discovery.
        format!("{tree}grep -l hit --include=*.ts a.rs"),
        format!("{tree}grep -l hit --include=*.rs a.rs"),
        // A candidate the filter selects whose CONTENT does not match.
        format!("{tree}grep -rl nope --include=*.rs ."),
        format!("{tree}grep -rl hit --include=g.rs ."),
    ];
    // The generated half sweeps polarity x pattern x flags x search root.
    // Deduplicated because the space is small enough to collide: a domain that
    // is mostly repeats is a matrix wearing the word "property".
    let mut rng = Rng(0xf117_e3a2);
    let roots = [".", "src", "gen"];
    let terms = ["hit", "nope"];
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..90 {
        let inc = extensions[rng.range(0, 3)];
        let exc = extensions[rng.range(0, 3)];
        let form = match rng.range(0, 1) {
            0 => format!("--include=*.{inc}"),
            _ => format!("--include=*.{inc} --include=*.{exc}"),
        };
        let flags = ["-rl", "-rn", "-rln", "-rni"][rng.range(0, 3)];
        let root = roots[rng.range(0, 2)];
        let term = terms[rng.range(0, 1)];
        let case = format!("{tree}grep {flags} {term} {form} {root}");
        if !seen.contains(&case) {
            seen.push(case);
        }
    }
    out.extend(seen);
    out
}

/// Which filters a generated case applies.
fn grep_filter_counts(case: &str) -> (usize, usize) {
    (
        case.matches("--include=").count(),
        case.matches("--exclude=").count(),
    )
}

const GREP_FILTER_PARTITIONS: &[Partition] = &[
    Partition { name: "one include", expect: Expect::AtLeastOne, hit: |c| grep_filter_counts(c) == (1, 0) },
    Partition { name: "two or more includes", expect: Expect::AtLeastOne, hit: |c| grep_filter_counts(c).0 >= 2 },
    // `--exclude` is refused, so the domain must NOT contain it: a certificate
    // may not claim ground the implementation declines to stand on.
    Partition { name: "any exclude filter", expect: Expect::None, hit: |c| c.contains("--exclude=") },
    Partition { name: "no candidate matches the filter", expect: Expect::AtLeastOne, hit: |c| c.contains("--include=*.zzz") },
    Partition { name: "candidate selected but content does not match", expect: Expect::AtLeastOne, hit: |c| c.contains("grep -rl nope") || c.contains("--include=g.rs") },
    Partition { name: "nested directories", expect: Expect::AtLeastOne, hit: |c| c.contains("src/sub") },
    Partition { name: "explicitly named operand", expect: Expect::AtLeastOne, hit: |c| c.contains(" a.rs") },
    Partition { name: "literal pattern, no metacharacter", expect: Expect::AtLeastOne, hit: |c| c.contains("--include=a.rs") || c.contains("--include=g.rs") },
    Partition { name: "character class in the pattern", expect: Expect::AtLeastOne, hit: |c| c.contains("[ab].rs") },
    Partition { name: "single-character wildcard", expect: Expect::AtLeastOne, hit: |c| c.contains("--include=?.rs") },
    Partition { name: "case-sensitive pattern", expect: Expect::AtLeastOne, hit: |c| c.contains("*.RS") },
    Partition { name: "with line numbers", expect: Expect::AtLeastOne, hit: |c| c.contains("grep -rn") },
    Partition { name: "with context", expect: Expect::AtLeastOne, hit: |c| c.contains("-A1") },
    // Pattern-with-separator has zero observed demand and is not claimed.
    Partition { name: "pattern containing a separator", expect: Expect::None, hit: |c| c.contains("--include=src/") },
];

/// `grep -o` over a generated domain of match layouts and patterns.
///
/// G-ONLYMATCH. The key records THAT only-matching was requested and the
/// pattern is already part of it, but the LAYOUT -- how many matches sit on a
/// line, where they sit, how long they are -- is what the implementation can
/// get wrong, and no fixed list of examples covers it. The domain generates
/// lines with 0, 1 and many matches, at the start, the middle and the end,
/// adjacent and separated, with equal and differing lengths.
fn grep_only_property() -> Vec<String> {
    let mut out: Vec<String> = vec![
        // Boundary shapes, each naming a rule.
        "printf 'abc\\n' > f && grep -o abc f".to_string(),
        "printf 'abc abc\\n' > f && grep -o abc f".to_string(),
        "printf 'abcabc\\n' > f && grep -o abc f".to_string(),
        "printf 'xabcx\\n' > f && grep -o abc f".to_string(),
        "printf 'abcX\\n' > f && grep -o abc f".to_string(),
        "printf 'Xabc\\n' > f && grep -o abc f".to_string(),
        "printf 'nothing\\n' > f && grep -o abc f".to_string(),
        "printf '' > f && grep -o abc f".to_string(),
        "printf 'abc abc' > f && grep -o abc f".to_string(),
        "printf 'abc\\nxabcx\\nnothing\\nabcabc\\n' > f && grep -n -o abc f".to_string(),
        "printf 'abc\\nxabcx\\nnothing\\nabcabc\\n' > f && grep -c -o abc f".to_string(),
        "printf 'abc\\nxabcx\\n' > f && grep -l -o abc f".to_string(),
        // Differing match lengths, and the zero-length rule.
        "printf 'a aa aaa\\n' > f && grep -oE a+ f".to_string(),
        "printf 'a1b22c333\\n' > f && grep -o [0-9]* f".to_string(),
        "printf 'abc\\n' > f && grep -oE x* f".to_string(),
        "printf 'abc\\n' > f && grep -o x* f".to_string(),
        // Dialects.
        "printf 'cat dog cat\\n' > f && grep -oE 'cat|dog' f".to_string(),
        "printf 'a.b axb\\n' > f && grep -oF a.b f".to_string(),
        "printf 'a.b axb\\n' > f && grep -o a.b f".to_string(),
        "printf 'ABC abc\\n' > f && grep -oi abc f".to_string(),
        // Inverted selection emits no span.
        "printf 'abc\\nxyz\\n' > f && grep -v -o abc f".to_string(),
        // stdin.
        "printf 'abc abc\\n' | grep -o abc".to_string(),
        "printf 'abc abc\\n' | grep -n -o abc".to_string(),
        "printf 'abc abc' | grep -o abc".to_string(),
    ];
    // Generated layouts: a line built from a random arrangement of the needle
    // and filler, so match count, position and adjacency all vary.
    let mut rng = Rng(0x0a11_53ff);
    for _ in 0..36 {
        let cells = rng.range(1, 6);
        let mut line = String::new();
        for _ in 0..cells {
            line.push_str(match rng.range(0, 2) {
                0 => "abc",
                1 => "z",
                _ => "abz",
            });
        }
        let terminator = if rng.range(0, 1) == 1 { "\\n" } else { "" };
        let flags = ["-o", "-n -o", "-o -i", "-oE"][rng.range(0, 3)];
        out.push(format!("printf '{line}{terminator}' > f && grep {flags} abc f"));
    }
    out
}

/// How many matches a generated case's input contains, and where.
fn grep_only_layout(case: &str) -> (usize, bool, bool) {
    let Some(at) = case.find("printf '") else { return (0, false, false) };
    let rest = &case[at + "printf '".len()..];
    let Some(end) = rest.find('\'') else { return (0, false, false) };
    let body = &rest[..end];
    let count = body.matches("abc").count();
    (count, body.starts_with("abc"), body.trim_end_matches("\\n").ends_with("abc"))
}

const GREP_ONLY_PARTITIONS: &[Partition] = &[
    Partition { name: "no match on the line", expect: Expect::AtLeastOne, hit: |c| grep_only_layout(c).0 == 0 },
    Partition { name: "exactly one match", expect: Expect::AtLeastOne, hit: |c| grep_only_layout(c).0 == 1 },
    Partition { name: "many matches on one line", expect: Expect::AtLeastOne, hit: |c| grep_only_layout(c).0 >= 2 },
    Partition { name: "match at line start", expect: Expect::AtLeastOne, hit: |c| grep_only_layout(c).1 },
    Partition { name: "match at line end", expect: Expect::AtLeastOne, hit: |c| grep_only_layout(c).2 },
    Partition { name: "adjacent matches", expect: Expect::AtLeastOne, hit: |c| c.contains("abcabc") },
    Partition { name: "differing match lengths", expect: Expect::AtLeastOne, hit: |c| c.contains("grep -oE a+") || c.contains("[0-9]*") },
    Partition { name: "zero-length-capable pattern", expect: Expect::AtLeastOne, hit: |c| c.contains(" x* ") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' >") },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("abc abc' > f") || c.contains("abc abc' | grep") },
    Partition { name: "line numbers", expect: Expect::AtLeastOne, hit: |c| c.contains("-n -o") },
    Partition { name: "count and names-only", expect: Expect::AtLeastOne, hit: |c| c.contains("-c -o") || c.contains("-l -o") },
    Partition { name: "inverted selection", expect: Expect::AtLeastOne, hit: |c| c.contains("-v -o") },
    Partition { name: "fixed-string dialect", expect: Expect::AtLeastOne, hit: |c| c.contains("-oF") },
    Partition { name: "extended-regex dialect", expect: Expect::AtLeastOne, hit: |c| c.contains("-oE") },
    Partition { name: "case-insensitive", expect: Expect::AtLeastOne, hit: |c| c.contains("-oi") || c.contains("-o -i") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| grep") },
    Partition { name: "file operand", expect: Expect::AtLeastOne, hit: |c| c.contains(" abc f") },
    // -P has zero support and must not appear in this domain.
    Partition { name: "perl dialect", expect: Expect::None, hit: |c| c.contains("-oP") || c.contains("-P ") },
];

/// `grep -a` over generated inputs that do and do not contain a NUL byte.
///
/// G-BINARY. The parameter being generalized is the INPUT, not the argv: `-a`
/// is a no-op on text and decisive on binary, so a domain that only fed it
/// ordinary files would pass while proving nothing. Every case below therefore
/// varies where the NUL sits relative to the match -- before it, on it, after
/// it, absent -- and runs the same input with and without the flag, because
/// the flag's whole meaning is the difference between those two answers.
fn grep_binary_property() -> Vec<String> {
    let mut out: Vec<String> = vec![
        // -a is a no-op on ordinary text. The control: if this ever diverges,
        // the flag is reaching somewhere it must not.
        "printf 'alpha\\nbeta\\n' > f && grep -a beta f".to_string(),
        "printf 'alpha\\nbeta\\n' > f && grep --text beta f".to_string(),
        // The override itself.
        "printf 'alpha\\0beta\\n' > f && grep -a beta f".to_string(),
        "printf 'alpha\\0zzz\\n' > f && grep -a beta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -a -c beta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -a -l beta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -a -v beta f".to_string(),
        // Where the NUL sits relative to the match.
        "printf '\\0head\\nbeta\\n' > f && grep -a beta f".to_string(),
        "printf 'beta\\nzz\\0\\n' > f && grep -a beta f".to_string(),
        // Empty and unterminated inputs.
        "printf '' > f && grep -a beta f".to_string(),
        "printf 'alpha\\0beta' > f && grep -a beta f".to_string(),
        // Every option -a is observed beside.
        "printf 'alpha\\0beta\\n' > f && grep -an beta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -ao beta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -ac beta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -aE b.ta f".to_string(),
        "printf 'alpha\\0beta\\n' > f && grep -aoE b.ta f".to_string(),
        "printf 'alpha\\0BETA\\n' > f && grep -aoiE b.ta f".to_string(),
        "printf 'one\\ntwo\\0\\nthree\\nfour\\n' > f && grep -a -A1 three f".to_string(),
        "printf 'one\\ntwo\\0\\nthree\\nfour\\n' > f && grep -a -B1 three f".to_string(),
        // Recursive, filtered, and several operands.
        "mkdir -p d && printf 'alpha\\0beta\\n' > d/b.bin && printf 'beta\\n' > d/t.txt && grep -ra beta d".to_string(),
        "mkdir -p d && printf 'alpha\\0beta\\n' > d/b.bin && printf 'beta\\n' > d/t.txt && grep -rao beta d".to_string(),
        "mkdir -p d && printf 'alpha\\0beta\\n' > d/b.bin && printf 'beta\\n' > d/t.txt && grep -ran beta d".to_string(),
        "printf 'alpha\\0beta\\n' > f && printf 'beta\\n' > g && grep -a beta f g".to_string(),
        // stdin obeys the same rule under the name the reference gives it.
        "printf 'alpha\\0beta\\n' | grep -a beta".to_string(),
        "printf 'alpha\\0beta\\n' | grep -ac beta".to_string(),
        "printf 'alpha\\0beta\\n' | grep -al beta".to_string(),
        "printf 'alpha\\0beta\\n' | grep -an beta".to_string(),
    ];
    // Generated inputs: lines assembled from a needle, filler and a NUL cell,
    // so the NUL's position relative to the match, the number of matching
    // lines and the presence of a match all vary together.
    let mut rng = Rng(0x0b17_5eed);
    for _ in 0..40 {
        let rows = rng.range(1, 4);
        let mut body = String::new();
        for _ in 0..rows {
            body.push_str(match rng.range(0, 3) {
                0 => "beta",
                1 => "alpha\\0beta",
                2 => "zz\\0",
                _ => "filler",
            });
            body.push_str("\\n");
        }
        let flags = ["-a", "-a -n", "-a -c", "-a -o", "-a -l", "-a -v", "-an", "-ao"]
            [rng.range(0, 7)];
        let piped = rng.range(0, 1) == 1;
        out.push(if piped {
            format!("printf '{body}' | grep {flags} beta")
        } else {
            format!("printf '{body}' > f && grep {flags} beta f")
        });
    }
    out
}

/// Whether a generated case feeds NUL-bearing input, and whether it asked for
/// the flag that reads it as text.
fn grep_binary_shape(case: &str) -> (bool, bool) {
    let nul = case.contains(NUL_ESCAPE);
    let flag = case.contains(" -a ") || case.contains("--text") || {
        // Clustered spellings: a short-flag word carrying an `a`.
        case.split_whitespace().any(|w| {
            w.starts_with('-') && !w.starts_with("--") && w.len() > 1 && w[1..].contains('a')
        })
    };
    (nul, flag)
}

const NUL_ESCAPE: &str = "\\0";

const GREP_BINARY_PARTITIONS: &[Partition] = &[
    Partition { name: "ordinary text", expect: Expect::AtLeastOne, hit: |c| !grep_binary_shape(c).0 },
    Partition { name: "NUL-bearing input", expect: Expect::AtLeastOne, hit: |c| grep_binary_shape(c).0 },
    // Every case in this domain must ask for the flag: the certificate grants
    // transfer to `-a` invocations, and evidence from a case that did not use
    // it would be evidence about something else.
    Partition { name: "flag absent", expect: Expect::None, hit: |c| !grep_binary_shape(c).1 },
    Partition { name: "NUL on the matching line", expect: Expect::AtLeastOne, hit: |c| c.contains("alpha\\0beta") },
    Partition { name: "NUL before the matching line", expect: Expect::AtLeastOne, hit: |c| c.contains("'\\0head") },
    Partition { name: "NUL after the matching line", expect: Expect::AtLeastOne, hit: |c| c.contains("zz\\0") },
    Partition { name: "no line matches", expect: Expect::AtLeastOne, hit: |c| c.contains("zzz") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' >") },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("beta' > f") },
    Partition { name: "count", expect: Expect::AtLeastOne, hit: |c| c.contains("-c ") || c.contains("-ac ") },
    Partition { name: "names only", expect: Expect::AtLeastOne, hit: |c| c.contains("-l ") || c.contains("-al ") },
    Partition { name: "line numbers", expect: Expect::AtLeastOne, hit: |c| c.contains("-n ") || c.contains("-an ") || c.contains("-ran ") },
    Partition { name: "only-matching", expect: Expect::AtLeastOne, hit: |c| c.contains("-o ") || c.contains("-ao ") || c.contains("-rao ") },
    Partition { name: "context window", expect: Expect::AtLeastOne, hit: |c| c.contains("-A1") || c.contains("-B1") },
    Partition { name: "inverted selection", expect: Expect::AtLeastOne, hit: |c| c.contains("-a -v") },
    Partition { name: "several files", expect: Expect::AtLeastOne, hit: |c| c.contains("beta f g") },
    Partition { name: "extended-regex dialect", expect: Expect::AtLeastOne, hit: |c| c.contains("-aE") || c.contains("-aoE") || c.contains("-aoiE") },
    Partition { name: "recursive", expect: Expect::AtLeastOne, hit: |c| c.contains("grep -ra") || c.contains("-rao") || c.contains("-ran") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| grep") },
    // -P has zero support and must not appear in this domain.
    Partition { name: "perl dialect", expect: Expect::None, hit: |c| c.contains("-aP") || c.contains("-P ") },
];

/// `sed -n 'N,Mp;N,Mp'` over generated clause lists.
///
/// S-MULTIRANGE. The parameter is the ARRANGEMENT of the clauses, and the
/// arrangement is what an implementation gets wrong, because the obvious
/// implementation -- collect the selected line numbers into a set and print
/// them in order -- is wrong twice over. The reference streams: for each input
/// line it runs the whole program, so output is in LINE order rather than
/// program order, and a line selected by two clauses is printed TWICE. A
/// domain of disjoint ranges would pass while proving neither.
fn sed_selection_property() -> Vec<String> {
    let seed = "printf 'L1\\nL2\\nL3\\nL4\\nL5\\nL6\\nL7\\nL8\\nL9\\nL10\\nL11\\nL12\\n' > f";
    let short = "printf 'L1\\nL2\\nL3' > f";
    let gap = "printf 'a\\n\\nc\\n' > f";
    let mut out: Vec<String> = vec![
        // Named shapes, each pinning one rule.
        format!("{seed} && sed -n '2,3p;7,8p' f"),
        format!("{seed} && sed -n '2,3p;4,5p' f"),
        format!("{seed} && sed -n '2,5p;4,7p' f"),
        format!("{seed} && sed -n '2,3p;2,3p' f"),
        format!("{seed} && sed -n '3p;3p' f"),
        format!("{seed} && sed -n '7,8p;2,3p' f"),
        format!("{seed} && sed -n '9p;1p;5p' f"),
        format!("{seed} && sed -n '5,2p;7,8p' f"),
        format!("{seed} && sed -n '3p;5,6p;9p' f"),
        format!("{seed} && sed -n '10,20p;2p' f"),
        format!("{seed} && sed -n '20,30p;2,3p' f"),
        format!("{seed} && sed -n '12,12p;12p' f"),
        format!("{seed} && sed -n '2, 3p ; 5p' f"),
        format!("{seed} && sed -n '2,3p;' f"),
        format!("{seed} && sed -n ';2,3p' f"),
        format!("{seed} && sed -n '2,3p;;5p' f"),
        // The terminator belongs to the OUTPUT, not to the line.
        format!("{short} && sed -n '3p;3p' f"),
        format!("{short} && sed -n '1,3p;2,3p' f"),
        format!("{short} && sed -n '3p;1p' f"),
        format!("{short} && sed -n '1,2p;1p' f"),
        // An empty selected line is a line.
        format!("{gap} && sed -n '1,3p;2p' f"),
        format!("{gap} && sed -n '2p;2p' f"),
        // Empty input, and stdin.
        "printf '' > f && sed -n '1,3p;5p' f".to_string(),
        "printf 'L1\\nL2\\nL3\\nL4\\nL5\\n' | sed -n '2,3p;1,4p'".to_string(),
        "printf 'L1\\nL2\\nL3\\nL4\\nL5\\n' | sed -n '4p;2p'".to_string(),
    ];
    // Generated arrangements: clause count, endpoints, order and overlap all
    // vary together, over a 12-line file and a 3-line one whose last line has
    // no terminator.
    let mut rng = Rng(0x0c1a_115e);
    for _ in 0..34 {
        let count = rng.range(2, 4);
        let mut clauses = Vec::new();
        for _ in 0..count {
            let start = rng.range(1, 12);
            clauses.push(match rng.range(0, 3) {
                // A single-line clause.
                0 => format!("{start}p"),
                // A forward range, sometimes past the end of the file.
                1 => format!("{start},{}p", start + rng.range(0, 6)),
                // A reversed clause: it selects its start line alone.
                2 => format!("{},{start}p", start + rng.range(1, 3)),
                _ => format!("{start},{}p", start + 1),
            });
        }
        let program = clauses.join(";");
        let input = if rng.range(0, 3) == 0 { short } else { seed };
        out.push(format!("{input} && sed -n '{program}' f"));
    }
    out
}

/// The clauses of a generated case, as written.
fn sed_selection_clauses(case: &str) -> Vec<&str> {
    let Some(at) = case.find("sed -n '") else { return Vec::new() };
    let rest = &case[at + "sed -n '".len()..];
    let Some(end) = rest.find('\'') else { return Vec::new() };
    rest[..end].split(';').map(str::trim).filter(|c| !c.is_empty()).collect()
}

/// Whether any two clauses of a case select a common line -- the property that
/// separates a union from what the reference actually does.
fn sed_selection_overlaps(case: &str) -> bool {
    let span = |clause: &str| -> Option<(usize, usize)> {
        let body = clause.strip_suffix('p')?;
        let (a, b) = body.split_once(',').unwrap_or((body, body));
        let (a, b) = (a.trim().parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?);
        Some((a, if b < a { a } else { b }))
    };
    let spans: Vec<(usize, usize)> =
        sed_selection_clauses(case).iter().filter_map(|c| span(c)).collect();
    for (index, left) in spans.iter().enumerate() {
        for right in &spans[index + 1..] {
            if left.0 <= right.1 && right.0 <= left.1 {
                return true;
            }
        }
    }
    false
}

const SED_SELECTION_PARTITIONS: &[Partition] = &[
    Partition { name: "two clauses", expect: Expect::AtLeastOne, hit: |c| sed_selection_clauses(c).len() == 2 },
    Partition { name: "three or more clauses", expect: Expect::AtLeastOne, hit: |c| sed_selection_clauses(c).len() >= 3 },
    Partition { name: "disjoint clauses", expect: Expect::AtLeastOne, hit: |c| !sed_selection_clauses(c).is_empty() && !sed_selection_overlaps(c) },
    Partition { name: "overlapping clauses", expect: Expect::AtLeastOne, hit: sed_selection_overlaps },
    Partition { name: "clauses out of order", expect: Expect::AtLeastOne, hit: |c| {
        let first = |clause: &str| clause.trim_end_matches('p').split(',').next().unwrap_or("").trim().parse::<usize>().unwrap_or(0);
        let starts: Vec<usize> = sed_selection_clauses(c).iter().map(|x| first(x)).collect();
        starts.windows(2).any(|w| w[0] > w[1])
    } },
    Partition { name: "a single-line clause", expect: Expect::AtLeastOne, hit: |c| sed_selection_clauses(c).iter().any(|x| !x.contains(',')) },
    Partition { name: "a range clause", expect: Expect::AtLeastOne, hit: |c| sed_selection_clauses(c).iter().any(|x| x.contains(',')) },
    Partition { name: "a reversed clause", expect: Expect::AtLeastOne, hit: |c| sed_selection_clauses(c).iter().any(|x| {
        let body = x.trim_end_matches('p');
        match body.split_once(',') {
            Some((a, b)) => matches!((a.trim().parse::<usize>(), b.trim().parse::<usize>()), (Ok(a), Ok(b)) if b < a),
            None => false,
        }
    }) },
    Partition { name: "a clause past the end of the input", expect: Expect::AtLeastOne, hit: |c| sed_selection_clauses(c).iter().any(|x| {
        x.trim_end_matches('p').split(',').last().and_then(|v| v.trim().parse::<usize>().ok()).is_some_and(|v| v > 12)
    }) },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("L3' > f") },
    Partition { name: "an empty selected line", expect: Expect::AtLeastOne, hit: |c| c.contains("'a\\n\\nc\\n'") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' >") },
    Partition { name: "separator tolerance", expect: Expect::AtLeastOne, hit: |c| c.contains(";;") || c.contains("-n ';") || c.contains("p;' f") || c.contains(" ; ") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| sed") },
    Partition { name: "file operand", expect: Expect::AtLeastOne, hit: |c| c.contains("' f") },
    // Every case in this domain selects lines and nothing else.
    Partition { name: "a substitution", expect: Expect::None, hit: |c| c.contains("sed 's") || c.contains(";s/") },
    // Without -n the reference also auto-prints, which is a different capability.
    Partition { name: "auto-print", expect: Expect::None, hit: |c| c.contains("sed '") && !c.contains("sed -n") },
];

/// `sed 's/a/b/;s/c/d/'` over generated command chains.
///
/// The parameters are the DELIMITER, the flag set, and the NUMBER AND ORDER of
/// the commands -- not the pattern language, which is sampled rather than
/// generalized. The rule being pinned is that each command sees the pattern
/// space the previous one produced, which is observable and is what a chain
/// implemented as "apply each command to the original line" gets wrong.
fn sed_chain_property() -> Vec<String> {
    let seed = "printf 'alpha beta\\ngamma alpha\\ndelta\\n' > f";
    let mut out: Vec<String> = vec![
        format!("{seed} && sed 's/alpha/X/;s/X/Y/' f"),
        format!("{seed} && sed 's/alpha/X/; s/beta/Z/' f"),
        format!("{seed} && sed 's/a/1/g;s/1/2/' f"),
        format!("{seed} && sed 's/alpha/X/;s/nomatch/Q/' f"),
        format!("{seed} && sed 's/alpha/X/;s/beta/Y/;s/delta/Z/' f"),
        format!("{seed} && sed 's/a/1/g;s/L/x/i' f"),
        // A trailing separator on a chain. Written with TWO commands on
        // purpose: `s/alpha/X/;` is one command with a stray separator, which
        // is a plain substitution and belongs to the fixtures rather than to
        // this domain -- a certificate's cases must all exercise the form it
        // grants.
        format!("{seed} && sed 's/alpha/X/;s/delta/Y/;' f"),
        format!("{seed} && sed ';s/alpha/X/;s/delta/Y/' f"),
        format!("{seed} && sed 's/alpha/X/;;s/delta/Y/' f"),
        format!("{seed} && sed 's|alpha|X|;s|delta|Y|' f"),
        format!("{seed} && sed 's#alpha#X#;s#delta#Y#' f"),
        format!("{seed} && sed 's,alpha,X,;s,delta,Y,' f"),
        format!("{seed} && sed 's|alpha|a/b|;s|delta|c/d|' f"),
        format!("{seed} && sed 's/^a/X/;s/a$/Y/' f"),
        format!("{seed} && sed 's/a.p/X/;s/X/Y/g' f"),
        format!("{seed} && sed 's/[ab]/X/g;s/XX/Y/' f"),
        "printf 'alpha\\nbeta\\n' | sed 's/alpha/X/;s/beta/Y/'".to_string(),
        "printf 'alpha' | sed 's/a/1/g;s/1/2/'".to_string(),
        format!("{seed} && sed -i 's/alpha/X/;s/delta/Y/' f && cat f"),
    ];
    // Generated chains: delimiter, flags, length and whether a later command
    // depends on an earlier one all vary.
    let mut rng = Rng(0x0c8a_105e);
    for _ in 0..30 {
        let delimiter = *rng.pick(&["/", "|", "#", ",", "@"]);
        let length = rng.range(2, 4);
        let mut commands = Vec::new();
        let mut produced = "X".to_string();
        for index in 0..length {
            // Half the commands consume what the previous one produced, which
            // is the ordering rule; the other half are independent.
            let (from, to) = if index > 0 && rng.range(0, 1) == 1 {
                (produced.clone(), format!("Z{index}"))
            } else {
                (
                    (*rng.pick(&["alpha", "beta", "delta", "gamma", "a"])).to_string(),
                    format!("X{index}"),
                )
            };
            produced = to.clone();
            let flags = *rng.pick(&["", "g", "i", "gi"]);
            commands.push(format!("s{delimiter}{from}{delimiter}{to}{delimiter}{flags}"));
        }
        out.push(format!("{seed} && sed '{}' f", commands.join(";")));
    }
    out
}

/// The `s` commands of a generated chain.
fn sed_chain_commands(case: &str) -> Vec<&str> {
    let Some(at) = case.find("sed '") else { return Vec::new() };
    let rest = &case[at + "sed '".len()..];
    let Some(end) = rest.find('\'') else { return Vec::new() };
    rest[..end].split(';').map(str::trim).filter(|c| !c.is_empty()).collect()
}

const SED_CHAIN_PARTITIONS: &[Partition] = &[
    Partition { name: "two commands", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).len() == 2 },
    Partition { name: "three or more commands", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).len() >= 3 },
    Partition { name: "slash delimiter", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).iter().any(|x| x.starts_with("s/")) },
    Partition { name: "pipe delimiter", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).iter().any(|x| x.starts_with("s|")) },
    Partition { name: "hash delimiter", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).iter().any(|x| x.starts_with("s#")) },
    Partition { name: "comma or at delimiter", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).iter().any(|x| x.starts_with("s,") || x.starts_with("s@")) },
    Partition { name: "a later command consumes an earlier result", expect: Expect::AtLeastOne, hit: |c| c.contains("s/X/Y/") || c.contains("s/1/2/") || c.contains("Z1") || c.contains("Z2") },
    Partition { name: "a command that matches nothing", expect: Expect::AtLeastOne, hit: |c| c.contains("nomatch") },
    Partition { name: "global flag", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).iter().any(|x| x.ends_with('g')) },
    Partition { name: "case-insensitive flag", expect: Expect::AtLeastOne, hit: |c| sed_chain_commands(c).iter().any(|x| x.ends_with('i')) },
    Partition { name: "a regex metacharacter in the pattern", expect: Expect::AtLeastOne, hit: |c| c.contains("s/^a") || c.contains("a$") || c.contains("a.p") || c.contains("[ab]") },
    Partition { name: "the other delimiter inside the replacement", expect: Expect::AtLeastOne, hit: |c| c.contains("|a/b|") },
    Partition { name: "separator tolerance", expect: Expect::AtLeastOne, hit: |c| c.contains(";;") || c.contains("sed ';") || c.contains("/;' f") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| sed") },
    Partition { name: "in place", expect: Expect::AtLeastOne, hit: |c| c.contains("sed -i") },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("'alpha' | sed") },
    // A chain of selections is the other certificate's domain.
    Partition { name: "line selection", expect: Expect::None, hit: |c| c.contains("sed -n") },
];

/// `awk` stateless record selection over generated patterns and print actions.
///
/// The parameter is the SHAPE of the pattern and of the print action -- which
/// values are compared, how they are composed, how many groups the print has
/// and whether they concatenate. Two rules make a fixed list useless here:
///
///   THE COMPARISON RULE DEPENDS ON THE DATA. An unquoted value that looks
///   numeric compares numerically and everything else compares as strings, so
///   `$1 > 9` selects a record whose first field is `foo`. A domain of purely
///   numeric columns would never see it.
///
///   COMMA AND JUXTAPOSITION ARE DIFFERENT OPERATORS. `print $1, $2` joins
///   with OFS and `print $1 $2` joins with nothing, and an implementation that
///   splits the item list on whitespace cannot tell them apart.
fn awk_select_property() -> Vec<String> {
    let mixed = "printf '10 abc\\n9 abd\\n100 abe\\nfoo bar\\n' > t";
    let words = "printf 'alpha 12 x\\nbeta 7 y\\ngamma 30 z\\n' > t";
    let wide = "printf 'a b c d e f g h i j k l\\n' > t";
    let colons = "printf 'k1:100:x\\nk2:20:y\\n' > t";
    let mut out: Vec<String> = vec![
        // The comparison rule, in both directions.
        format!("{mixed} && awk '$1 < 100' t"),
        format!("{mixed} && awk '$1 > 9' t"),
        format!("{mixed} && awk '$1 == 10' t"),
        format!("{mixed} && awk '$1 == \"10\"' t"),
        format!("{mixed} && awk '$2 < \"abe\"' t"),
        format!("{mixed} && awk '$1 >= 10 && $1 <= 100' t"),
        // Composition.
        format!("{words} && awk 'NR>=2 && /^g/' t"),
        format!("{words} && awk '/^a/ || /^g/' t"),
        format!("{words} && awk '!/^a/' t"),
        format!("{words} && awk '(/^a/||/^g/)' t"),
        format!("{words} && awk 'NR>=1 && NR<=2 && /a/' t"),
        // Regexes that a substring test would get wrong.
        format!("{words} && awk '/^beta/' t"),
        format!("{words} && awk '/a$/' t"),
        format!("{words} && awk '/^(alpha|gamma)/' t"),
        format!("{words} && awk '/[0-9]+/' t"),
        format!("{words} && awk '/zzz/' t"),
        // Fields.
        format!("{wide} && awk '{{print $NF}}' t"),
        format!("{wide} && awk '{{print $11}}' t"),
        format!("{wide} && awk '{{print $99}}' t"),
        format!("{wide} && awk '{{print $0}}' t"),
        format!("{wide} && awk '{{print}}' t"),
        // Print item lists.
        format!("{words} && awk '{{print $1, $2}}' t"),
        format!("{words} && awk '{{print $1 $2}}' t"),
        format!("{words} && awk '{{print NR\": \"$0}}' t"),
        format!("{words} && awk '{{print \"size:\", $2}}' t"),
        format!("{words} && awk '{{print $1 \"-\" $2}}' t"),
        format!("{words} && awk '{{print $1, $2, $3}}' t"),
        // length, NF, FNR.
        format!("{words} && awk 'length > 8' t"),
        format!("{words} && awk '{{print length}}' t"),
        format!("{words} && awk '{{print NF}}' t"),
        format!("{words} && awk '{{print FNR\": \"$1}}' t"),
        // A separator.
        format!("{colons} && awk -F: '{{print $2}}' t"),
        format!("{colons} && awk -F: '$2>50' t"),
        format!("{colons} && awk -F: '{{print $1\": \"$2}}' t"),
        // Input shapes.
        "printf '' > t && awk '{print $1}' t".to_string(),
        "printf 'a b\\nc d' > t && awk '{print $2}' t".to_string(),
        "printf 'a b\\n\\nc d\\n' > t && awk '{print NF}' t".to_string(),
        // stdin.
        format!("{words} && cat t | awk '$2 > 10 {{print $1}}'"),
        format!("{words} && cat t | awk '{{print NR\": \"$1}}'"),
    ];
    // Generated programs: which values are compared, how the pattern is
    // composed, and how the print action is shaped all vary together.
    let mut rng = Rng(0x0a3c_7105);
    for _ in 0..34 {
        let input = *rng.pick(&[mixed, words, wide]);
        // NOT `NR` on its own: a pure NR comparison is a LINE RANGE, which is
        // a different validated shape with its own certificate, and a case
        // that landed there would be evidence about something else.
        let left = *rng.pick(&["$1", "$2", "NF", "length"]);
        let op = *rng.pick(&["<", "<=", ">", ">=", "==", "!="]);
        let right = *rng.pick(&["2", "9", "12", "100"]);
        let pattern = match rng.range(0, 3) {
            0 => format!("{left} {op} {right}"),
            1 => format!("{left} {op} {right} && NR<=3"),
            // Composed with a regex for the same reason: `NR>=a && NR<=b`
            // alone is a line range.
            2 => format!("NR>={} && NR<=3 && /a/", rng.range(1, 2)),
            _ => format!("{left} {op} {right} || NR==1"),
        };
        let action = match rng.range(0, 3) {
            0 => String::new(),
            1 => " {print $1}".to_string(),
            2 => " {print $1, $NF}".to_string(),
            _ => format!(" {{print NR\": \"$1}}"),
        };
        out.push(format!("{input} && awk '{pattern}{action}' t"));
    }
    out
}

/// The program text of a generated case.
fn awk_select_program(case: &str) -> &str {
    let Some(at) = case.find("awk ") else { return "" };
    let rest = &case[at..];
    let Some(open) = rest.find('\'') else { return "" };
    let body = &rest[open + 1..];
    match body.find('\'') {
        Some(end) => &body[..end],
        None => "",
    }
}

const AWK_SELECT_PARTITIONS: &[Partition] = &[
    Partition { name: "no pattern", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).trim_start().starts_with('{') },
    Partition { name: "a field comparison", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains('$') && awk_select_program(c).contains(|ch| ch == '<' || ch == '>' || ch == '=' || ch == '!') },
    Partition { name: "a numeric-looking column", expect: Expect::AtLeastOne, hit: |c| c.contains("'10 abc") },
    Partition { name: "a non-numeric column", expect: Expect::AtLeastOne, hit: |c| c.contains("foo bar") },
    Partition { name: "a quoted comparison operand", expect: Expect::AtLeastOne, hit: |c| c.contains("== \"10\"") || c.contains("< \"abe\"") },
    Partition { name: "a regex pattern", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains('/') },
    Partition { name: "an anchored regex", expect: Expect::AtLeastOne, hit: |c| c.contains("/^") || c.contains("$/") },
    Partition { name: "a negated regex", expect: Expect::AtLeastOne, hit: |c| c.contains("!/") },
    Partition { name: "conjunction", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains("&&") },
    Partition { name: "disjunction", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains("||") },
    Partition { name: "NR", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains("NR") },
    Partition { name: "NF or the last field", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains("NF") },
    Partition { name: "length", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains("length") },
    Partition { name: "print with comma groups", expect: Expect::AtLeastOne, hit: |c| awk_select_program(c).contains("print") && awk_select_program(c).contains(',') },
    Partition { name: "print with juxtaposition", expect: Expect::AtLeastOne, hit: |c| c.contains("print $1 $2") || c.contains("print NR") || c.contains("print FNR") },
    Partition { name: "a field past the end of the record", expect: Expect::AtLeastOne, hit: |c| c.contains("$99") || c.contains("$5,") },
    Partition { name: "a two-digit field index", expect: Expect::AtLeastOne, hit: |c| c.contains("$11") },
    Partition { name: "a field separator", expect: Expect::AtLeastOne, hit: |c| c.contains("awk -F") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' >") },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("'a b\\nc d'") },
    Partition { name: "no record selected", expect: Expect::AtLeastOne, hit: |c| c.contains("/zzz/") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| awk") },
    // Nothing in this domain carries state across records -- that is the batch
    // boundary, and a case that crossed it would prove a capability this
    // certificate does not grant.
    Partition { name: "an END phase", expect: Expect::None, hit: |c| c.contains("END") || c.contains("BEGIN") },
    Partition { name: "a variable", expect: Expect::None, hit: |c| c.contains("+=") || c.contains("++") },
];

/// `awk` programs that carry state across records.
///
/// The parameter is the RULE LIST and the shape of its expressions. Three
/// rules make a fixed list useless, and all three are invisible until they are
/// wrong:
///
///   AN UNSET VARIABLE IS BOTH "" AND 0. `print t` on an unset `t` prints
///   nothing; `print t+0` prints `0`. One value, two readings, and the
///   `{t+=$2} END {print t+0}` idiom exists precisely to force the second.
///
///   CONCATENATION BINDS LOOSER THAN ARITHMETIC. `print "x" 1+2` is `x3`, and
///   `print "net: "a-d` subtracts before it concatenates. Juxtaposition has no
///   operator to reveal its precedence.
///
///   EVERY MATCHING RULE RUNS, IN ORDER, AND `END` KEEPS THE LAST RECORD.
fn awk_rules_property() -> Vec<String> {
    let nums = "printf '10 5\\n20 7\\n30 x\\n' > t";
    let small = "printf '3 1\\n5 2\\n7 4\\n' > t";
    let mut out: Vec<String> = vec![
        // Accumulation, and the unset value in both readings.
        format!("{nums} && awk '{{t+=$2}} END {{print t}}' t"),
        format!("{nums} && awk '{{t+=$2}} END {{print t+0}}' t"),
        format!("{nums} && awk 'END {{print t}}' t"),
        format!("{nums} && awk 'END {{print t+0}}' t"),
        format!("{nums} && awk 'END {{print \"x\" t \"y\"}}' t"),
        format!("{nums} && awk '{{n++}} END {{print n}}' t"),
        format!("{nums} && awk '{{s+=$1; c++}} END {{print s, c}}' t"),
        // A non-numeric operand contributes zero rather than failing.
        format!("{nums} && awk '{{s+=$2}} END {{print s}}' t"),
        // The observed reporting shapes.
        format!("{small} && awk '{{a+=$1;d+=$2}} END {{print \"+\"a\" -\"d}}' t"),
        format!("{small} && awk '{{a+=$1;d+=$2}} END {{print \"+\"a\" -\"d\"   net: \"a-d}}' t"),
        format!("{small} && awk '{{a+=$1;d+=$2}} END {{print \"added:\",a,\" deleted:\",d}}' t"),
        format!("{nums} && awk '$2>0 {{s+=$2}} END {{print s}}' t"),
        format!("{nums} && awk '{{s+=$1}} END {{print \"TOTAL:\", s}}' t"),
        // Arithmetic, precedence and formatting.
        format!("{nums} && awk 'END {{print 3/2}}' t"),
        format!("{nums} && awk 'END {{print 4/2}}' t"),
        format!("{nums} && awk 'END {{print 1/3}}' t"),
        format!("{nums} && awk '{{a+=$1}} END {{print a/3}}' t"),
        format!("{nums} && awk 'END {{print 2*3+1}}' t"),
        format!("{nums} && awk 'END {{print 10-3-2}}' t"),
        format!("{nums} && awk 'END {{print (2+3)*4}}' t"),
        format!("{nums} && awk 'END {{print 7%3}}' t"),
        format!("{nums} && awk 'END {{print -5+2}}' t"),
        format!("{nums} && awk 'END {{print \"x\" 1+2}}' t"),
        // Rule lists and phases.
        format!("{nums} && awk '{{a=1}} {{b=2}} END {{print a, b}}' t"),
        format!("{nums} && awk 'NR==1{{f=$0}} NR==2{{g=$0}} END{{print f\"|\"g}}' t"),
        format!("{nums} && awk 'END {{print $0}}' t"),
        format!("{nums} && awk 'END {{print NR}}' t"),
        format!("{nums} && awk '{{n=$0}} END{{}}' t"),
        format!("{nums} && awk 'BEGIN {{print \"start\"}} {{print $1}} END {{print \"end\"}}' t"),
        format!("{nums} && awk 'BEGIN {{print 1}}' t"),
        format!("{nums} && awk '/^10/ {{c++}} END {{print c}}' t"),
        format!("{nums} && awk 'NR<=2 {{s+=$1}} END {{print s}}' t"),
        // A separator, stdin, and input shapes.
        "printf 'a:1\\nb:2\\n' > t && awk -F: '{s+=$2} END {print s}' t".to_string(),
        format!("{nums} && cat t | awk '{{t+=$2}} END {{print t}}'"),
        "printf '' > t && awk '{t+=$1} END {print t+0}' t".to_string(),
        "printf '1 2\\n3 4' > t && awk '{s+=$1} END {print s}' t".to_string(),
    ];
    // Generated rule lists: how many rules, which phases, what the actions
    // assign and what the report concatenates all vary.
    let mut rng = Rng(0x0a3b_2c17);
    for _ in 0..32 {
        let input = *rng.pick(&[nums, small]);
        let target = *rng.pick(&["$1", "$2"]);
        let op = *rng.pick(&["+=", "-=", "*="]);
        let guard = match rng.range(0, 2) {
            0 => String::new(),
            1 => "NR<=2 ".to_string(),
            _ => "$1>0 ".to_string(),
        };
        let report = match rng.range(0, 3) {
            0 => "print s".to_string(),
            1 => "print s+0".to_string(),
            2 => format!("print \"total: \"s"),
            _ => "print s, NR".to_string(),
        };
        let extra = if rng.range(0, 1) == 1 { " {n++}" } else { "" };
        out.push(format!(
            "{input} && awk '{guard}{{s{op}{target}}}{extra} END {{{report}}}' t"
        ));
    }
    out
}

/// The program text of a generated case.
fn awk_rules_program(case: &str) -> &str {
    let Some(at) = case.rfind("awk ") else { return "" };
    let rest = &case[at..];
    let Some(open) = rest.find('\'') else { return "" };
    let body = &rest[open + 1..];
    match body.rfind('\'') {
        Some(end) => &body[..end],
        None => "",
    }
}

const AWK_RULES_PARTITIONS: &[Partition] = &[
    Partition { name: "an END phase", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("END") },
    Partition { name: "a BEGIN phase", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("BEGIN") },
    Partition { name: "an empty END block", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("END{}") },
    Partition { name: "compound assignment", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("+=") || p.contains("-=") || p.contains("*=") } },
    Partition { name: "increment", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("++") },
    Partition { name: "plain assignment", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("=$0") || p.contains("a=1") } },
    Partition { name: "an unset variable read as text", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("print t}") || p.contains("t \"y") } },
    Partition { name: "an unset variable read as a number", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("+0") },
    Partition { name: "a non-numeric operand", expect: Expect::AtLeastOne, hit: |c| c.contains("30 x") },
    Partition { name: "division", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains('/') },
    Partition { name: "a non-integral result", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("3/2") || p.contains("1/3") } },
    Partition { name: "multiplication or modulo", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains('*') || p.contains('%') } },
    Partition { name: "parentheses", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("(2+3)") },
    Partition { name: "a unary minus", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("-5+2") },
    Partition { name: "concatenation beside arithmetic", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("\" 1+2") || p.contains("net: \"a-d") } },
    Partition { name: "concatenation", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("\"") },
    Partition { name: "comma groups", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains(", ") || awk_rules_program(c).contains(",a,") },
    Partition { name: "several record rules", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("{a=1} {b=2}") || p.contains("NR==1{f=$0} NR==2") } },
    Partition { name: "a guarded accumulating rule", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("$2>0 {") || p.contains("NR<=2 {") || p.contains("$1>0 {") } },
    Partition { name: "a regex-guarded rule", expect: Expect::AtLeastOne, hit: |c| awk_rules_program(c).contains("/^10/") },
    Partition { name: "END reading the last record", expect: Expect::AtLeastOne, hit: |c| { let p = awk_rules_program(c); p.contains("END {print $0}") || p.contains("END {print NR}") } },
    Partition { name: "a field separator", expect: Expect::AtLeastOne, hit: |c| c.contains("awk -F") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' >") },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("'1 2\\n3 4'") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| awk") },
    // The subsystems this batch deliberately does not build.
    Partition { name: "an array", expect: Expect::None, hit: |c| awk_rules_program(c).contains('[') },
    Partition { name: "control flow", expect: Expect::None, hit: |c| { let p = awk_rules_program(c); p.contains("if") || p.contains("for") || p.contains("while") } },
    Partition { name: "printf", expect: Expect::None, hit: |c| awk_rules_program(c).contains("printf") },
    Partition { name: "a builtin function", expect: Expect::None, hit: |c| { let p = awk_rules_program(c); p.contains("gsub") || p.contains("substr") || p.contains("int(") } },
];

/// `sed` regex addressing over generated address arrangements.
///
/// S-RANGESEARCH. The parameter is the ADDRESSING and its STATE -- how many
/// clauses, which kinds of address they carry, whether they open ranges and
/// where the matches fall relative to each other. Deliberately NOT the regex
/// language: the patterns come from a small fixed vocabulary, because this
/// certificate is about whether a range opens and closes correctly, not about
/// what a bracket expression means. Claiming the latter would be a general
/// regex proof, which the corpus does not ask for and this evidence would not
/// support.
///
/// The rule a fixed list cannot cover is that a range is STATEFUL. Whether a
/// record is selected depends on which earlier record opened the clause and
/// whether a later one closed it, so the same program answers differently on
/// an input with one block and an input with two -- and an implementation that
/// treats the addresses as independent per-line predicates passes the first
/// and fails the second.
fn sed_address_property() -> Vec<String> {
    let two = "printf 'a1\\nSTART\\nb2\\nc3\\nEND\\nd4\\nSTART\\ne5\\nEND\\nf6\\n' > f";
    let one = "printf 'a\\nSTART\\nb\\nEND\\nc\\n' > f";
    let open = "printf 'START\\nb\\nc\\n' > f";
    let none = "printf 'x\\ny\\nz\\n' > f";
    let mut out: Vec<String> = vec![
        // The range, and that it reopens.
        format!("{two} && sed -n '/START/,/END/p' f"),
        format!("{two} && sed -n '/START/,$p' f"),
        format!("{two} && sed '/START/,/END/d' f"),
        format!("{two} && sed '/START/d' f"),
        format!("{two} && sed -n '/START/p' f"),
        format!("{one} && sed -n '/START/,/END/p' f"),
        // Independent state per clause, and one record emitted once per clause.
        format!("{two} && sed -n '/START/,/END/p;/START/,/END/p' f"),
        format!("{two} && sed -n '/START/,/END/p;/d4/p' f"),
        format!("{two} && sed -n '/START/p;/END/p' f"),
        // Mixed address kinds.
        format!("{two} && sed -n '2,/END/p' f"),
        format!("{two} && sed -n '/START/,5p' f"),
        format!("{two} && sed -n '/START/,1p' f"),
        format!("{two} && sed -n '1,/END/p' f"),
        format!("{two} && sed -n '$p' f"),
        format!("{two} && sed -n '2,$p' f"),
        // The end is tested from the record AFTER the start.
        "printf 'a\\nBOTH\\nb\\n' > f && sed -n '/BOTH/,/BOTH/p' f".to_string(),
        // Boundaries.
        format!("{open} && sed -n '/START/,/END/p' f"),
        format!("{open} && sed '/START/,/END/d' f"),
        format!("{none} && sed -n '/START/,/END/p' f"),
        format!("{none} && sed '/START/d' f"),
        "printf '' > f && sed -n '/a/,/b/p' f".to_string(),
        // The terminator belongs to the output.
        "printf 'START\\nb' > f && sed -n '/START/,/END/p' f".to_string(),
        "printf 'a\\nSTART\\nb' > f && sed '/START/d' f".to_string(),
        // Anchors, and the BRE reading of a literal paren.
        "printf 'x\\npub(crate) fn go\\ny\\n' > f && sed -n '/pub(crate) fn/p' f".to_string(),
        "printf 'x\\npub(crate) fn go\\ny\\n' > f && sed -n '/^pub/p' f".to_string(),
        "printf 'x\\npub(crate) fn go\\ny\\n' > f && sed -n '/go$/p' f".to_string(),
        // stdin.
        format!("{two} && cat f | sed -n '/START/,/END/p'"),
        format!("{two} && cat f | sed '/START/,/END/d'"),
    ];
    // Generated arrangements: how many blocks the input has, which address
    // kinds the clause carries, and whether a second clause overlaps it.
    let mut rng = Rng(0x0a44_6e55);
    for _ in 0..32 {
        let blocks = rng.range(0, 2);
        let mut body = String::from("head\\n");
        for index in 0..blocks {
            body.push_str("START\\n");
            for inner in 0..rng.range(1, 2) {
                body.push_str(&format!("m{index}{inner}\\n"));
            }
            // Half the blocks close; the rest run on.
            if rng.range(0, 1) == 1 {
                body.push_str("END\\n");
            }
        }
        body.push_str("tail\\n");
        // Every clause must carry at least ONE address this variant exists
        // for. A numeric start with a numeric end is a LINE RANGE and a bare
        // numeric address is a DeleteLine -- different validated shapes, with
        // their own certificates, so a case landing there would be evidence
        // about something else.
        let pattern = *rng.pick(&["/START/", "/m0/"]);
        let either = *rng.pick(&["/START/", "/m0/", "2", "1"]);
        let clause = match rng.range(0, 3) {
            0 => format!("{either},/END/"),
            1 => format!("{either},$"),
            2 => format!("{pattern},4"),
            _ => pattern.to_string(),
        };
        let (flag, action) = if rng.range(0, 1) == 1 { ("-n ", "p") } else { ("", "d") };
        let second = if rng.range(0, 2) == 0 { ";/tail/".to_string() + action } else { String::new() };
        out.push(format!("printf '{body}' > f && sed {flag}'{clause}{action}{second}' f"));
    }
    out
}

/// The program text of a generated case.
fn sed_address_program(case: &str) -> &str {
    let Some(at) = case.rfind("sed ") else { return "" };
    let rest = &case[at..];
    let Some(open) = rest.find('\'') else { return "" };
    let body = &rest[open + 1..];
    match body.find('\'') {
        Some(end) => &body[..end],
        None => "",
    }
}

/// How many top-level clauses a generated case carries.
fn sed_address_clauses(case: &str) -> usize {
    sed_address_program(case).split(';').filter(|c| !c.trim().is_empty()).count()
}

const SED_ADDRESS_PARTITIONS: &[Partition] = &[
    Partition { name: "a regex start address", expect: Expect::AtLeastOne, hit: |c| sed_address_program(c).starts_with('/') },
    Partition { name: "a numeric start address", expect: Expect::AtLeastOne, hit: |c| sed_address_program(c).starts_with(|ch: char| ch.is_ascii_digit()) },
    Partition { name: "a regex end address", expect: Expect::AtLeastOne, hit: |c| { let p = sed_address_program(c); p.contains(",/") } },
    Partition { name: "a numeric end address", expect: Expect::AtLeastOne, hit: |c| { let p = sed_address_program(c); p.contains(",1") || p.contains(",4") || p.contains(",5") } },
    Partition { name: "the last-line address", expect: Expect::AtLeastOne, hit: |c| sed_address_program(c).contains('$') },
    Partition { name: "a single address, no range", expect: Expect::AtLeastOne, hit: |c| !sed_address_program(c).contains(',') },
    Partition { name: "two clauses", expect: Expect::AtLeastOne, hit: |c| sed_address_clauses(c) >= 2 },
    Partition { name: "two clauses that overlap", expect: Expect::AtLeastOne, hit: |c| c.contains("/START/,/END/p;/START/,/END/p") },
    Partition { name: "the print action", expect: Expect::AtLeastOne, hit: |c| sed_address_program(c).contains('p') },
    Partition { name: "the delete action", expect: Expect::AtLeastOne, hit: |c| sed_address_program(c).ends_with('d') },
    Partition { name: "an input with two blocks", expect: Expect::AtLeastOne, hit: |c| c.matches("START").count() >= 3 },
    Partition { name: "an input with one block", expect: Expect::AtLeastOne, hit: |c| c.matches("START").count() == 2 },
    Partition { name: "a range left open at end of input", expect: Expect::AtLeastOne, hit: |c| c.contains("'START\\nb' >") || c.contains("'START\\nb\\nc\\n'") },
    Partition { name: "no start match at all", expect: Expect::AtLeastOne, hit: |c| c.contains("'x\\ny\\nz\\n'") },
    Partition { name: "start and end on the same record", expect: Expect::AtLeastOne, hit: |c| c.contains("BOTH") },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' >") },
    Partition { name: "unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains("b' > f") },
    Partition { name: "an anchored address", expect: Expect::AtLeastOne, hit: |c| { let p = sed_address_program(c); p.contains("/^") || p.contains("$/") } },
    Partition { name: "a literal paren, which BRE does not group", expect: Expect::AtLeastOne, hit: |c| c.contains("pub(crate)") },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| sed") },
    // The forms this batch deliberately does not read.
    Partition { name: "a relative address", expect: Expect::None, hit: |c| sed_address_program(c).contains(",+") },
    Partition { name: "a substitution", expect: Expect::None, hit: |c| sed_address_program(c).contains("s/") },
    Partition { name: "a block", expect: Expect::None, hit: |c| sed_address_program(c).contains('{') },
];

/// `wc` over two or more operands.
///
/// M-MULTIOPERAND. The parameter is the OPERAND LIST -- how many there are,
/// what they are worth, and which of them fail -- and a fixed list cannot cover
/// it because the FIELD WIDTH is computed from all of them at once:
///
///     6 + 2   bytes  ->  width 1     `3 three.txt`
///     0 + 10  bytes  ->  width 2     ` 0 empty.txt`
///     901+201 bytes  ->  width 4     `   1 k1.txt`
///
/// so the padding on every line depends on operands that line never mentions.
/// A domain of same-sized files would agree with a wrong implementation on all
/// of them.
///
/// The failure rules are the other half, and they are not `cat`'s: the run
/// CONTINUES past a bad operand, the bad operand contributes nothing to the
/// total, a DIRECTORY contributes a line of zeroes anyway, and the total is
/// printed whenever more than one operand was named -- even when every one of
/// them failed.
fn wc_multi_property() -> Vec<String> {
    let seed = "printf 'a\\nb\\nc\\n' > three && printf 'x\\n' > one && printf '' > empty \
                && printf 'no-newline' > nonl && mkdir -p d";
    let mut out: Vec<String> = vec![
        format!("{seed} && wc -l three one"),
        format!("{seed} && wc -l three one empty"),
        format!("{seed} && wc -l three one empty nonl"),
        format!("{seed} && wc three one"),
        format!("{seed} && wc -c -l three one"),
        format!("{seed} && wc -w three one"),
        format!("{seed} && wc -c three one"),
        // Width is decided by the SUM, so an empty file beside a long one
        // pads both.
        format!("{seed} && wc -l empty nonl"),
        format!("{seed} && wc -l nonl three"),
        format!("{seed} && wc -l three three"),
        // Failures: continuation, exclusion from the total, exit status.
        format!("{seed} && wc -l three nope one"),
        format!("{seed} && wc -l nope one"),
        format!("{seed} && wc -l no1 no2"),
        format!("{seed} && wc three nope"),
        // A directory prints zeroes beside its diagnostic and forces the
        // fallback width.
        format!("{seed} && wc -l three d one"),
        format!("{seed} && wc three d"),
        format!("{seed} && wc -c three d"),
    ];
    // Generated operand lists: how many, how large, and how many fail all vary
    // together, which is what moves the width and the total at once.
    let mut rng = Rng(0x0c0a_7ec7);
    for _ in 0..34 {
        let count = rng.range(2, 4);
        let mut build = String::new();
        let mut names = Vec::new();
        for index in 0..count {
            let name = format!("f{index}");
            let lines = rng.range(0, 3);
            let filler = "y".repeat(rng.range(1, 40));
            let mut body = String::new();
            for _ in 0..lines {
                body.push_str(&filler);
                body.push_str("\\n");
            }
            build.push_str(&format!("printf '{body}' > {name} && "));
            names.push(name);
        }
        // Sometimes name an operand that does not exist, and sometimes a
        // directory: the two fail differently and the output says so.
        match rng.range(0, 3) {
            0 => names.push("missing".to_string()),
            1 => {
                build.push_str("mkdir -p dd && ");
                names.push("dd".to_string());
            }
            _ => {}
        }
        let flags = ["-l", "-w", "-c", "", "-l -c", "-l -w"][rng.range(0, 5)];
        out.push(format!("{build}wc {flags} {}", names.join(" ")));
    }
    out
}

/// The operands of a generated case.
fn wc_multi_operands(case: &str) -> Vec<&str> {
    let Some(at) = case.rfind("wc ") else { return Vec::new() };
    case[at + 3..]
        .split_whitespace()
        .filter(|word| !word.starts_with('-'))
        .collect()
}

const WC_MULTI_PARTITIONS: &[Partition] = &[
    Partition { name: "two operands", expect: Expect::AtLeastOne, hit: |c| wc_multi_operands(c).len() == 2 },
    Partition { name: "three or more operands", expect: Expect::AtLeastOne, hit: |c| wc_multi_operands(c).len() >= 3 },
    Partition { name: "the default count set", expect: Expect::AtLeastOne, hit: |c| { let Some(at) = c.rfind("wc ") else { return false }; !c[at + 3..].trim_start().starts_with('-') } },
    Partition { name: "one count flag", expect: Expect::AtLeastOne, hit: |c| c.contains("wc -l ") || c.contains("wc -w ") || c.contains("wc -c ") },
    Partition { name: "two count flags", expect: Expect::AtLeastOne, hit: |c| c.contains("-c -l") || c.contains("-l -c") || c.contains("-l -w") },
    Partition { name: "an empty operand", expect: Expect::AtLeastOne, hit: |c| c.contains(" empty") },
    Partition { name: "an unterminated final line", expect: Expect::AtLeastOne, hit: |c| c.contains(" nonl") },
    Partition { name: "the same operand twice", expect: Expect::AtLeastOne, hit: |c| c.contains("wc -l three three") },
    Partition { name: "a missing operand", expect: Expect::AtLeastOne, hit: |c| c.contains("nope") || c.contains("missing") || c.contains("no1") },
    Partition { name: "every operand missing", expect: Expect::AtLeastOne, hit: |c| c.contains("no1 no2") },
    Partition { name: "a directory operand", expect: Expect::AtLeastOne, hit: |c| c.contains(" d") && (c.contains("mkdir -p d") || c.contains("mkdir -p dd")) },
    Partition { name: "operands of differing size", expect: Expect::AtLeastOne, hit: |c| c.contains("nonl three") || c.contains("empty nonl") },
    // A single operand is the OTHER contract, with its own certificate.
    Partition { name: "a single operand", expect: Expect::None, hit: |c| wc_multi_operands(c).len() < 2 },
    Partition { name: "stdin", expect: Expect::None, hit: |c| c.contains("| wc") },
];

// --- find expression + time-window certificates -----------------------------

/// The tree every find-expression case searches. Two pruned directories and a
/// nested one, so prune idioms have something real to suppress.
const FIND_TREE: &str = "mkdir -p vend sub/deep; printf '' > x.rs; printf '' > y.toml; \
     printf '' > sub/c.rs; printf '' > sub/deep.txt; printf '' > vend/z.rs";

fn find_expression_property() -> Vec<String> {
    let mut out: Vec<String> = vec![
        // Implicit print wraps the WHOLE alternation.
        format!("{FIND_TREE}; find . -name '*.rs' -o -name '*.toml' | sort"),
        // The precedence trap: AND binds tighter than OR.
        format!("{FIND_TREE}; find . -type f -name '*.rs' -o -name '*.toml' | sort"),
        format!("{FIND_TREE}; find . -type f ! -name '*.rs' | sort"),
        format!("{FIND_TREE}; find . -type f -not -name '*.rs' | sort"),
        // The canonical exclusion idiom.
        format!("{FIND_TREE}; find . -path ./vend -prune -o -type f -print | sort"),
        // A prune at the START point still prints it (implicit print).
        format!("{FIND_TREE}; find ./vend -prune"),
        format!("{FIND_TREE}; find . -name '*.toml' -a -type f | sort"),
        format!("{FIND_TREE}; find . -name '*.toml' -and -type f | sort"),
        // Groups override precedence (quoted parens survive every tokenizer).
        format!("{FIND_TREE}; find . '(' -name '*.rs' -o -name '*.toml' ')' -type f | sort"),
        format!(
            "{FIND_TREE}; find . '(' -path './vend' -o -path './sub/deep' ')' \
             -prune -o -type f -print | sort"
        ),
        // Print placement: an action in ONE branch prints only that branch.
        format!("{FIND_TREE}; find . -type f -name '*.rs' -print -o -name '*.toml' | sort"),
        format!("{FIND_TREE}; find . ! ! -name '*.txt' | sort"),
        // A global option may sit late; the last one wins.
        format!("{FIND_TREE}; find . -maxdepth 2 -name '*.rs' -o -maxdepth 1 -name '*.toml' | sort"),
        // Multiple start points under composition.
        format!(
            "mkdir -p a b; printf '' > a/f.json; printf '' > b/g.json; printf '' > h.yaml; \
             find a b -name '*.json' -o -path b -prune | sort"
        ),
        // Exit status of a composed form with no matches.
        format!("{FIND_TREE}; find . -name zzz -o -name yyy; echo exit=$?"),
    ];
    // Systematic enumeration over ordered pattern pairs: every generated
    // case is distinct by construction (the evidence guard rejects a domain
    // that mostly repeats itself), and the shape cycles so each composition
    // family is exercised across different patterns.
    let patterns = ["*.rs", "*.toml", "*.txt", "z*", "*deep*"];
    let mut index = 0usize;
    for left in patterns {
        for right in patterns {
            // The plain alternation of the first pair IS fixed boundary case
            // one; skip that one duplicate.
            if index % 5 == 0 && left == "*.rs" && right == "*.toml" {
                index += 1;
                continue;
            }
            let expr = match index % 5 {
                0 => format!("find . -name '{left}' -o -name '{right}'"),
                1 => format!("find . -type f ! -name '{left}'"),
                2 => format!("find . -not -path './sub/*' -o -name '{left}'"),
                3 => {
                    format!(
                        "find . '(' -name '{left}' -o -name '{right}' ')' -prune \
                         -o -type f -print"
                    )
                }
                _ => {
                    format!(
                        "find . '(' -path ./vend -o -name '{left}' ')' \
                         -prune -o ! -name '{right}'"
                    )
                }
            };
            out.push(format!("{FIND_TREE}; {expr} | sort"));
            index += 1;
        }
    }
    out
}

const FIND_EXPRESSION_PARTITIONS: &[Partition] = &[
    Partition { name: "an alternation", expect: Expect::AtLeastOne, hit: |c| c.contains(" -o ") },
    Partition { name: "a negation", expect: Expect::AtLeastOne, hit: |c| c.contains(" ! ") || c.contains(" -not ") },
    Partition { name: "an explicit AND", expect: Expect::AtLeastOne, hit: |c| c.contains(" -a ") || c.contains(" -and ") },
    Partition { name: "a parenthesized group", expect: Expect::AtLeastOne, hit: |c| c.contains(" '(' ") },
    Partition { name: "prune controls traversal", expect: Expect::AtLeastOne, hit: |c| c.contains("-prune") },
    Partition {
        name: "the AND-binds-tighter precedence trap",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-type f -name") && c.contains(" -o "),
    },
    Partition {
        name: "print in one branch only",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-print -o"),
    },
    Partition {
        name: "implicit print over the whole expression",
        expect: Expect::AtLeastOne,
        hit: |c| {
            let invocation = c.rfind("find ").map(|at| &c[at..]).unwrap_or("");
            invocation.contains(" -o ") && !invocation.contains("-print")
        },
    },
    Partition {
        name: "more than one start point",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("find a b "),
    },
    Partition {
        name: "a late global maxdepth",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-o -maxdepth"),
    },
    Partition { name: "double negation", expect: Expect::AtLeastOne, hit: |c| c.contains("! !") },
    Partition {
        name: "exit status reported",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("echo exit=$?"),
    },
    Partition { name: "stdin", expect: Expect::None, hit: |c| c.contains("| find") },
    Partition {
        name: "execution side effects",
        expect: Expect::None,
        hit: |c| c.contains("-exec") || c.contains("-delete"),
    },
];

/// Files stamped to exact seconds on both sides of each boundary, so strict
/// inequality is observable without trusting the clock.
const FIND_STAMPS: &str = "touch -t 202608040000 old.txt; touch -t 202608041320 mid.txt; \
     touch -t 202608041321 late.txt; touch fresh.txt; mkdir d; printf 'x' > d/inner.txt";

fn find_time_window_property() -> Vec<String> {
    let mut out: Vec<String> = vec![
        // Date-only means local midnight; strictly newer wins.
        format!("{FIND_STAMPS}; find . -name '*.txt' -newermt 2026-08-04 | sort"),
        // Minute precision: mid.txt sits EXACTLY at this second -- excluded.
        format!("{FIND_STAMPS}; find . -name '*.txt' -newermt '2026-08-04 13:20' | sort"),
        format!("{FIND_STAMPS}; find . -name '*.txt' -newermt '2026-08-04 13:20:00' | sort"),
        // An empty future window and a window covering everything stamped.
        format!("{FIND_STAMPS}; find . -newermt 2030-01-01"),
        format!("{FIND_STAMPS}; find . -newermt 2000-01-01 | sort"),
        // Minute windows: within, beyond, and the exact-window arithmetic.
        format!("{FIND_STAMPS}; find . -maxdepth 1 -name fresh.txt -mmin -1 | sort"),
        format!("{FIND_STAMPS}; find . -maxdepth 1 -name fresh.txt -mmin +0 | sort"),
        format!("{FIND_STAMPS}; find . -maxdepth 1 -name old.txt -mmin +30 | sort"),
        // Directories carry mtimes too.
        format!("{FIND_STAMPS}; find . -type d -newermt '2026-08-04 12:00' | sort"),
        // Time combined with composition.
        format!("{FIND_STAMPS}; find . -name '*.txt' -newermt 2026-08-04 ! -name 'old*' | sort"),
    ];
    // Every date form x time form x polarity: 18 distinct thresholds by
    // construction, covering past boundaries, the stamp boundary itself,
    // and future windows that select nothing.
    let dates = ["2026-06-01", "2026-08-04", "2026-09-15"];
    let times = ["", " 09:00", " 18:30"];
    for date in dates {
        for time in times {
            let stamp = if time.is_empty() { date.to_string() } else { format!("{date}{time}") };
            for negated in ["", "! "] {
                out.push(format!(
                    "{FIND_STAMPS}; find . -name '*.txt' {negated}-newermt '{stamp}' | sort"
                ));
            }
        }
    }
    // The minute arithmetic across every comparison sign at the boundaries
    // that distinguish seconds-based from truncated-minute semantics.
    for n in ["0", "1", "2"] {
        for sign in ["-", "+", ""] {
            out.push(format!(
                "{FIND_STAMPS}; find . -maxdepth 1 -name fresh.txt -mmin {sign}{n} | sort"
            ));
            out.push(format!(
                "{FIND_STAMPS}; find . -maxdepth 1 -name old.txt -mmin {sign}{n} | sort"
            ));
        }
    }
    // Time inside composition: negation, alternation with a name test, and a
    // pruned exclusion around a time window.
    for stamp in ["2026-08-04", "'2026-08-04 13:20'"] {
        out.push(format!(
            "{FIND_STAMPS}; find . -name '*.txt' ! -newermt {stamp} | sort"
        ));
        out.push(format!(
            "{FIND_STAMPS}; find . '(' -name 'old*' -o -name 'mid*' ')' \
             -newermt {stamp} -print | sort"
        ));
        out.push(format!(
            "{FIND_STAMPS}; find . -path ./d -prune -o -newermt {stamp} -print | sort"
        ));
    }
    out
}

const FIND_TIME_PARTITIONS: &[Partition] = &[
    Partition {
        name: "a date-only threshold",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-newermt 20"),
    },
    Partition {
        name: "a date-and-time threshold",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-newermt '"),
    },
    Partition {
        name: "the strict boundary at an exact stamp",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("'2026-08-04 13:20"),
    },
    Partition {
        name: "a threshold selecting nothing",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("2030-01-01"),
    },
    Partition {
        name: "minutes within the window",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-mmin -"),
    },
    Partition {
        name: "minutes beyond the window",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("-mmin +"),
    },
    Partition {
        name: "time combined with composition",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("! ") && c.contains("-newermt"),
    },
    Partition { name: "stdin", expect: Expect::None, hit: |c| c.contains("| find") },
    Partition {
        name: "execution side effects",
        expect: Expect::None,
        hit: |c| c.contains("-exec") || c.contains("-delete"),
    },
];

/// Every semantic value the range endpoints can take against an input.
///
/// The partitions are derived from the case's OWN STRUCTURE -- the input it
/// builds and the endpoints it asks for -- not from marker comments. An earlier
/// draft tagged cases with `# no-trailing`, which became two extra argv words,
/// turned every tagged case into a multi-operand `sed`, and silently dropped it
/// out of the certificate's own predicate.
const SED_RANGE_PARTITIONS: &[Partition] = &[
    Partition { name: "N == M (single line)", expect: Expect::AtLeastOne, hit: |c| endpoints_are(c, |n, m| n == m) },
    Partition { name: "N < M (proper range)", expect: Expect::AtLeastOne, hit: |c| endpoints_are(c, |n, m| n < m) },
    Partition { name: "N > M (reversed)", expect: Expect::AtLeastOne, hit: |c| endpoints_are(c, |n, m| n > m) },
    Partition { name: "first line included", expect: Expect::AtLeastOne, hit: |c| endpoints_are(c, |n, _| n == 1) },
    Partition {
        name: "M beyond the input's last line",
        expect: Expect::AtLeastOne,
        hit: |c| range_vs_input(c, |n, m, lines| n <= lines && m > lines),
    },
    Partition {
        name: "N beyond the input's last line",
        expect: Expect::AtLeastOne,
        hit: |c| range_vs_input(c, |n, _, lines| n > lines),
    },
    Partition { name: "empty input", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' ") },
    Partition {
        name: "input without a trailing newline",
        expect: Expect::AtLeastOne,
        hit: |c| input_unterminated(c),
    },
    Partition {
        name: "range ends ON an unterminated final line",
        expect: Expect::AtLeastOne,
        hit: |c| input_unterminated(c) && range_vs_input(c, |n, m, lines| n <= lines && m >= lines),
    },
    Partition { name: "large endpoints (>= 10000)", expect: Expect::AtLeastOne, hit: |c| endpoints_are(c, |n, m| n >= 10_000 || m >= 10_000) },
    Partition { name: "stdin by pipe", expect: Expect::AtLeastOne, hit: |c| c.contains("| sed -n") },
    Partition { name: "file operand", expect: Expect::AtLeastOne, hit: |c| c.contains("p' f") },
    Partition { name: "whitespace inside the address", expect: Expect::AtLeastOne, hit: |c| c.contains(", ") || c.contains(" ,") || c.contains(" p'") },
    // Line address 0 is an error in the reference and Flint refuses it, so the
    // domain must NOT contain it: a certificate may not ship a case it knows
    // diverges, nor claim ground it declines to stand on.
    Partition { name: "line address 0", expect: Expect::None, hit: |c| c.contains("'0,") || c.contains(",0p'") },
];

/// The `N,M` a generated case asks for.
fn range_endpoints(case: &str) -> Option<(usize, usize)> {
    let at = case.find("sed -n '")? + "sed -n '".len();
    let rest = &case[at..];
    let close = rest.find("p'")?;
    let (n, m) = rest[..close].split_once(',')?;
    Some((n.trim().parse().ok()?, m.trim().parse().ok()?))
}

/// The `printf '...'` payload a generated case writes, if it uses one.
fn printf_payload(case: &str) -> Option<&str> {
    let at = case.find("printf '")? + "printf '".len();
    let rest = &case[at..];
    Some(&rest[..rest.find('\'')?])
}

/// How many lines the case's input actually has.
fn input_lines(case: &str) -> Option<usize> {
    if case.contains("seq 1 12000") {
        return Some(12_000);
    }
    let payload = printf_payload(case)?;
    if payload.is_empty() {
        return Some(0);
    }
    let separators = payload.matches("\\n").count();
    // A trailing `\n` terminates the last line rather than starting a new one.
    Some(if payload.ends_with("\\n") { separators } else { separators + 1 })
}

/// Whether the case's input lacks a final newline.
fn input_unterminated(case: &str) -> bool {
    printf_payload(case).is_some_and(|p| !p.is_empty() && !p.ends_with("\\n"))
}

fn endpoints_are(case: &str, test: fn(usize, usize) -> bool) -> bool {
    range_endpoints(case).is_some_and(|(n, m)| test(n, m))
}

fn range_vs_input(case: &str, test: fn(usize, usize, usize) -> bool) -> bool {
    match (range_endpoints(case), input_lines(case)) {
        (Some((n, m)), Some(lines)) => test(n, m, lines),
        _ => false,
    }
}

/// `sed -n 'N,Mp'` over a generated domain of endpoints and input shapes.
///
/// G1. The corpus asks for this 2,731 times with endpoints from `1,6` to
/// `23890,23990`, and the classification key drops the endpoints -- so proving
/// a handful of concrete ranges would be a matrix wearing the word "property".
/// The domain below varies BOTH endpoints against BOTH input shapes.
fn sed_range_property() -> Vec<String> {
    let five = "l1\\nl2\\nl3\\nl4\\nl5\\n";
    let mut out: Vec<String> = vec![
        "printf '' > f && sed -n '1,3p' f".to_string(),
        "printf 'a\\nb\\nc' > f && sed -n '1,3p' f".to_string(),
        "printf 'a\\nb\\nc' > f && sed -n '1,2p' f".to_string(),
        "printf 'a\\nb\\nc' > f && sed -n '3,3p' f".to_string(),
        format!("printf '{five}' > f && sed -n '4,99p' f"),
        format!("printf '{five}' > f && sed -n '9,99p' f"),
        format!("printf '{five}' > f && sed -n '23890,23990p' f"),
        format!("printf '{five}' > f && sed -n '4,2p' f"),
        format!("printf '{five}' > f && sed -n '3,3p' f"),
        format!("printf '{five}' > f && sed -n '1,5p' f"),
        format!("printf '{five}' > f && sed -n '1, 3p' f"),
        format!("printf '{five}' > f && sed -n '1 ,3p' f"),
        format!("printf '{five}' > f && sed -n '1,3 p' f"),
        format!("printf '{five}' | sed -n '2,4p'"),
        "printf 'a\\nb\\nc' | sed -n '1,3p'".to_string(),
        "printf '' | sed -n '1,3p'".to_string(),
    ];
    // Generated: endpoints swept against inputs of varying length, half of them
    // without a trailing newline. Endpoints may exceed the line count and may
    // invert, because both are values the corpus can produce.
    let mut rng = Rng(0x5ed0_0a11);
    for _ in 0..40 {
        let count = rng.range(1, 8);
        let body: Vec<String> = (1..=count).map(|i| format!("L{i}")).collect();
        let terminator = if rng.range(0, 1) == 1 { "\\n" } else { "" };
        let start = rng.range(1, count + 3);
        let end = rng.range(1, count + 3);
        out.push(format!(
            "printf '{}{terminator}' > f && sed -n '{start},{end}p' f",
            body.join("\\n"),
        ));
    }
    // Large endpoints against a large input: the observed forms are real
    // source-file line numbers, not toy ones.
    for (start, end) in [(10_000usize, 10_004usize), (11_998usize, 12_003usize)] {
        out.push(format!("seq 1 12000 > f && sed -n '{start},{end}p' f"));
    }
    out
}

const CAT_PARTITIONS: &[Partition] = &[
    Partition { name: "empty file", expect: Expect::AtLeastOne, hit: |c| c.contains("printf '' > f") },
    Partition {
        name: "no trailing newline",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("no trailing newline") || (c.contains("' > f") && !c.contains("\\n' > f")),
    },
    Partition {
        name: "trailing newline",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("\\n' > f"),
    },
    Partition { name: "blank lines", expect: Expect::AtLeastOne, hit: |c| c.contains("\\n\\n") },
    Partition { name: "carriage returns", expect: Expect::AtLeastOne, hit: |c| c.contains("\\r") },
    Partition { name: "long line (>=2000 chars)", expect: Expect::AtLeastOne, hit: |c| c.len() >= 2000 },
    Partition { name: "multiple operands", expect: Expect::AtLeastOne, hit: |c| c.contains("cat f g") },
    Partition { name: "nested path operand", expect: Expect::AtLeastOne, hit: |c| c.contains("cat sub/f") },
    Partition { name: "missing path", expect: Expect::AtLeastOne, hit: |c| c.contains("cat missing.txt") },
    Partition {
        name: "directory operand",
        expect: Expect::AtLeastOne,
        hit: |c| c.contains("cat d"),
    },
    Partition {
        name: "flags (out of scope: no flag is implemented)",
        expect: Expect::None,
        hit: |c| c.contains("cat -"),
    },
];

/// Argument count of a generated `echo` case.
fn echo_arity(case: &str) -> usize {
    case.split_whitespace().count().saturating_sub(1)
}

/// Every certificate in force.
pub const CERTIFICATES: &[Certificate] = &[
    Certificate {
        id: "echo-literal-arguments",
        parameters: "argument content and count",
        evidence: Evidence::Property {
            domain: "argument vectors of arity 0-6 over a safe alphabet, plus the empty \
                     list, empty and whitespace-only arguments, a 1000-character argument, \
                     multi-byte text, and repeated internal whitespace",
            invariant: "prints its arguments joined by single spaces, followed by a newline",
            partitions: ECHO_PARTITIONS,
            generate: echo_property,
        },
        // `echo` reads no runtime state, so there is no axis to cover.
        state_axes: &[],
        applies: echo_literal,
    },
    Certificate {
        id: "sed-line-range",
        parameters: "range endpoints N and M, and the input shape they select against",
        evidence: Evidence::Property {
            domain: "generated (N, M) endpoint pairs against inputs of 1-8 lines, half \
                     without a trailing newline, plus empty input, ranges ending on an \
                     unterminated final line, ranges past the end, wholly-past ranges, \
                     reversed ranges, whitespace variants, pipe and file input, and large \
                     endpoints up to 23,890..23,990 against a 12,000-line input",
            invariant: "emits input lines N through M inclusive, 1-based, each carrying the \
                        line terminator it had in the input",
            partitions: SED_RANGE_PARTITIONS,
            generate: sed_range_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                // Empty, unterminated, and terminated -- the three shapes a
                // range can select against.
                coverage: StateCoverage::Generalized {
                    witnesses: &[
                        "printf '' > f",
                        "printf 'a\\nb\\nc' > f",
                        "l1\\nl2\\nl3\\nl4\\nl5\\n",
                    ],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized {
                    witnesses: &["p' f", "| sed -n"],
                },
            },
            StateAxis {
                name: "operand-type",
                // A range never reads a directory: `read_one_input` reports the
                // operand failure before the program runs, and that path is
                // already covered by the shared operand-failure evidence.
                coverage: StateCoverage::Generalized {
                    witnesses: &["p' f", "| sed -n"],
                },
            },
        ],
        applies: sed_line_range,
    },
    Certificate {
        id: "awk-line-range",
        parameters: "NR-comparison shape and its endpoints, against the input they select from",
        evidence: Evidence::Property {
            domain: "generated (N, M) endpoint pairs against inputs of 1-8 lines, half                      without a trailing newline, plus empty input, ranges past the end,                      wholly-past ranges, reversed ranges, both operand orders, `NR==N`,                      open-ended `NR>N` and `NR<N`, explicit `{print}` and `{print $0}`                      actions, pipe and file input, and large endpoints against a                      12,000-line input",
            invariant: "emits input lines start..=end, 1-based, each terminated by a                         newline whether or not the input's last line carried one",
            partitions: AWK_RANGE_PARTITIONS,
            generate: awk_range_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &[
                        "printf '' > f",
                        "printf 'a\\nb\\nc' > f",
                        "l1\\nl2\\nl3\\nl4\\nl5\\n",
                    ],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| awk"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| awk"] },
            },
        ],
        applies: awk_line_range_applies,
    },
    Certificate {
        id: "grep-context-window",
        parameters: "before and after context counts, and the match layout they select against",
        evidence: Evidence::Property {
            domain: "generated (before, after) pairs from 0 to 7 swept independently against a \
                     12-line file with matches 3 lines apart, plus counts of 12/20/25, counts \
                     beyond the input, matches on the first and last line, no match, empty \
                     input, input without a trailing newline, pipe and file input, attached \
                     and separated numeric spellings, and -n / -i / -v / -c",
            invariant: "emits every line within `before` lines above and `after` lines below a \
                        match, each line exactly once, with `--` between disjoint groups and a \
                        `-` separator where a matching line would carry `:`",
            partitions: GREP_CONTEXT_PARTITIONS,
            generate: grep_context_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > f", "a\\nM\\nb", "L1\\nL2\\nM1"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["M f", "| grep"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["M f", "| grep"] },
            },
        ],
        applies: grep_context_applies,
    },
    Certificate {
        id: "grep-path-filter",
        parameters: "include patterns, and which candidates they select",
        evidence: Evidence::Property {
            domain: "generated include pattern sets over a fixed nested tree of four \
                     extensions, varying filter count and the overlap between the filter and \
                     the content match, plus literal patterns, a character class, a \
                     single-character wildcard, a case-mismatched pattern, an explicitly \
                     named operand, no-candidate filters, several search roots, and \
                     combinations with -n, -i, -E and context",
            invariant: "searches exactly the candidates whose BASENAME matches at least one \
                        include, and every candidate when no include is given",
            partitions: GREP_FILTER_PARTITIONS,
            generate: grep_filter_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf 'hit\\n' > a.rs", "printf 'nope\\n' > src/g.rs"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &[" .", " a.rs"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &[" .", " a.rs"] },
            },
        ],
        applies: grep_filter_applies,
    },
    Certificate {
        id: "grep-only-matching",
        parameters: "match layout on a line, and the dialect the pattern is read in",
        evidence: Evidence::Property {
            domain: "generated lines assembled from the needle and filler so match count, \
                     position, adjacency and length all vary, plus no-match lines, empty \
                     input, an unterminated final line, zero-length-capable patterns, \
                     differing match lengths, BRE / ERE / fixed dialects, case-insensitive \
                     matching, inverted selection, -n / -c / -l, and both input modes",
            invariant: "emits every non-empty match on a selected line, left to right and \
                        non-overlapping, one per output line, each carrying the prefixes the \
                        invocation asked for",
            partitions: GREP_ONLY_PARTITIONS,
            generate: grep_only_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > f", "abc abc' > f", "nothing\\n"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &[" abc f", "| grep"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &[" abc f", "| grep"] },
            },
        ],
        applies: grep_only_applies,
    },
    Certificate {
        id: "grep-binary-as-text",
        parameters: "whether the input contains a NUL byte, and where relative to the match",
        evidence: Evidence::Property {
            domain: "generated inputs assembled from the needle, filler and a NUL cell so \
                     the NUL's position relative to the match, the number of matching lines \
                     and the presence of a match all vary, plus ordinary text with no \
                     NUL at all, empty and unterminated inputs, -n / -c / -l / -o / -v, \
                     context windows, the ERE and case-insensitive dialects, recursive and \
                     filtered searches, several operands and both input modes",
            invariant: "NUL-bearing input is read as ordinary lines, and every other \
                        option -- prefixes, counts, names, spans, context, recursion, \
                        inversion -- behaves exactly as it does on text; the contract this \
                        overrides is held by the differential fixtures, which run the same \
                        inputs without the flag",
            partitions: GREP_BINARY_PARTITIONS,
            generate: grep_binary_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > f", "beta' > f", "zzz"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &[" beta f", "| grep"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &[" beta f", "| grep", "grep -ra"] },
            },
        ],
        applies: grep_binary_applies,
    },
    Certificate {
        id: "sed-line-selection",
        parameters: "the number of selection clauses, their endpoints, their order, and how they overlap",
        evidence: Evidence::Property {
            domain: "generated clause lists of two to four clauses whose endpoints, order \
                     and overlap all vary, including single-line, forward, reversed and \
                     past-the-end clauses, over a twelve-line file, a three-line file whose \
                     last line has no terminator, a file with an empty line, empty input and \
                     both input modes, plus the separator forms the reference tolerates",
            invariant: "emits, for each input line in order, one copy per clause that selects \
                        it -- so output follows the INPUT rather than the program, and a line \
                        two clauses select appears twice -- and drops the trailing newline \
                        only on the last emission of an unterminated final line",
            partitions: SED_SELECTION_PARTITIONS,
            generate: sed_selection_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > f", "L3' > f", "'a\\n\\nc\\n'"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| sed"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| sed"] },
            },
        ],
        applies: sed_selection_applies,
    },
    Certificate {
        id: "sed-substitution-chain",
        parameters: "the delimiter, the flag set, and the number and order of the commands",
        evidence: Evidence::Property {
            domain: "generated chains of two to four `s` commands over five delimiters and \
                     the g / i flag combinations, half of whose later commands consume what \
                     an earlier one produced, plus commands that match nothing, regex \
                     metacharacters in the pattern, the delimiter appearing inside a \
                     replacement, the separator forms the reference tolerates, an \
                     unterminated final line, in-place writing and both input modes",
            invariant: "applies each command to the pattern space in program order, each \
                        seeing what the one before it produced, with the delimiter read as \
                        data rather than syntax",
            partitions: SED_CHAIN_PARTITIONS,
            generate: sed_chain_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["'alpha' | sed", "nomatch", "delta"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| sed"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| sed", "sed -i"] },
            },
        ],
        applies: sed_chain_applies,
    },
    Certificate {
        id: "awk-record-selection",
        parameters: "the shape of the pattern and of the print action: which values are compared, how they compose, and how the items are grouped",
        evidence: Evidence::Property {
            domain: "generated programs whose compared values, operators, boolean composition \
                     and print shape all vary, over a numeric column, a non-numeric column and \
                     a wide record, plus anchored / alternating / negated regexes, NR, NF, \
                     length, FNR, a field separator, fields past the end of the record, a \
                     two-digit field index, empty input, an unterminated final line, a record \
                     matched by nothing, and both input modes",
            invariant: "selects each record on its own -- comparing two numeric-looking \
                        unquoted values numerically and everything else as strings -- and \
                        prints the item list with comma groups joined by OFS and adjacent \
                        items joined by nothing",
            partitions: AWK_SELECT_PARTITIONS,
            generate: awk_select_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > t", "'a b\\nc d'", "foo bar"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["' t", "| awk"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["' t", "| awk"] },
            },
        ],
        applies: awk_select_applies,
    },
    Certificate {
        id: "awk-stateful-rules",
        parameters: "the rule list -- its phases and how many record rules -- and whether its expressions assign, compute or concatenate",
        evidence: Evidence::Property {
            domain: "generated rule lists whose rule count, phases, guards, assignment \
                     operators and report shape all vary, over a numeric column, a column \
                     with a non-numeric row and a small integer column, plus BEGIN and empty \
                     END blocks, an unset variable read both ways, division with integral and \
                     non-integral results, multiplication, modulo, parentheses, unary minus, \
                     concatenation beside arithmetic, comma groups, a regex-guarded rule, END \
                     reading the last record, a field separator, empty input, an unterminated \
                     final line and both input modes",
            invariant: "runs BEGIN once, then every matching rule against each record in \
                        program order, then END against the last record -- carrying scalar \
                        variables across records, reading an unset one as both the empty \
                        string and zero, and binding concatenation looser than arithmetic",
            partitions: AWK_RULES_PARTITIONS,
            generate: awk_rules_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > t", "'1 2\\n3 4'", "30 x"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["' t", "| awk"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["' t", "| awk"] },
            },
        ],
        applies: awk_rules_applies,
    },
    Certificate {
        id: "sed-regex-address",
        parameters: "the addressing: how many clauses, which kinds of address they carry, whether they open ranges, and where the matches fall",
        evidence: Evidence::Property {
            domain: "generated address arrangements over inputs with zero, one and two \
                     blocks, whose clause count, address kinds -- regex, line number and \
                     the last line -- range/no-range shape and action all vary, plus \
                     overlapping clauses, a range left open at end of input, no start match \
                     at all, start and end on the same record, empty input, an unterminated \
                     final line, anchored addresses, a literal paren BRE does not group, and \
                     both input modes",
            invariant: "each clause keeps its own range state as records stream past: a \
                        range opens on its start address, is tested for its end from the \
                        NEXT record onward, closes when that end matches, and reopens on a \
                        later start -- and a record two clauses select is emitted twice",
            partitions: SED_ADDRESS_PARTITIONS,
            generate: sed_address_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > f", "'START\\nb' >", "'x\\ny\\nz\\n'"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| sed"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["' f", "| sed"] },
            },
        ],
        applies: sed_address_applies,
    },
    Certificate {
        id: "wc-multi-operand",
        parameters: "the operand list: how many, how large, and which of them fail",
        evidence: Evidence::Property {
            domain: "generated operand lists of two to four files whose count, sizes and \
                     line counts all vary, some naming a file that does not exist and some a \
                     directory, across the default count set and every observed flag \
                     combination, plus empty operands, an unterminated final line, the same \
                     operand twice, operands of very different size, and the case where every \
                     operand fails",
            invariant: "prints one line per readable operand and a total whenever more than \
                        one operand was named, pads every count to the digit width of the \
                        SUMMED operand size -- or GNU's fallback when an operand has no size \
                        -- continues past a failure, leaves the failed operand out of the \
                        total, and exits 1 if any operand failed",
            partitions: WC_MULTI_PARTITIONS,
            generate: wc_multi_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["> empty", "no-newline", "mkdir -p d"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["nope", "no1 no2", " d"] },
            },
            StateAxis {
                name: "operand-type",
                coverage: StateCoverage::Generalized { witnesses: &["three one", " d"] },
            },
        ],
        applies: wc_multi_applies,
    },
    Certificate {
        id: "find-expression",
        parameters: "the boolean composition of tests -- alternation, negation, explicit \
                     AND, parenthesized groups, short-circuit order, print placement, prune \
                     traversal control -- over a fixed nested tree",
        evidence: Evidence::Property {
            domain: "generated alternations, negations and pruned groups over safe pattern \
                     sets against a fixed tree with two pruned directories and a nested \
                     one, plus the AND-binds-tighter precedence trap, both NOT spellings, \
                     double negation, explicit -a/-and, print in one branch only, implicit \
                     print wrapping the whole expression, late global -maxdepth, multiple \
                     start points, and exit status",
            invariant: "selects exactly the entries whose composed expression is true under \
                        GNU short-circuit evaluation; an evaluated -prune suppresses descent \
                        into a directory without printing it; the implicit -print wraps the \
                        WHOLE expression when no action exists anywhere in it",
            partitions: FIND_EXPRESSION_PARTITIONS,
            generate: find_expression_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["mkdir -p vend sub/deep", "printf '' > vend/z.rs"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["-prune", "-o ", "| sort"] },
            },
        ],
        applies: find_expression_applies,
    },
    Certificate {
        id: "find-time-window",
        parameters: "the timestamp threshold and its accepted forms (date-only, date+time, \
                     date+seconds), and minute windows under -mmin, against files stamped \
                     to exact seconds around each boundary",
        evidence: Evidence::Property {
            domain: "generated thresholds in every accepted form over files touch-stamped \
                     at exact seconds on either side of each boundary, plus the strict \
                     boundary AT the threshold second, an empty future window, a window \
                     covering everything stamped, minute windows less/beyond/exact, \
                     directories as candidates, and time combined with composition",
            invariant: "selects files whose modification time is STRICTLY newer than the \
                        local-time threshold; a file stamped exactly at the boundary is not \
                        selected; minutes follow the reference's seconds-based arithmetic \
                        rather than truncated whole-minute days",
            partitions: FIND_TIME_PARTITIONS,
            generate: find_time_window_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["touch -t 202608040000", "touch fresh.txt", "mkdir d"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized { witnesses: &["-newermt", "-mmin", "| sort"] },
            },
        ],
        applies: find_time_window_applies,
    },
    Certificate {
        id: "cat-file-contents",
        parameters: "file contents, operand count, operand state",
        evidence: Evidence::Property {
            domain: "generated files of 1-6 lines over a safe alphabet, half without a \
                     trailing newline, plus empty, lone-newline, blank-line, CR-bearing, \
                     2000-character, nested, multi-operand and missing-path cases",
            invariant: "reproduces the file's bytes exactly, and reports a diagnostic with \
                        a non-zero status for a path it cannot read",
            partitions: CAT_PARTITIONS,
            generate: cat_property,
        },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["printf '' > f", "no trailing newline", "\\r\\n"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized {
                    witnesses: &["cat missing.txt", "> f && cat f"],
                },
            },
            StateAxis {
                name: "operand-type",
                // Was a precondition while FLINT-DIRREAD-001 stood. The defect
                // is fixed and the directory case is back in the domain and
                // passing, so the axis is now covered by evidence rather than
                // excluded by declaration.
                coverage: StateCoverage::Generalized {
                    witnesses: &["mkdir -p d && cat d", "> f && cat f"],
                },
            },
        ],
        applies: cat_files,
    },
    Certificate {
        id: "cd-path-forms",
        parameters: "path operand form: dot, dotdot, relative, nested, up-relative, spaced, trailing slash",
        evidence: Evidence::Matrix { cases: cd_cases },
        state_axes: &[StateAxis {
            name: "target-state",
            // FLINT-CD-002 is repaired, so `target-exists` is no longer the
            // condition this rests on: the matrix now covers a target that is
            // missing, one that is a regular file, and one whose parent
            // component is a regular file, and Flint matches the reference on
            // all of them. Renaming the precondition rather than deleting it is
            // the point -- what remains unproven is NARROWER than before, not
            // absent.
            //
            // ACCESSIBILITY is now covered too: FLINT-CD-003 is repaired, an
            // ACL-denied directory reports `Permission denied`, and the
            // witness for it runs in
            // `an_inaccessible_directory_is_refused_as_denied_not_as_missing`
            // (Windows-gated, and it verifies the denial actually took effect
            // before asserting anything).
            //
            // What remains is COMPONENT TYPING, and it is not merely
            // unmeasured — it was measured and it DIVERGES. `cd afile/deeper`,
            // where `afile` is a regular file:
            //
            //   reference   cd: afile/deeper: Not a directory
            //   flint       cd: afile/deeper: No such file or directory
            //
            // Windows returns ERROR_PATH_NOT_FOUND for both that and a merely
            // absent intermediate directory, so the typed failure cannot
            // separate them, and separating them structurally would mean
            // statting ancestors the executor never authorized. Registered as
            // FLINT-CD-004 rather than papered over.
            //
            // So the axis stays a precondition, the corpus cannot establish it,
            // and this certificate still awards nothing. Repairing three of
            // four values does not make the fourth agree — and the certificate
            // may not outlive a live defect inside its own domain.
            coverage: StateCoverage::Precondition { requires: "target-component-typing" },
        }],
        applies: cd_single_path,
    },
    Certificate {
        id: "wc-count-flags",
        parameters: "each single count flag -l/-w/-c, and none, across both input modes",
        evidence: Evidence::Exhaustive { cases: wc_cases },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["gamma\\n' > f", "gamma' > f", "printf '' > f"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized {
                    witnesses: &["wc  missing.txt", "> f && wc  f"],
                },
            },
            StateAxis {
                name: "operand-type",
                // FLINT-DIRREAD-001 is fixed; the directory case is back in the
                // matrix and passing.
                coverage: StateCoverage::Generalized {
                    witnesses: &["mkdir -p d && wc ", "> f && wc  f"],
                },
            },
        ],
        applies: wc_counts,
    },
    Certificate {
        id: "sort-comparators",
        parameters: "non-numeric comparator combinations across four input shapes and both input modes",
        evidence: Evidence::Matrix { cases: sort_cases },
        state_axes: &[
            StateAxis {
                name: "input-shape",
                coverage: StateCoverage::Generalized {
                    witnesses: &["'b\\na\\nc\\na\\n' > f", "'b\\na\\nc' > f", "printf '' > f"],
                },
            },
            StateAxis {
                name: "operand-state",
                coverage: StateCoverage::Generalized {
                    witnesses: &["sort  missing.txt", "> f && sort  f"],
                },
            },
            StateAxis {
                name: "operand-type",
                // FLINT-DIRREAD-001 is fixed; the directory case is back in the
                // matrix and passing.
                coverage: StateCoverage::Generalized {
                    witnesses: &["mkdir -p d && sort ", "> f && sort  f"],
                },
            },
        ],
        applies: sort_comparators,
    },
];

/// The certificate authorizing proof transfer for this invocation, if any.
pub fn certificate_for(
    name: &str,
    validated: &ValidatedInvocation,
    args: &[String],
    piped: bool,
) -> Option<&'static Certificate> {
    CERTIFICATES
        .iter()
        .find(|c| (c.applies)(name, validated, args, piped))
}


// ---------------------------------------------------------------------------
// The shell transformation stage
// ---------------------------------------------------------------------------

/// A builtin certificate begins after argv exists.
///
/// ```text
///   shell source
///     -> parse / expansion / substitution / quote removal / globbing
///     -> builtin interpretation          <- everything above this line was
///     -> effect authorization               previously represented only by
///     -> builtin execution                  known-bad taint
/// ```
///
/// `echo "$HOME"` cannot inherit `echo`'s proof: what is in question is the
/// expansion that produced the argument, not the printing of it. So the
/// transformation each argv word required is classified positively, and TRUE
/// NATIVE needs evidence for that stage too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellScope {
    /// No active transformation. Quote removal produces the literal text and
    /// carries no semantics of its own beyond it.
    LiteralOrQuoteOnly,
    /// Every transformation this invocation needed is differentially proven.
    Proven,
    /// A transformation Flint is known to get wrong.
    Defect,
    /// Supported, but no differential establishes it.
    Unproven,
    /// Flint declines the transformation outright.
    Refused,
    /// A transformation the classifier does not recognise.
    Unknown,
}

impl ShellScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::LiteralOrQuoteOnly => "literal-or-quote-only",
            Self::Proven => "shell-proven",
            Self::Defect => "shell-defect",
            Self::Unproven => "shell-unproven",
            Self::Refused => "shell-refused",
            Self::Unknown => "shell-unknown",
        }
    }
}

/// Shell transformations that are STATICALLY DETECTABLE as wrong — identifiable
/// from command text alone, and therefore chargeable against observed weight.
///
/// **Empty.** Every mechanism that was here has been repaired and certified:
/// `special-parameter` was split by form (status and positional certified,
/// unmodelled refused), `glob-nested` was a rendering defect, and
/// `glob-charclass` was a matcher that could not represent a bracket
/// expression at all.
///
/// Empty means precisely this: **no statically detectable defective shell
/// mechanism remains in `DEFECTIVE_MECHANISMS`.** It does NOT mean no shell
/// transformation is known-bad. Known witness-only shell defects remain
/// registered in [`DEMONSTRATED_DEFECTS`] — `FLINT-GLOB-003` and
/// `FLINT-GLOB-004` among them — and still diverge from the reference. They are
/// not occurrence-weighted because the command-text corpus cannot statically
/// identify the failing runtime condition/form with sufficient precision to say
/// which observed invocations hit it. Absent from this list means unchargeable,
/// not fixed.
///
/// The list is kept rather than deleted. It is the channel through which a
/// shell transformation is charged as false-native, and an empty list is a
/// statement about what is detectable today — not a reason to lose the ability
/// to make the charge. [`shell_scope_against`] keeps that channel executable by
/// tests while it holds no production members.
const DEFECTIVE_MECHANISMS: &[&str] = &[];

/// Transformations Flint declines outright.
///
/// A refusal is a different outcome from getting it wrong, and collapsing the
/// two would turn honest behaviour into a defect. `${X%.c}` raises
/// UnsupportedConstruct rather than producing a wrong answer.
const REFUSED_MECHANISMS: &[&str] = &[
    "braced-affix",
    // `$0`, `$$`, `$!`, `$-` — identity and job-control state Flint does not
    // model. Refused outright, which is a different outcome from getting them
    // wrong and must not be counted as one.
    "special-parameter-unmodelled",
];

/// A licence covering one shell transformation, earned the same way a builtin
/// certificate is: its own cases, run against the reference shell.
pub struct ShellCertificate {
    pub id: &'static str,
    pub mechanism: &'static str,
    pub evidence: Evidence,
    pub state_axes: &'static [StateAxis],
}

/// `$?` across the control-flow forms that decide WHEN the status is captured.
///
/// A stale-but-plausible status is worse than the literal `$?` this replaced,
/// so the matrix is built around timing rather than around printing a number:
/// a skipped `&&` branch, a taken `||` branch, both pipeline outcomes, the
/// assignment hop, and an expansion that runs a command of its own.
fn status_parameter_cases() -> Vec<String> {
    [
        "echo \"$?\"",
        "true; echo \"$?\"",
        "false; echo \"$?\"",
        "false && echo no; echo \"$?\"",
        "true && echo yes; echo \"$?\"",
        "false || echo recovered; echo \"$?\"",
        "printf x | false; echo \"$?\"",
        "false | true; echo \"$?\"",
        "false; echo \"${?}\"",
        "false; status=$?; printf '%s\\n' \"$status\"",
        "false; status=$?; echo \"$?\"",
        "false; echo \"$? $(true)\"",
        // Ordering around substitution and assignment: bash updates `$?` as
        // each substitution completes, left to right, across the whole command.
        "x=plain; echo \"$?\"",
        "x=$(false); echo \"$?\"",
        "x=$(true); echo \"$?\"",
        "false; printf '%s|%s\n' \"$(true)\" \"$?\"",
        "false; printf '%s|%s\n' \"$?\" \"$(true)\"",
        "cat missing.txt 2>/dev/null; echo \"$?\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The positional family, which Flint answers from having no arguments at all.
fn positional_parameter_cases() -> Vec<String> {
    [
        "echo \"[$#]\"",
        "echo \"[$@]\"",
        "echo \"[$*]\"",
        "echo \"[$1]\"",
        "echo \"[$9]\"",
        "printf '[%s]\\n' \"$@\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn assignment_cases() -> Vec<String> {
    [
        "X=hello; echo \"$X\"",
        "X=hello; echo $X",
        "X='a b'; echo \"$X\"",
        "X='a b'; echo $X",
        "X=; echo \"[$X]\"",
        "X=5; echo \"$X$X\"",
        "X=a; Y=b; echo \"$X-$Y\"",
        "X=abc; echo \"${X}\"",
        "X=abc; echo \"pre${X}post\"",
        "X=1; X=2; echo \"$X\"",
        "X='*'; echo \"$X\"",
        "X=hi; printf '%s\\n' \"$X\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn command_substitution_cases() -> Vec<String> {
    [
        "echo \"$(printf x)\"",
        "echo $(printf x)",
        "echo \"$(printf 'a b')\"",
        "echo $(printf 'a b')",
        "echo \"[$(printf '')]\"",
        "printf 'a\\nb\\n' > f && echo \"$(cat f)\"",
        "X=$(printf y); echo \"$X\"",
        "echo \"pre$(printf mid)post\"",
        "echo \"$(printf a)$(printf b)\"",
        "printf '%s\\n' \"$(printf z)\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn braced_parameter_cases() -> Vec<String> {
    [
        "X=abcdef; echo \"${#X}\"",
        "X=abcdef; echo \"${X:-fallback}\"",
        "X=; echo \"${X:-fallback}\"",
        "X=abc; echo \"${X:+set}\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn arithmetic_cases() -> Vec<String> {
    [
        "echo $((1+2))",
        "echo $((7/2))",
        "echo $((7%2))",
        "echo $((3*4))",
        "echo $((10-20))",
        "X=4; echo $((X*2))",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Bracket expressions, including both negation spellings and the forms the
/// reference leaves literal.
fn charclass_cases() -> Vec<String> {
    let setup = "touch a.rs b.rs c.rs && ";
    [
        "echo [ab].rs",
        "echo [a-c].rs",
        "echo [!ab].rs",
        "echo [^ab].rs",
        "echo [xy].rs",
        "echo [ab]*.rs",
        "echo [ab.rs",
        "echo [].rs",
        "echo [b-a].rs",
    ]
    .iter()
    .map(|case| format!("{setup}{case}"))
    .collect()
}

fn glob_cases() -> Vec<String> {
    [
        "touch a.rs b.rs c.txt && echo *.rs",
        // Nested forms, back in the matrix now that FLINT-GLOB-002 is fixed.
        "mkdir -p sub && touch sub/x.rs && echo sub/*.rs",
        "mkdir -p sub/deeper && touch sub/deeper/y.rs && echo sub/deeper/*.rs",
        "mkdir -p sub/a sub/b && touch sub/a/f.rs sub/b/f.rs && echo sub/*/f.rs",
        "mkdir -p sub && touch sub/x.rs sub/y.rs && echo sub/*.rs",
        "touch a.rs b.rs c.txt && echo *",
        "touch a.rs && echo ?.rs",
        "echo *.nomatch",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Every shell-transformation certificate in force.
pub const SHELL_CERTIFICATES: &[ShellCertificate] = &[
    ShellCertificate {
        id: "shell-special-parameter-status",
        mechanism: "special-parameter-status",
        evidence: Evidence::Matrix { cases: status_parameter_cases },
        // `$?` reads shell state Flint owns outright — the status of the last
        // completed pipeline. Nothing outside the command decides it, so there
        // is no runtime-state axis to carry.
        state_axes: &[],
    },
    ShellCertificate {
        id: "shell-special-parameter-positional",
        mechanism: "special-parameter-positional",
        evidence: Evidence::Matrix { cases: positional_parameter_cases },
        // Flint runs a command string with no positional arguments, the same
        // situation as `bash -c`. The values follow from that model.
        state_axes: &[],
    },
    ShellCertificate {
        id: "shell-assignment-derived",
        mechanism: "assignment-derived",
        evidence: Evidence::Matrix { cases: assignment_cases },
        // The value is set inside the command, so nothing outside it decides
        // the result.
        state_axes: &[],
    },
    ShellCertificate {
        id: "shell-command-substitution",
        mechanism: "command-substitution",
        evidence: Evidence::Matrix { cases: command_substitution_cases },
        state_axes: &[],
    },
    ShellCertificate {
        id: "shell-braced-parameter",
        mechanism: "braced-parameter",
        evidence: Evidence::Matrix { cases: braced_parameter_cases },
        state_axes: &[],
    },
    ShellCertificate {
        id: "shell-arithmetic",
        mechanism: "arithmetic",
        evidence: Evidence::Matrix { cases: arithmetic_cases },
        state_axes: &[],
    },
    ShellCertificate {
        id: "shell-glob-charclass",
        mechanism: "glob-charclass",
        evidence: Evidence::Matrix { cases: charclass_cases },
        // Same axis as every other glob form: which names a pattern expands to
        // is decided by the directory, which the corpus does not record.
        state_axes: &[StateAxis {
            name: "operand-state",
            coverage: StateCoverage::Precondition { requires: "directory-contents" },
        }],
    },
    ShellCertificate {
        id: "shell-glob-nested",
        mechanism: "glob-nested",
        evidence: Evidence::Matrix { cases: glob_cases },
        // Same axis as the simple form: which names a pattern expands to is
        // decided by the directory, which the corpus does not record. Granted
        // and still conditional, so these occurrences read UNPROVEN rather than
        // TRUE NATIVE — the fix removes a false-native charge, it does not
        // manufacture proof.
        state_axes: &[StateAxis {
            name: "operand-state",
            coverage: StateCoverage::Precondition { requires: "directory-contents" },
        }],
    },
    ShellCertificate {
        id: "shell-glob",
        mechanism: "glob-simple",
        evidence: Evidence::Matrix { cases: glob_cases },
        // Which names a pattern expands to is decided by the directory, which
        // the corpus does not record.
        state_axes: &[StateAxis {
            name: "operand-state",
            coverage: StateCoverage::Precondition { requires: "directory-contents" },
        }],
    },
];

/// The mechanisms Flint is demonstrated to get wrong, for the ledger.
pub fn defective_mechanisms() -> &'static [&'static str] {
    DEFECTIVE_MECHANISMS
}

/// The mechanisms Flint declines outright, for the ledger.
pub fn refused_mechanisms() -> &'static [&'static str] {
    REFUSED_MECHANISMS
}

/// Whether a mechanism's certificate is granted AND unconditional.
///
/// `granted` names the certificates whose cases all passed, supplied by the
/// ledger so a certificate cannot be treated as in force without its evidence
/// having been run.
pub fn shell_mechanism_proven(mechanism: &str, granted: &[&str]) -> bool {
    SHELL_CERTIFICATES.iter().any(|c| {
        c.mechanism == mechanism
            && granted.contains(&c.id)
            && c.state_axes.iter().all(|axis| match axis.coverage {
                StateCoverage::Generalized { .. } => true,
                StateCoverage::Precondition { requires } => corpus_can_establish(requires),
            })
    })
}

/// The shell-stage verdict for one invocation.
pub fn shell_scope(mechanisms: &[String], granted: &[&str]) -> ShellScope {
    shell_scope_against(mechanisms, granted, DEFECTIVE_MECHANISMS, REFUSED_MECHANISMS)
}

/// [`shell_scope`] against a supplied registry rather than the production one.
///
/// The precedence here is the whole point of the shell stage: a defect outranks
/// a refusal, which outranks an unrecognised transformation, which outranks a
/// missing certificate. `DEFECTIVE_MECHANISMS` is currently empty, so a test
/// written against production data cannot execute the first arm at all — it
/// would pass by iterating nothing. Passing a fabricated defect list in runs the
/// real code, because [`shell_scope`] is a one-line delegate to this function.
pub fn shell_scope_against(
    mechanisms: &[String],
    granted: &[&str],
    defective: &[&str],
    refused: &[&str],
) -> ShellScope {
    if mechanisms.iter().any(|m| defective.contains(&m.as_str())) {
        return ShellScope::Defect;
    }
    if mechanisms.iter().any(|m| refused.contains(&m.as_str())) {
        return ShellScope::Refused;
    }
    if mechanisms.iter().any(|m| m == "other-active") {
        return ShellScope::Unknown;
    }
    let mut proven_any = false;
    for mechanism in mechanisms {
        if mechanism == "literal-or-quote-only" {
            continue;
        }
        if !shell_mechanism_proven(mechanism, granted) {
            return ShellScope::Unproven;
        }
        proven_any = true;
    }
    if proven_any {
        ShellScope::Proven
    } else {
        ShellScope::LiteralOrQuoteOnly
    }
}

// ---------------------------------------------------------------------------
// Demonstrated false-native classes
// ---------------------------------------------------------------------------

/// A form Flint accepts and gets wrong, demonstrated by a differential.
///
/// Every one of these was found by a certificate matrix, not by the fixture
/// corpus: generating a parameter sweep reached input shapes and flag
/// combinations no hand-written fixture had in 163 tries.
pub struct DemonstratedDefect {
    pub id: &'static str,
    /// A command that diverges from the reference, verified by a test.
    pub witness: &'static str,
    /// The invocation the witness turns on, for deriving its static proof key.
    pub tool: &'static str,
    pub args: &'static [&'static str],
    /// The runtime-state axis that distinguishes this from the same static form
    /// behaving correctly, or `""` when the defect is visible in argv alone.
    pub dynamic_axis: &'static str,
    pub flint: &'static str,
    pub reference: &'static str,
    /// Whether an observed invocation can be identified from argv alone.
    pub statically_detectable: bool,
    pub matches: fn(&str, &ValidatedInvocation, &[String]) -> bool,
}

fn never(_: &str, _: &ValidatedInvocation, _: &[String]) -> bool {
    false
}

/// An unquoted bracket expression, which Flint emits without expanding.
fn glob_character_class(_: &str, _: &ValidatedInvocation, args: &[String]) -> bool {
    args.iter()
        .any(|a| a.contains('[') && a.contains(']') && a.find('[') < a.find(']'))
}

/// A glob whose pattern names a directory, where Flint returns a backslash
/// separator on Windows.
fn glob_with_directory(_: &str, _: &ValidatedInvocation, args: &[String]) -> bool {
    args.iter().any(|a| {
        (a.contains('*') || a.contains('?')) && (a.contains('/') || a.contains('\\'))
    })
}

/// `wc` with more than one count flag prints every count regardless of which
/// were asked for. Visible in argv, so it can be charged.
/// A place where Flint's output DELIBERATELY differs from the reference.
///
/// Kept apart from [`DEMONSTRATED_DEFECTS`] on purpose. A demonstrated defect
/// is something Flint gets wrong and would fix given the means; a declared
/// divergence is a decision, taken because the host cannot supply the fact the
/// reference prints and because inventing a plausible one is worse than saying
/// so. Filing these together would let a decision hide among the bugs, and
/// would let a bug hide among the decisions.
///
/// Each entry carries the witness, both outputs, and the reason -- so the
/// divergence is reproducible, and so a test can assert it still holds rather
/// than drifting quietly into something nobody chose.
pub struct DeclaredDivergence {
    pub id: &'static str,
    pub witness: &'static str,
    pub tool: &'static str,
    /// The field or behaviour that differs.
    pub field: &'static str,
    pub flint: &'static str,
    pub reference: &'static str,
    /// Why the host cannot supply what the reference prints.
    pub because: &'static str,
}

pub const DECLARED_DIVERGENCES: &[DeclaredDivergence] = &[
    DeclaredDivergence {
        id: "FLINT-LS-LINKS",
        witness: "printf x > f.txt && ls -l f.txt",
        tool: "ls",
        field: "link count",
        flint: "?",
        reference: "1",
        because: "`std::fs::Metadata::number_of_links` is behind the unstable \
                  `windows_by_handle` feature, so the count is not obtainable \
                  on stable Rust. The reference prints 1 for every entry on \
                  this host, but printing a constant Flint cannot verify would \
                  be asserting a fact rather than reporting one.",
    },
    DeclaredDivergence {
        id: "FLINT-LS-OWNER",
        witness: "printf x > f.txt && ls -l f.txt",
        tool: "ls",
        field: "owner",
        flint: "?",
        reference: "the owning account name",
        because: "no owner is exposed through Flint's I/O boundary. `%USERNAME%` \
                  names the account RUNNING the shell, which is a different \
                  fact from who owns an arbitrary file, so it is not a \
                  substitute for one.",
    },
    DeclaredDivergence {
        id: "FLINT-LS-GROUP",
        witness: "printf x > f.txt && ls -l f.txt",
        tool: "ls",
        field: "group",
        flint: "?",
        reference: "a numeric group id, e.g. 197121",
        because: "Windows has no POSIX group. The reference prints an id its \
                  own `id -gn` cannot resolve -- \"cannot find name for group \
                  ID 197121\" -- so the value is a compatibility artifact \
                  rather than information, and there is no evidence any \
                  observed invocation depends on it.",
    },
    DeclaredDivergence {
        id: "FLINT-LS-MODEBITS",
        witness: "printf x > f.txt && ls -l f.txt",
        tool: "ls",
        field: "the group and other permission triads",
        flint: "??????",
        reference: "r--r-- , mirrored from the owner triad",
        because: "Windows has neither concept. The reference mirrors the owner \
                  triad into both, which is an invention; the OWNER triad is \
                  reported truthfully instead -- write from the read-only \
                  attribute, execute from the extension the host would run.",
    },
    DeclaredDivergence {
        id: "FLINT-LS-TOTAL",
        witness: "printf x > f.txt && ls -l",
        tool: "ls",
        field: "the `total` summary line",
        flint: "omitted",
        reference: "total N",
        because: "it sums block allocations. Directories report host-specific \
                  values -- 4 for one directory, 0 for another, 33104 for a \
                  third -- that no arithmetic over file sizes reproduces, and \
                  Rust exposes no block count on Windows. Deriving one from \
                  rounded sizes would print a number that looks like the \
                  reference's and is not.",
    },
];

pub const DEMONSTRATED_DEFECTS: &[DemonstratedDefect] = &[
    DemonstratedDefect {
        id: "FLINT-CD-004",
        witness: "printf x > afile && cd afile/deeper",
        tool: "cd",
        args: &["afile/deeper"],
        dynamic_axis: "target-state",
        flint: "cd: afile/deeper: No such file or directory",
        reference: "cd: afile/deeper: Not a directory",
        // POSIX separates ENOENT from ENOTDIR; Windows does not. Measured
        // rather than assumed: `fs::metadata` returns raw OS error 3
        // (ERROR_PATH_NOT_FOUND) BOTH for a path whose component is a regular
        // file and for one whose intermediate directory is simply absent, and
        // returns 2 only for a missing final component. Rust maps both 3s to
        // `ErrorKind::NotFound`, so the typed failure that fixed
        // FLINT-CD-003 cannot separate these two.
        //
        // Separating them means statting the ancestors, and the executor
        // authorizes Read on the cd TARGET alone. Widening that to sharpen a
        // diagnostic is the same concession as widening Cwd, so Flint gives
        // the narrower always-true answer and this stands registered.
        //
        // Exit status, control flow and cwd retention all agree; only the
        // reason differs. `cd afile/` is NOT affected — a trailing slash makes
        // the OS answer NotADirectory (267) directly.
        //
        // Not statically detectable: whether a path component is a regular
        // file is runtime state the command text does not carry.
        statically_detectable: false,
        matches: never,
    },
    DemonstratedDefect {
        id: "FLINT-WC-003",
        witness: "printf 'alpha beta\\ngamma\\n' > f && wc -lw < f",
        tool: "wc",
        args: &["-lw"],
        dynamic_axis: "stdin-provenance",
        flint: "      2       3   (width 7)",
        reference: " 2  3            (width 2)",
        // NOT the defect FLINT-WC-002 was. That one selected the wrong FIELDS;
        // this one pads correctly-selected fields to the wrong WIDTH, and it
        // predates the repair -- `wc < f` diverged before any of this pass.
        //
        // GNU sizes its columns by fstat-ing the input, so a redirect FROM A
        // REGULAR FILE has a known size (width 2 here) while a pipe does not
        // (width 7). Flint's builtins receive stdin as bytes with no
        // provenance: `cat f | wc -lw` and `wc -lw < f` are indistinguishable
        // by the time `wc` runs, so it uses GNU's unknown-size fallback for
        // both. That is correct for the pipe and wrong for the redirect.
        //
        // Repairing it means threading stdin provenance from the executor's
        // redirect path through dispatch into BuiltinContext -- a different
        // layer from anything WC-002 touched.
        //
        // Not statically detectable and not charged: it needs BOTH a redirect
        // from a regular file AND two or more selected counts. Every observed
        // `wc … < file` invocation selects exactly one count, and a single
        // count is never padded, so observed demand for this form is zero.
        statically_detectable: false,
        matches: never,
    },
    DemonstratedDefect {
        id: "FLINT-GLOB-003",
        witness: "mkdir -p sub && touch sub/x.rs && echo ./sub/*.rs",
        tool: "echo",
        args: &["./sub/*.rs"],
        dynamic_axis: "",
        flint: "sub/x.rs",
        reference: "./sub/x.rs",
        // A leading `./` is part of the shell-visible pathname and bash keeps
        // it. Flint reconstructs the result from the absolute match minus the
        // cwd, so the pattern's own literal prefix is lost. Different root
        // cause from the separator leak: that was rendering a path, this is
        // rebuilding a result from the wrong source. Zero observed demand.
        statically_detectable: false,
        matches: never,
    },
    DemonstratedDefect {
        id: "FLINT-GLOB-004",
        witness: "mkdir -p sub/deeper && touch sub/x.rs && cd sub/deeper && echo ../*.rs",
        tool: "echo",
        args: &["../*.rs"],
        dynamic_axis: "",
        flint: "../*.rs (unmatched, left literal)",
        reference: "../x.rs",
        // A parent-directory component in the pattern matches nothing at all,
        // so the pattern falls through as literal. A traversal failure, not a
        // rendering one. One weighted occurrence observed.
        statically_detectable: false,
        matches: never,
    },
    DemonstratedDefect {
        id: "FLINT-TAIL-002",
        witness: "printf 'a\\nb\\nc' > f && tail -n 1 f",
        tool: "tail",
        args: &["-n", "1", "f"],
        dynamic_axis: "input-shape",
        flint: "c\\n",
        reference: "c",
        statically_detectable: false,
        matches: never,
    },
    DemonstratedDefect {
        id: "FLINT-SORT-002",
        witness: "printf 'b\\na\\nc\\na\\n' > f && sort -n f",
        tool: "sort",
        args: &["-n", "f"],
        dynamic_axis: "input-shape",
        flint: "b a c a (unchanged)",
        reference: "a a b c",
        statically_detectable: false,
        matches: never,
    },
];

/// The demonstrated defect an observed invocation falls into, if the census can
/// tell from argv alone.
pub fn demonstrated_defect_for(
    name: &str,
    validated: &ValidatedInvocation,
    args: &[String],
) -> Option<&'static DemonstratedDefect> {
    DEMONSTRATED_DEFECTS
        .iter()
        .filter(|d| d.statically_detectable)
        .find(|d| (d.matches)(name, validated, args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flint::validate::validate_builtin_argv;

    fn key(name: &str, args: &[&str], piped: bool) -> ProofKey {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let validated = validate_builtin_argv(name, &owned).expect("accepted");
        classification_key(name, &validated, &owned, piped)
    }

    #[test]
    fn timing_dependent_claims_are_not_provable_by_the_oracle() {
        // The defining behaviour is invisible in all four compared dimensions,
        // so no passing fixture may promote it.
        let sleep = key("sleep", &["2"], false);
        assert!(!sleep.provable_by_oracle());
        assert_eq!(sleep.unmeasured(), vec![Observable::ElapsedTime]);

        let timeout = key("timeout", &["5", "echo", "hi"], false);
        assert!(!timeout.provable_by_oracle());
        assert_eq!(timeout.unmeasured(), vec![Observable::ElapsedTime]);

        // A tool whose whole output IS the comparison stays provable.
        assert!(key("wc", &["-l", "f"], false).provable_by_oracle());
    }

    #[test]
    fn one_regex_construct_does_not_prove_another() {
        let literal = key("grep", &["-E", "foo", "f"], false);
        let structured = key("grep", &["-E", "a(b|c)+$", "f"], false);
        assert_ne!(literal.id(), structured.id());
        assert!(literal.class.contains("literal"));
        assert!(structured.class.contains("alternation"));
        assert!(structured.class.contains("group"));
        assert!(structured.class.contains("anchor"));
    }

    #[test]
    fn dialect_decides_whether_a_metacharacter_is_a_construct() {
        // In BRE `+` and `|` are ordinary characters. A BRE fixture containing
        // them exercises literal matching and must not be credited with
        // quantifier or alternation support.
        let bre = key("grep", &["a+b|c", "f"], false);
        assert!(bre.class.starts_with("bre/constructs(literal)"), "{}", bre.class);
        let ere = key("grep", &["-E", "a+b|c", "f"], false);
        assert!(ere.class.contains("alternation") && ere.class.contains("quantifier"));
    }

    #[test]
    fn one_format_verb_does_not_prove_another() {
        assert_ne!(
            key("printf", &["%s\n", "x"], false).id(),
            key("printf", &["%d\n", "1"], false).id()
        );
    }

    #[test]
    fn one_sed_program_shape_does_not_prove_another() {
        let substitute = key("sed", &["s/a/b/", "f"], false);
        let global = key("sed", &["s/a/b/g", "f"], false);
        let delete = key("sed", &["3d", "f"], false);
        assert_ne!(substitute.id(), global.id());
        assert_ne!(substitute.id(), delete.id());
        // In-place editing writes, so its claim needs the tree compared.
        let in_place = key("sed", &["-i", "s/a/b/", "f"], false);
        assert!(in_place.requires.contains(&Observable::FileTree));
        assert!(!substitute.requires.contains(&Observable::FileTree));
    }

    #[test]
    fn find_predicate_structure_separates_classes() {
        assert_ne!(
            key("find", &[".", "-name", "*.rs"], false).id(),
            key("find", &[".", "-maxdepth", "2", "-type", "f"], false).id()
        );
        // Selecting by mtime depends on metadata the oracle neither controls
        // nor compares.
        assert!(!key("find", &[".", "-mtime", "1"], false).provable_by_oracle());
    }

    #[test]
    fn input_mode_is_part_of_the_class() {
        assert_ne!(key("wc", &["-l"], true).id(), key("wc", &["-l", "f"], false).id());
    }
}

