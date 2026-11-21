use crate::filesystem::FileSystem;
use flint_core::{ErrorCode, FlintError, IoFailure};
use md5::Md5;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[path = "text_coreutils.rs"]
mod text_coreutils;
#[path = "sed_awk.rs"]
mod sed_awk;

pub const FOUNDATION_BUILTINS: &[&str] = &[
    "printf",
    "echo",
    "pwd",
    "cd",
    "export",
    "unset",
    "cat",
    "ls",
    "mkdir",
    "rm",
    "cp",
    "mv",
    "touch",
    "head",
    "tail",
    "nl",
    "comm",
    "paste",
    "rev",
    // C56 DOS/Windows alias heads (CD executed reference,
    // the_cave/convergence_reference/c56/). They dispatch through their POSIX
    // equivalents' machinery; slash tokens stay operands, never flags.
    "move",
    "ren",
    "rename",
    "copy",
    "del",
    "erase",
    "md",
    "dir",
    "findstr",
    "cut",
    "tr",
    "tee",
    "wc",
    "diff",
    "du",
    "sort",
    "uniq",
    "grep",
    "find",
    "xargs",
    "test",
    "sha256sum",
    "md5sum",
    "fetch",
    "curl",
    "wget",
    "tar",
    "zip",
    "unzip",
    ":",
    "true",
    "false",
    // C42 command discovery and environment.
    "which",
    "type",
    "env",
    // C43 time and sequence.
    "sleep",
    "date",
    "seq",
    // C43 sleep-cancellation interplay (full semantics are C47's batch).
    "timeout",
    // C30 shell builtins and path words.
    "basename",
    "dirname",
    "exit",
    "[",
    // C45 filesystem metadata and disk-space queries.
    "df",
    "realpath",
    "readlink",
    "stat",
    // C46 process inspection and scoped signaling.
    "ps",
    "kill",
    // C57/C58 owned language boundaries.
    "sed",
    "awk",
];

#[derive(Debug, Clone)]
pub struct BuiltinOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
    pub cwd: PathBuf,
    pub mutations: Vec<PathBuf>,
}

/// GNU xargs keeps running the remaining batches after a child fails and reports a
/// single aggregate status: 123 if any invoked child exited nonzero. Propagating
/// the child's own code, or stopping at the first failure, both diverge from the
/// reference, so every xargs dispatch site shares this constant.
pub const XARGS_CHILD_FAILURE_STATUS: i32 = 123;

pub struct XargsPlan {
    pub command: String,
    pub invocations: Vec<Vec<String>>,
}

pub fn plan_xargs(args: &[String], input: &[u8]) -> Result<XargsPlan, FlintError> {
    let mut nul = false;
    let mut max_args = None;
    let mut replace_token: Option<String> = None;
    let mut no_run_if_empty = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-0" | "--null" => nul = true,
            // GNU `xargs -r` / `--no-run-if-empty`: with no input items the child
            // is not run at all, including the implicit `echo` default.
            "-r" | "--no-run-if-empty" => no_run_if_empty = true,
            "-n" => {
                index += 1;
                max_args = Some(
                    args.get(index)
                        .ok_or_else(|| FlintError::new(ErrorCode::ParseError, "xargs -n requires a count"))?
                        .parse::<usize>()
                        .map_err(|_| FlintError::new(ErrorCode::ParseError, "invalid xargs count"))?,
                );
            }
            "-I" => {
                index += 1;
                replace_token = Some(
                    args.get(index)
                        .ok_or_else(|| FlintError::new(ErrorCode::ParseError, "xargs -I requires a replace token"))?
                        .clone(),
                );
            }
            value if value.starts_with('-') => return Err(unsupported_option(value)),
            _ => break,
        }
        index += 1;
    }
    if max_args == Some(0) {
        return Err(FlintError::new(ErrorCode::ParseError, "xargs -n requires a positive count"));
    }
    // GNU xargs runs `echo` when no child command is given. Use `.get(..)` so an
    // omitted command (index == args.len()) yields an empty fixed-arg list rather
    // than panicking on the `index + 1` slice.
    let command = args.get(index).cloned().unwrap_or_else(|| "echo".to_string());
    let fixed: &[String] = args.get(index + 1..).unwrap_or(&[]);
    let text = String::from_utf8_lossy(input);
    let values: Vec<String> = if nul {
        input
            .split(|byte| *byte == 0)
            .filter(|value| !value.is_empty())
            .map(|value| String::from_utf8_lossy(value).into_owned())
            .collect()
    } else if replace_token.is_some() {
        // `-I` is line-oriented: one invocation per input line, never batched.
        text.lines().filter(|line| !line.is_empty()).map(str::to_string).collect()
    } else {
        text.split_ascii_whitespace().map(str::to_string).collect()
    };

    // Empty input is the case the reference pins hardest. `-r` and `-I` both
    // produce zero invocations; otherwise GNU still runs the child exactly once
    // with only its fixed arguments (the default `echo` prints one newline).
    let invocations = if values.is_empty() {
        if no_run_if_empty || replace_token.is_some() {
            Vec::new()
        } else {
            vec![fixed.to_vec()]
        }
    } else if let Some(token) = &replace_token {
        values
            .iter()
            .map(|item| fixed.iter().map(|arg| arg.replace(token.as_str(), item)).collect())
            .collect()
    } else {
        let chunk_size = max_args.unwrap_or(values.len()).max(1);
        values
            .chunks(chunk_size)
            .map(|chunk| {
                let mut invocation = fixed.to_vec();
                invocation.extend_from_slice(chunk);
                invocation
            })
            .collect()
    };
    Ok(XargsPlan { command, invocations })
}
fn unsupported_option(option: &str) -> FlintError {
    FlintError::new(
        ErrorCode::UnsupportedOption,
        format!("unsupported option: {option}"),
    )
    .construct("option")
}
fn read_path(filesystem: &FileSystem, path: &str, cwd: &Path) -> Result<Vec<u8>, FlintError> {
    filesystem.read(cwd, Path::new(path))
}
fn output(stdout: Vec<u8>, code: i32, cwd: &Path) -> BuiltinOutput {
    BuiltinOutput {
        stdout,
        stderr: Vec::new(),
        code,
        cwd: cwd.to_path_buf(),
        mutations: Vec::new(),
    }
}

fn output_with_stderr(stderr: Vec<u8>, code: i32, cwd: &Path) -> BuiltinOutput {
    BuiltinOutput {
        stdout: Vec::new(),
        stderr,
        code,
        cwd: cwd.to_path_buf(),
        mutations: Vec::new(),
    }
}

/// Permission-relevant targets derived from one side-effect-free argv
/// interpretation.
///
/// The runtime must not let the authorization layer and the builtin each
/// decide what an argv means. In particular, a generic "non-option operand"
/// heuristic is not equivalent to a builtin parser: `ls -- -name` and the
/// first operand of `head a b` are both targets that such a heuristic can miss.
/// This value is computed before the builtin runs, then the same value is fed
/// to authorization and execution.
/// C56: the DOS `del`/`erase` alias plan. Unlike `rm`, authorization declares
/// only the top operand paths as Delete -- never tree contents, even when
/// `-r` is given (CD's del|erase gate authorizes path-Delete only; the
/// recursive removal happens inside the filesystem layer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DelPlan {
    pub(crate) recursive: bool,
    pub(crate) force: bool,
    pub(crate) paths: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct BuiltinEffects {
    pub(crate) reads: Vec<String>,
    pub(crate) writes: Vec<String>,
    pub(crate) deletes: Vec<String>,
    pub(crate) archive_expand: Option<(String, String)>,
    pub(crate) find_plan: Option<crate::find::ValidatedFind>,
    /// D-15 / C28: the ordered `cat` operand list, pseudo-inputs included.
    ///
    /// `-`, `/dev/stdin`, and `/dev/null` are inputs, not filesystem paths, so
    /// they are modelled here instead of in `reads`. That keeps
    /// authorization honest (C11) while preserving operand order, which is what
    /// makes `cat a - b` interleave stdin at its written position.
    pub(crate) cat_plan: Option<CatPlan>,
    pub(crate) head_tail_plan: Option<HeadTailPlan>,
    pub(crate) wc_plan: Option<WcPlan>,
    pub(crate) sort_plan: Option<SortPlan>,
    pub(crate) uniq_plan: Option<text_coreutils::UniqPlan>,
    pub(crate) cut_plan: Option<text_coreutils::CutPlan>,
    pub(crate) tr_plan: Option<text_coreutils::TrPlan>,
    pub(crate) tee_plan: Option<text_coreutils::TeePlan>,
    pub(crate) sed_plan: Option<sed_awk::SedInvocation>,
    pub(crate) awk_plan: Option<sed_awk::AwkInvocation>,
    pub(crate) grep_plan: Option<GrepPlan>,
    pub(crate) ls_plan: Option<LsPlan>,
    pub(crate) mkdir_plan: Option<MkdirPlan>,
    pub(crate) touch_plan: Option<TouchPlan>,
    pub(crate) rm_plan: Option<RmPlan>,
    pub(crate) cp_plan: Option<CpPlan>,
    pub(crate) mv_plan: Option<MvPlan>,
    pub(crate) del_plan: Option<DelPlan>,
    pub(crate) diff_plan: Option<DiffPlan>,
    pub(crate) du_plan: Option<DuPlan>,
    pub(crate) du_snapshot: Option<DuTraversalSnapshot>,
    pub(crate) sha256_plan: Option<HashPlan>,
    pub(crate) test_plan: Option<TestPlan>,
    /// C44 text utilities. These read operands but never write, so only their
    /// reads are declared for authorization.
    pub(crate) nl_plan: Option<NlPlan>,
    pub(crate) comm_plan: Option<CommPlan>,
    pub(crate) paste_plan: Option<PastePlan>,
    pub(crate) rev_plan: Option<RevPlan>,
    pub(crate) cd_target: Option<String>,
    // C42/C43. `env` and `timeout` dispatch children through the runtime, so
    // their plans are read by `FlintRuntime::execute`; the rest execute
    // directly from their argv.
    pub(crate) env_plan: Option<EnvPlan>,
    pub(crate) date_plan: Option<DatePlan>,
    pub(crate) seq_plan: Option<SeqPlan>,
    pub(crate) timeout_plan: Option<TimeoutPlan>,
}

/// One `cat` input operand, in the order the user wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CatInput {
    /// `-` or `/dev/stdin`: the command's own stdin.
    Stdin,
    /// `/dev/null`: an input that is always empty. Not a filesystem read.
    Empty,
    /// An ordinary operand: a real filesystem read, and authorized as one.
    File(String),
}

/// The interpretation `cat` will execute.
///
/// An EMPTY operand list means "no operand given", which reads stdin — a
/// different thing from a list containing only `/dev/null`, which reads
/// nothing. Keeping the two distinct is why this is a plan and not a bool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatPlan {
    pub(crate) inputs: Vec<CatInput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeadTailPlan {
    pub(crate) count: usize,
    pub(crate) bytes_mode: bool,
    pub(crate) paths: Vec<String>,
    /// Set for a refused argv. Deferred to execution so every operand is still
    /// declared as a read and authorized first (D-17).
    pub(crate) refusal: Option<String>,
}

/// The filesystem reads a list of C44 text inputs implies.
///
/// `Stdin` contributes nothing: it is the command's own input, so authorizing a
/// path for it would authorize a read nothing performs.
fn declared_text_reads(inputs: &[TextInput]) -> Vec<String> {
    inputs
        .iter()
        .filter_map(|input| match input {
            TextInput::Stdin => None,
            TextInput::File(path) => Some(path.clone()),
        })
        .collect()
}

/// Expand a `paste -d` delimiter list into separator strings.
///
/// The four escapes verified against GNU coreutils 8.32 are supported. Any
/// other backslash form -- an unknown letter, a digit starting an octal escape,
/// or a trailing backslash -- is refused rather than silently reinterpreted. An
/// empty list is meaningful: it yields empty separators, which is not the same
/// as falling back to a tab.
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
                return Err(format!("delimiter list contains an unsupported octal escape: \\{other}"))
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

fn parse_nl_plan(args: &[String]) -> NlPlan {
    // Options are walked explicitly rather than stripped: stripping would
    // silently swallow an unknown option and would also read `-ba` as a flag
    // after `--`, where it is a filename.
    let mut number_all = false;
    let mut inputs = Vec::new();
    let mut refusal = None;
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
            refusal = Some(format!("nl: unrecognized option '{arg}'\n"));
            break;
        }
        inputs.push(if arg == "-" { TextInput::Stdin } else { TextInput::File(arg.to_string()) });
        index += 1;
    }
    NlPlan { number_all, inputs, refusal }
}

/// One `comm` input plus the two-deep line history GNU keeps for it.
///
/// The history is required because at end-of-file the last two lines are
/// re-checked: an unpairable line may have been discovered since the previous
/// refill, which is what activates the order check.
struct CommInput {
    lines: Vec<String>,
    cursor: usize,
    current: Option<String>,
    previous: Option<String>,
    before_previous: Option<String>,
    warned: bool,
}

impl CommInput {
    fn new(bytes: &[u8]) -> Self {
        let lines: Vec<String> = String::from_utf8_lossy(bytes)
            .lines()
            .map(str::to_string)
            .collect();
        // The opening read is not order-checked, so seed `current` directly.
        let current = lines.first().cloned();
        let cursor = usize::from(current.is_some());
        Self { lines, cursor, current, previous: None, before_previous: None, warned: false }
    }

    /// Take the next line, rotating the history as GNU rotates its buffers.
    fn advance(&mut self) {
        self.before_previous = self.previous.take();
        self.previous = self.current.take();
        self.current = self.lines.get(self.cursor).cloned();
        if self.current.is_some() {
            self.cursor += 1;
        }
    }

    /// The pair to order-check: the last two lines at EOF, else previous/current.
    fn check_pair(&self) -> (Option<&str>, Option<&str>) {
        if self.current.is_some() {
            (self.previous.as_deref(), self.current.as_deref())
        } else {
            (self.before_previous.as_deref(), self.previous.as_deref())
        }
    }
}

fn order_disordered(mode: OrderCheck, seen_unpairable: bool, input: &CommInput) -> bool {
    if mode == OrderCheck::Never || input.warned {
        return false;
    }
    if mode == OrderCheck::Default && !seen_unpairable {
        return false;
    }
    let (Some(previous), Some(current)) = input.check_pair() else { return false };
    // Byte order, matching memcmp2 rather than locale collation.
    previous.as_bytes() > current.as_bytes()
}

/// Merge two inputs into comm's three columns, applying GNU's order diagnostics.
fn run_comm(
    plan: &CommPlan,
    filesystem: &FileSystem,
    cwd: &Path,
    stdin: &[u8],
) -> Result<BuiltinOutput, FlintError> {
    let mut inputs = [
        CommInput::new(&read_text_input(filesystem, cwd, &plan.inputs[0], stdin)?),
        CommInput::new(&read_text_input(filesystem, cwd, &plan.inputs[1], stdin)?),
    ];
    let column2_prefix = if plan.suppress1 { "" } else { "\t" };
    let column3_prefix = match (plan.suppress1, plan.suppress2) {
        (false, false) => "\t\t",
        (true, true) => "",
        _ => "\t",
    };
    let mut out = String::new();
    let mut stderr = String::new();
    // The gate is global: one unpairable line anywhere enables checking for both.
    let mut seen_unpairable = false;

    while inputs[0].current.is_some() || inputs[1].current.is_some() {
        // An exhausted input is treated as holding an infinitely large line, so
        // the surviving input's remaining lines all become unpairable.
        let order = match (&inputs[0].current, &inputs[1].current) {
            (None, _) => 1,
            (_, None) => -1,
            (Some(left), Some(right)) => match left.as_bytes().cmp(right.as_bytes()) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            },
        };

        let refill;
        if order == 0 {
            if !plan.suppress3 {
                let line = inputs[0].current.clone().unwrap_or_default();
                out.push_str(&format!("{column3_prefix}{line}\n"));
            }
            refill = [true, true];
        } else {
            seen_unpairable = true;
            if order < 0 {
                if !plan.suppress1 {
                    let line = inputs[0].current.clone().unwrap_or_default();
                    out.push_str(&format!("{line}\n"));
                }
                refill = [true, false];
            } else {
                if !plan.suppress2 {
                    let line = inputs[1].current.clone().unwrap_or_default();
                    out.push_str(&format!("{column2_prefix}{line}\n"));
                }
                refill = [false, true];
            }
        }

        for (index, fill) in refill.iter().enumerate() {
            if !fill {
                continue;
            }
            inputs[index].advance();
            if !order_disordered(plan.order_check, seen_unpairable, &inputs[index]) {
                continue;
            }
            inputs[index].warned = true;
            stderr.push_str(&format!("comm: file {} is not in sorted order\n", index + 1));
            // --check-order makes the first disorder fatal, which is why the
            // trailing "input is not in sorted order" never appears for it.
            if plan.order_check == OrderCheck::Always {
                return Ok(BuiltinOutput {
                    stdout: out.into_bytes(),
                    stderr: stderr.into_bytes(),
                    code: 1,
                    cwd: cwd.to_path_buf(),
                    mutations: Vec::new(),
                });
            }
        }
    }

    // Deferred to the end: the default mode reports each file as a warning and
    // fails once, here. Diagnostics never change the columns produced.
    let code = if inputs.iter().any(|input| input.warned) {
        stderr.push_str("comm: input is not in sorted order\n");
        1
    } else {
        0
    };
    Ok(BuiltinOutput {
        stdout: out.into_bytes(),
        stderr: stderr.into_bytes(),
        code,
        cwd: cwd.to_path_buf(),
        mutations: Vec::new(),
    })
}

/// Paste corresponding lines of each input, or serialize them under `-s`.
fn run_paste(
    plan: &PastePlan,
    filesystem: &FileSystem,
    cwd: &Path,
    stdin: &[u8],
) -> Result<BuiltinOutput, FlintError> {
    let mut columns: Vec<Vec<String>> = Vec::new();
    for spec in &plan.inputs {
        let bytes = read_text_input(filesystem, cwd, spec, stdin)?;
        columns.push(String::from_utf8_lossy(&bytes).lines().map(str::to_string).collect());
    }
    let mut out = String::new();
    // The delimiter list cycles by separator position, so `-d ab` alternates the
    // gaps between columns rather than repeating one separator throughout, and
    // an empty list yields empty separators.
    if plan.serial {
        // `-s` serializes: each input collapses to a single output line whose
        // own lines are joined by the delimiter list, cycling within the input.
        for column in &columns {
            for (position, line) in column.iter().enumerate() {
                if position > 0 {
                    out.push_str(separator_at(&plan.delimiters, position - 1));
                }
                out.push_str(line);
            }
            out.push('\n');
        }
    } else {
        // Without `-s` the longest input sets the row count and an input that
        // has run out contributes an empty field. That is why an empty `-`
        // still emits the later columns behind a leading tab.
        let depth = columns.iter().map(Vec::len).max().unwrap_or(0);
        for row in 0..depth {
            for (index, column) in columns.iter().enumerate() {
                if index > 0 {
                    out.push_str(separator_at(&plan.delimiters, index - 1));
                }
                out.push_str(column.get(row).map(String::as_str).unwrap_or(""));
            }
            out.push('\n');
        }
    }
    Ok(output(out.into_bytes(), 0, cwd))
}

/// Reverse the characters within each line, preserving line order.
///
/// This is util-linux `rev` semantics (and Code Dweller's), which is *not* the
/// same as emitting a file's lines back to front.
fn run_rev(
    plan: &RevPlan,
    filesystem: &FileSystem,
    cwd: &Path,
    stdin: &[u8],
) -> Result<BuiltinOutput, FlintError> {
    let mut out = String::new();
    for spec in &plan.inputs {
        let bytes = read_text_input(filesystem, cwd, spec, stdin)?;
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
            out.extend(line.chars().rev());
            // The final line of an unterminated input must stay unterminated.
            if !unterminated || position != last {
                out.push('\n');
            }
        }
    }
    Ok(output(out.into_bytes(), 0, cwd))
}

/// Read one C44 text input, treating `-` as the command's own stdin.
fn read_text_input(
    filesystem: &FileSystem,
    cwd: &Path,
    input: &TextInput,
    stdin: &[u8],
) -> Result<Vec<u8>, FlintError> {
    match input {
        TextInput::Stdin => Ok(stdin.to_vec()),
        TextInput::File(path) => read_path(filesystem, path, cwd),
    }
}

/// A refusal the caller should render as a shell failure.
///
/// Argument errors are reported as an ordinary failure result -- status 1 plus
/// a stderr message -- rather than as a runtime error. Both shapes exist in this
/// crate, and picking the error shape here would make the two implementations
/// disagree on observable behavior for the same bad input.
pub(crate) fn refusal(message: String, cwd: &Path) -> BuiltinOutput {
    output_with_stderr(message.into_bytes(), 1, cwd)
}

/// One C44 text input operand, in the order the user wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TextInput {
    /// `-`: the command's own stdin. Not a filesystem read, so it is modelled
    /// here rather than in `reads`, keeping authorization honest.
    Stdin,
    /// An ordinary operand: a real filesystem read, authorized as one.
    File(String),
}

/// When `comm` reports disordered input.
///
/// `Default` reproduces GNU's gate: checking activates only once the merge has
/// produced an unpairable line, which is why two identical unsorted files --
/// whose every line pairs -- pass silently. The gate is global across both
/// inputs, and at end-of-file the last two lines are re-checked because an
/// unpairable line may have been discovered since the previous refill.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderCheck {
    #[default]
    Default,
    /// Always report, and treat the first report as fatal.
    Always,
    /// Never report.
    Never,
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NlPlan {
    /// `-ba`: number blank lines too.
    pub(crate) number_all: bool,
    pub(crate) inputs: Vec<TextInput>,
    /// Set when argv was rejected. Execution reports it as a shell failure
    /// instead of a runtime error, matching the other implementation.
    pub(crate) refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommPlan {
    pub(crate) order_check: OrderCheck,
    pub(crate) suppress1: bool,
    pub(crate) suppress2: bool,
    pub(crate) suppress3: bool,
    pub(crate) inputs: Vec<TextInput>,
    pub(crate) refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PastePlan {
    pub(crate) serial: bool,
    /// The `-d` list. Delimiters cycle by separator position, so a two-character
    /// list alternates between the first and second columns' gaps.
    pub(crate) delimiters: Vec<String>,
    pub(crate) inputs: Vec<TextInput>,
    pub(crate) refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RevPlan {
    pub(crate) inputs: Vec<TextInput>,
    pub(crate) refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WcPlan {
    pub(crate) line: bool,
    pub(crate) word: bool,
    pub(crate) byte: bool,
    pub(crate) paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SortPlan {
    pub(crate) reverse: bool,
    pub(crate) numeric: bool,
    pub(crate) unique: bool,
    pub(crate) paths: Vec<String>,
    /// See HeadTailPlan::refusal.
    pub(crate) refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// C54. `count` is `-c`, `text_mode` is `-a`, `after`/`before` carry the
/// `-A`/`-B` context lengths (`-C` sets both), and `include`/`exclude_dir`
/// carry the recursive-walk filters. Binary detection is CD's whole-file NUL
/// rule: any NUL byte anywhere in a source makes it binary unless `-a`.
pub(crate) struct GrepPlan {
    pub(crate) number: bool,
    pub(crate) insensitive: bool,
    pub(crate) invert: bool,
    pub(crate) fixed: bool,
    pub(crate) recursive: bool,
    pub(crate) count: bool,
    pub(crate) text_mode: bool,
    pub(crate) after: usize,
    pub(crate) before: usize,
    pub(crate) include: Vec<String>,
    pub(crate) exclude_dir: Vec<String>,
    /// C55: `-o` emits each non-empty match span.
    pub(crate) only_matching: bool,
    /// C55: `-l` names matching sources and counts FILES for status.
    pub(crate) files_with_matches: bool,
    /// C55: `-h` suppresses the filename prefix.
    pub(crate) no_prefix: bool,
    /// C55: `-E` passes the pattern through as ERE (with the observed
    /// backreference refusal); the default and `-G` dialect is BRE.
    pub(crate) extended: bool,
    pub(crate) pattern: Option<String>,
    pub(crate) paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LsPlan {
    pub(crate) options: LsOptions,
    pub(crate) targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MkdirPlan {
    pub(crate) parents: bool,
    pub(crate) paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RmPlan {
    pub(crate) force: bool,
    pub(crate) recursive: bool,
    pub(crate) paths: Vec<String>,
    pub(crate) recursive_targets: Vec<Vec<PathBuf>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TouchPlan {
    pub(crate) timestamp: Option<String>,
    pub(crate) paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CpPlan {
    pub(crate) recursive: bool,
    pub(crate) paths: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MvPlan {
    pub(crate) paths: Option<(String, String)>,
}

/// C40. `operands` keeps every non-option argument so a wrong operand count
/// can be reported as a shell result, and `labels` carries `--label`
/// overrides. Unified output is the only mode, so there is no format field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffPlan {
    pub(crate) operands: Vec<String>,
    pub(crate) labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DuPlan {
    pub(crate) targets: Vec<String>,
    pub(crate) summarize: bool,
    pub(crate) human_readable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DuTraversalSnapshot {
    pub(crate) targets: Vec<DuTargetSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DuTargetSnapshot {
    pub(crate) display: String,
    pub(crate) bytes: u64,
    pub(crate) is_directory: bool,
    pub(crate) entries_postorder: Vec<DuEntrySnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DuEntrySnapshot {
    pub(crate) display: String,
    pub(crate) bytes: u64,
    pub(crate) is_directory: bool,
}

/// One checksum operand, in the order the user wrote it.
///
/// C33 / B-13: `md5sum` and `sha256sum` are the same tool over two algorithms,
/// so they share ONE plan and differ only in the digest. They are also
/// multi-operand, which is what makes per-operand continuation observable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HashAlgorithm {
    Md5,
    Sha256,
}

impl HashAlgorithm {
    /// Hex digest of `bytes`, lowercase and unpadded — the spelling both GNU
    /// tools print.
    fn digest(self, bytes: &[u8]) -> String {
        match self {
            Self::Md5 => format!("{:x}", Md5::digest(bytes)),
            Self::Sha256 => format!("{:x}", Sha256::digest(bytes)),
        }
    }
}

/// One input to a checksum run, in the order it was written.
///
/// `Stdin`/`Empty` carry the LABEL because a checksum line ends in the operand
/// exactly as the user spelled it: `sha256sum /dev/stdin` prints
/// `...  /dev/stdin`, not `...  -`. Collapsing both spellings to one variant
/// with a fixed label would silently mislabel one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HashInput {
    /// `-` or `/dev/stdin`: the command's own stdin, labelled as written.
    Stdin(String),
    /// `/dev/null`: an input that is always empty. Not a filesystem read.
    Empty(String),
    /// An ordinary operand: a real filesystem read, and authorized as one.
    File(String),
}

impl HashInput {
    /// The operand as written — the right-hand column of the checksum line.
    fn label(&self) -> &str {
        match self {
            Self::Stdin(label) | Self::Empty(label) | Self::File(label) => label,
        }
    }
}

/// The interpretation `md5sum`/`sha256sum` will execute.
///
/// An EMPTY operand list means "no operand given", which digests stdin — the
/// same distinction `CatPlan` keeps (C28), and the reason this is a list and
/// not a single optional path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HashPlan {
    pub(crate) algorithm: HashAlgorithm,
    pub(crate) inputs: Vec<HashInput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TestPlan {
    File {
        operator: String,
        path: String,
    },
    String {
        left: String,
        operator: String,
        right: String,
    },
    Numeric {
        left: i64,
        operator: String,
        right: i64,
    },
    /// C30: `test`/`[` with no operand is false (status 1), not a refusal --
    /// the executed reference answers `[` alone with status 1.
    NoArgs,
    /// C30: one operand is a nonempty-string test: nonempty is true, empty is
    /// false. `]` operands are filtered before this grammar runs.
    Single(String),
}

/// C42. `env` with no child prints the merged environment; with assignments
/// only it prints the merge without mutating the shell; with a child word it
/// dispatches that command under the overlay. `--policy` (alone) prints the
/// environment-policy notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnvPlan {
    pub(crate) policy: bool,
    pub(crate) assignments: Vec<(String, String)>,
    pub(crate) child: Option<(String, Vec<String>)>,
}

/// C43. `date` renders the current time; `-u` switches to UTC and `+FORMAT`
/// selects an explicit strftime-style format. Unknown specifiers are refused
/// at interpretation, before anything renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DatePlan {
    pub(crate) utc: bool,
    pub(crate) format: Option<String>,
}

/// C43. `seq` keeps its operands as written: operand-count problems are shell
/// results (status 1 plus stderr), while unparseable operands refuse as
/// `ExecutionFailed` at execution -- the observed reference splits the two,
/// and both outcomes stay reachable from one argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SeqPlan {
    pub(crate) operands: Vec<String>,
    pub(crate) shell_refusal: Option<String>,
}

/// C43/C47. `timeout` runs its child under a deadline and reports 124 when
/// the deadline fires. The child is dispatched by the runtime, which owns
/// both the async capability path and the authorization of builtin children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TimeoutPlan {
    pub(crate) seconds_raw: String,
    pub(crate) child_head: String,
    pub(crate) child_args: Vec<String>,
}

/// Interpret the target-bearing part of a builtin argv without reading files,
/// running commands, or mutating state.
///
/// The returned targets are the targets the corresponding builtin actually
/// consumes. A builtin that accepts more operands syntactically but only uses
/// the first one (`head`, `tail`, `wc`, and `sort`) contributes only that first
/// target. Invalid option/shape errors are returned so the caller can fail
/// before authorization or execution.
pub(crate) fn interpret_builtin_effects(
    name: &str,
    args: &[String],
) -> Result<BuiltinEffects, FlintError> {
    interpret_builtin_effects_with_home(name, args, None)
}

/// The interpreter with the shell's HOME in hand: `cd` with no argument
/// targets HOME (D-14), and authorization must see the same target the builtin
/// will consume -- declaring `.` while executing HOME would authorize a path
/// the command never reads (B-28). Callers without a shell environment pass
/// `None`, which falls back to `.` exactly as embedded does when HOME is
/// unset.
pub(crate) fn interpret_builtin_effects_with_home(
    name: &str,
    args: &[String],
    home: Option<&str>,
) -> Result<BuiltinEffects, FlintError> {
    let mut effects = BuiltinEffects::default();
    match name {
        "cd" => {
            let target = parse_cd_target(args, home);
            // The reference never authorizes a literal `-` as a path: dash is
            // the stdin sentinel, not a directory (its authorization closure
            // skips exactly `value != "-"`), so executing `cd -` finds no
            // grant and the IO layer refuses with a denial instead of reporting
            // a missing directory. Every other target is declared as written.
            if target != "-" {
                effects.reads.push(target.clone());
            }
            effects.cd_target = Some(target);
        }
        "cat" => {
            let plan = parse_cat_plan(args)?;
            // Only REAL filesystem operands are declared for authorization.
            // `-` and `/dev/null` are inputs the runtime already holds; giving
            // them a filesystem grant would authorize a path nothing reads.
            effects.reads.extend(plan.inputs.iter().filter_map(|input| match input {
                CatInput::File(path) => Some(path.clone()),
                CatInput::Stdin | CatInput::Empty => None,
            }));
            effects.cat_plan = Some(plan);
        }
        "head" | "tail" => {
            let mut plan = text_coreutils::parse_head_tail(name, args)?;
            // Every real operand is declared as a read BEFORE the
            // multi-operand refusal, so authorization runs first and a
            // denied operand outranks the refusal (D-17). The refusal
            // itself is deferred to execution, which reads no bytes.
            effects.reads.extend(plan.paths.iter().filter(|p| text_coreutils::real_path(p)).cloned());
            if plan.paths.len() > 1 {
                plan.refusal = Some("head/tail with multiple files".to_string());
            }
            effects.head_tail_plan = Some(plan);
        }
        "nl" => {
            let plan = parse_nl_plan(args);
            // A rejected argv declares no reads: execution refuses before any
            // operand is opened.
            if plan.refusal.is_none() {
                effects.reads.extend(declared_text_reads(&plan.inputs));
            }
            effects.nl_plan = Some(plan);
        }
        "comm" | "paste" | "rev" => {
            // These share one operand grammar: options are stripped, `-` means
            // stdin, and everything else is a declared filesystem read.
            let mut order_check = OrderCheck::Default;
            let mut serial = false;
            let mut delimiters: Vec<String> = vec!["\t".to_string()];
            let mut refusal: Option<String> = None;
            let mut suppress = (false, false, false);
            let mut inputs = Vec::new();
            let mut options = true;
            // `-d` consumes the following operand, so the walk is indexed rather than a
            // plain iterator. Every character of the list is kept: GNU cycles
            // through them by separator position rather than using only the first.
            let mut index = 0usize;
            while index < args.len() {
                let arg = args[index].as_str();
                if options && arg == "--" {
                    options = false;
                    index += 1;
                    continue;
                }
                if options && arg == "--check-order" && name == "comm" {
                    order_check = OrderCheck::Always;
                    index += 1;
                    continue;
                }
                if options && arg == "--nocheck-order" && name == "comm" {
                    order_check = OrderCheck::Never;
                    index += 1;
                    continue;
                }
                if options && arg == "-s" && name == "paste" {
                    serial = true;
                    index += 1;
                    continue;
                }
                if options && arg == "-d" && name == "paste" {
                    // `-d` consumes the following argument even when it is empty
                    // or looks like a filename, which is what makes `-d ''` and
                    // `-d file` behave as the reference does.
                    let Some(raw) = args.get(index + 1) else {
                        refusal = Some("paste: option requires an argument -- 'd'\n".to_string());
                        break;
                    };
                    match expand_delimiters(raw) {
                        Ok(expanded) => delimiters = expanded,
                        Err(reason) => {
                            refusal = Some(format!("paste: {reason}\n"));
                            break;
                        }
                    }
                    index += 2;
                    continue;
                }
                if options && arg.len() > 1 && arg.starts_with('-') {
                    // Column selectors may be bundled, as in `-12`.
                    if name == "comm"
                        && arg[1..].bytes().all(|byte| matches!(byte, b'1' | b'2' | b'3'))
                    {
                        for byte in arg[1..].bytes() {
                            match byte {
                                b'1' => suppress.0 = true,
                                b'2' => suppress.1 = true,
                                _ => suppress.2 = true,
                            }
                        }
                        index += 1;
                        continue;
                    }
                    refusal = Some(format!("{name}: unrecognized option '{arg}'\n"));
                    break;
                }
                inputs.push(if arg == "-" {
                    TextInput::Stdin
                } else {
                    TextInput::File(arg.to_string())
                });
                index += 1;
            }
            // A rejected argv declares no reads: execution refuses before any
            // operand is opened, so authorization and dispatch agree.
            let reads = if refusal.is_some() { Vec::new() } else { declared_text_reads(&inputs) };
            match name {
                "comm" => {
                    if refusal.is_none() && inputs.len() != 2 {
                        refusal = Some("comm: expected exactly two files\n".to_string());
                    }
                    effects.reads.extend(reads);
                    effects.comm_plan = Some(CommPlan {
                        order_check,
                        suppress1: suppress.0,
                        suppress2: suppress.1,
                        suppress3: suppress.2,
                        inputs,
                        refusal,
                    });
                }
                "paste" => {
                    effects.reads.extend(reads);
                    effects.paste_plan =
                        Some(PastePlan { serial, delimiters, inputs, refusal });
                }
                _ => {
                    effects.reads.extend(reads);
                    effects.rev_plan = Some(RevPlan { inputs, refusal });
                }
            }
        }
        "wc" => {
            let plan = text_coreutils::parse_wc(args)?;
            effects.reads.extend(plan.paths.iter().filter(|p| text_coreutils::real_path(p)).cloned());
            effects.wc_plan = Some(plan);
        }
        "diff" => {
            let plan = parse_diff_plan(args)?;
            // Only real filesystem operands are declared; `-` is stdin, which
            // the runtime already holds.
            effects.reads.extend(
                plan.operands
                    .iter()
                    .filter(|path| text_coreutils::real_path(path))
                    .cloned(),
            );
            effects.diff_plan = Some(plan);
        }
        "cut" => {
            let plan = text_coreutils::parse_cut(args)?;
            effects.reads.extend(
                plan.paths
                    .iter()
                    .filter(|path| text_coreutils::real_path(path))
                    .cloned(),
            );
            effects.cut_plan = Some(plan);
        }
        "tr" => {
            // `tr` operands are character sets, never paths, so it declares no
            // reads at all.
            effects.tr_plan = Some(text_coreutils::parse_tr(args)?);
        }
        "tee" => {
            let plan = text_coreutils::parse_tee(args)?;
            // tee is the one C41 head that writes, so its targets are declared
            // as writes before execution.
            effects.writes.extend(plan.paths.iter().cloned());
            effects.tee_plan = Some(plan);
        }
        "du" => {
            let plan = parse_du_plan(args)?;
            effects.reads.extend(plan.targets.iter().cloned());
            effects.du_plan = Some(plan);
        }
        "sort" => {
            let mut plan = text_coreutils::parse_sort(args)?;
            // Every real operand is declared as a read BEFORE the
            // multi-operand refusal, so authorization runs first and a
            // denied operand outranks the refusal (D-17). The refusal
            // itself is deferred to execution, which reads no bytes.
            effects.reads.extend(plan.paths.iter().filter(|p| text_coreutils::real_path(p)).cloned());
            if plan.paths.len() > 1 {
                plan.refusal = Some("sort with multiple files".to_string());
            }
            effects.sort_plan = Some(plan);
        }
        "uniq" => {
            let mut plan = text_coreutils::parse_uniq(args)?;
            // Every real operand is declared as a read BEFORE the
            // multi-operand refusal, so authorization runs first and a
            // denied operand outranks the refusal (D-17). The refusal
            // itself is deferred to execution, which reads no bytes.
            effects.reads.extend(plan.paths.iter().filter(|p| text_coreutils::real_path(p)).cloned());
            if plan.paths.len() > 1 {
                plan.refusal = Some("uniq with output files".to_string());
            }
            effects.uniq_plan = Some(plan);
        }
        "grep" => {
            let plan = parse_grep_plan(args)?;
            effects.reads = plan.paths.clone();
            effects.grep_plan = Some(plan);
        }
        "sha256sum" | "md5sum" => {
            let algorithm = if name == "md5sum" {
                HashAlgorithm::Md5
            } else {
                HashAlgorithm::Sha256
            };
            let plan = parse_hash_plan(algorithm, args)?;
            // Same rule as `cat` (C28): pseudo-inputs are inputs the runtime
            // already holds, not filesystem paths, so they produce NO grant.
            effects.reads.extend(plan.inputs.iter().filter_map(|input| match input {
                HashInput::File(path) => Some(path.clone()),
                HashInput::Stdin(_) | HashInput::Empty(_) => None,
            }));
            effects.sha256_plan = Some(plan);
        }
        "ls" | "dir" => {
            let (options, paths) = parse_ls_args(args)?;
            let targets = if paths.is_empty() {
                vec![".".into()]
            } else {
                paths
            };
            effects.reads = targets.clone();
            effects.ls_plan = Some(LsPlan { options, targets });
        }
        "mkdir" | "md" => {
            let plan = parse_mkdir_plan(args)?;
            effects.writes = plan.paths.clone();
            effects.mkdir_plan = Some(plan);
        }
        "touch" => {
            let plan = parse_touch_plan(args)?;
            effects.writes = plan.paths.clone();
            effects.touch_plan = Some(plan);
        }
        "rm" => {
            let plan = parse_rm_plan(args)?;
            effects.deletes = plan.paths.clone();
            effects.rm_plan = Some(plan);
        }
        "cp" => {
            let plan = parse_cp_plan(args)?;
            if let Some((source, destination)) = &plan.paths {
                effects.reads.push(source.clone());
                effects.writes.push(destination.clone());
            }
            effects.cp_plan = Some(plan);
        }
        // C56: the DOS move/ren/rename aliases share mv's plan and declared
        // effects verbatim (CD's mv|move|ren|rename gate: Delete source +
        // Write destination when two operands are present).
        "mv" | "move" | "ren" | "rename" => {
            let plan = parse_mv_plan(args)?;
            if let Some((source, destination)) = &plan.paths {
                effects.reads.push(source.clone());
                effects.deletes.push(source.clone());
                effects.writes.push(destination.clone());
            }
            effects.mv_plan = Some(plan);
        }
        // C56: `copy` aliases cp but is narrower -- every dash-flag is refused
        // (CD d4: "cp flag -r (supported: )"), slash tokens stay operands
        // (CD c1: three operands -> the cp arity failure), and the arity
        // failure is deferred to execution exactly like cp's.
        "copy" => {
            for arg in args {
                if arg == "--" {
                    break;
                }
                if !arg.starts_with('-') || arg == "-" {
                    continue;
                }
                let construct = format!("cp flag {arg} (supported: )");
                return Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    format!(
                        "Flint does not support {construct}; rewrite using the supported batch-shell subset"
                    ),
                )
                .construct(construct));
            }
            let operands: Vec<String> = args
                .iter()
                .filter(|arg| !arg.starts_with('-') || arg.as_str() == "-")
                .cloned()
                .collect();
            let plan = CpPlan {
                recursive: false,
                paths: (operands.len() == 2)
                    .then(|| (operands[0].clone(), operands[1].clone())),
            };
            if let Some((source, destination)) = &plan.paths {
                effects.reads.push(source.clone());
                effects.writes.push(destination.clone());
            }
            effects.cp_plan = Some(plan);
        }
        // C56: `del`/`erase` keep their own flag scan (no unknown-flag
        // rejection -- CD ignores unrecognized dash clusters) and declare
        // Delete on the top operands only, never tree contents.
        "del" | "erase" => {
            let recursive = args.iter().any(|arg| {
                arg == "--recursive"
                    || (arg.starts_with('-') && arg != "-" && arg[1..].contains(['r', 'R']))
            });
            let force = args.iter().any(|arg| {
                arg == "--force"
                    || (arg.starts_with('-') && arg != "-" && arg[1..].contains('f'))
            });
            let paths: Vec<String> = args
                .iter()
                .filter(|arg| !arg.starts_with('-') || arg.as_str() == "-")
                .cloned()
                .collect();
            effects.deletes = paths.clone();
            effects.del_plan = Some(DelPlan { recursive, force, paths });
        }
        // C56: `findstr` is an owned grep shim; /I -> -i and /N -> -n are
        // translated before grep's parser runs (CD a10-b4).
        "findstr" => {
            let translated = findstr_to_grep_args(args);
            let plan = parse_grep_plan(&translated)?;
            effects.reads = plan.paths.clone();
            effects.grep_plan = Some(plan);
        }
        "find" => {
            let plan = crate::find::parse_find(args)?;
            effects.reads = plan.starts.clone();
            effects.find_plan = Some(plan);
        }
        // C45. A disk-space query declares no file effects; the operand only
        // names the volume to query. realpath declares every operand. The
        // -f form of readlink declares NOTHING — the executed reference
        // refuses its access as an undeclared Read effect. stat declares
        // only its final operand, which is why the flag-value form leaves
        // the format operand undeclared.
        "df" => {}
        "realpath" => {
            effects.reads.extend(args.iter().cloned());
        }
        "readlink" => {
            if args.first().map(String::as_str) != Some("-f") {
                effects.reads.extend(args.iter().cloned());
            }
        }
        "stat" => {
            if let Some(last) = args.last() {
                effects.reads.push(last.clone());
            }
        }
        // C46: ps observes and kill signals only Flint's own registry — no
        // filesystem effects for either.
        "ps" | "kill" => {}
        // C57. sed declares its file operand as a read; -i additionally
        // declares the in-place write and any -i.bak backup write before
        // execution.
        "sed" => {
            let invocation = sed_awk::parse_sed_args(args)?;
            if let Some(file) = &invocation.file {
                effects.reads.push(file.clone());
            }
            if invocation.plan.in_place {
                if let Some(file) = &invocation.file {
                    effects.writes.push(file.clone());
                    if !invocation.plan.backup_suffix.is_empty() {
                        effects.writes.push(format!("{file}{}", invocation.plan.backup_suffix));
                    }
                }
            }
            effects.sed_plan = Some(invocation);
        }
        // C58. awk declares only its file operand as a read — the executed
        // receipt confirmed a redirection program refuses and writes nothing.
        "awk" => {
            let invocation = sed_awk::parse_awk_args(args)?;
            if let Some(file) = &invocation.file {
                effects.reads.push(file.clone());
            }
            effects.awk_plan = Some(invocation);
        }
        "test" | "[" => {
            let plan = parse_test_plan(args)?;
            if let TestPlan::File { path, .. } = &plan {
                effects.reads.push(path.clone());
            }
            effects.test_plan = Some(plan);
        }
        // C42/C43 discovery, environment, and time commands declare no
        // filesystem effects. `env` and `timeout` carry their plans to the
        // runtime dispatcher, which authorizes and runs their children.
        "which" | "type" | "sleep" => {}
        "date" => {
            effects.date_plan = Some(parse_date_plan(args)?);
        }
        "seq" => {
            effects.seq_plan = Some(parse_seq_plan(args)?);
        }
        "env" => {
            effects.env_plan = Some(parse_env_plan(args)?);
        }
        "timeout" => {
            effects.timeout_plan = Some(parse_timeout_plan(args)?);
        }
        // These commands either consume stdin, have no filesystem target, or
        // are broker-dispatched by the runtime with their own plan.
        _ => {}
    }
    Ok(effects)
}

/// C42. `env --policy` (alone) selects the notice; otherwise every `K=V`
/// word is an assignment until the first non-assignment word, which becomes
/// the child command and everything after it the child's argv. This is the
/// observed reference rule: `env -u FOO echo hi` treats `-u` as the child
/// command name, which the capability projection then refuses.
fn parse_env_plan(args: &[String]) -> Result<EnvPlan, FlintError> {
    if args.len() == 1 && args[0] == "--policy" {
        return Ok(EnvPlan {
            policy: true,
            assignments: Vec::new(),
            child: None,
        });
    }
    let mut assignments = Vec::new();
    let mut child: Option<(String, Vec<String>)> = None;
    for arg in args {
        match &mut child {
            None => {
                if let Some((key, value)) = arg.split_once('=') {
                    if !key.is_empty() {
                        assignments.push((key.to_string(), value.to_string()));
                        continue;
                    }
                }
                child = Some((arg.clone(), Vec::new()));
            }
            Some((_, rest)) => rest.push(arg.clone()),
        }
    }
    Ok(EnvPlan {
        policy: false,
        assignments,
        child,
    })
}

/// C43. `date` accepts `-u` and one `+FORMAT`; anything else refuses with the
/// observed supported-forms message.
fn parse_date_plan(args: &[String]) -> Result<DatePlan, FlintError> {
    let mut utc = false;
    let mut format: Option<String> = None;
    for arg in args {
        if arg == "-u" && format.is_none() && !utc {
            utc = true;
            continue;
        }
        if let Some(spec) = arg.strip_prefix('+') {
            if format.is_some() {
                return Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    format!("date supports -u and +FORMAT; got {arg}"),
                ));
            }
            translate_strftime(spec, "date")?;
            format = Some(spec.to_string());
            continue;
        }
        return Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!("date supports -u and +FORMAT; got {arg}"),
        ));
    }
    Ok(DatePlan { utc, format })
}

/// C43. Operand-count problems are recorded as the shell result they become;
/// operand VALUES are parsed at execution so an unparseable operand can still
/// refuse as `ExecutionFailed` exactly as observed.
fn parse_seq_plan(args: &[String]) -> Result<SeqPlan, FlintError> {
    let shell_refusal = if args.len() > 3 {
        Some("seq: expected 1-3 numeric operands\n".to_string())
    } else {
        None
    };
    Ok(SeqPlan {
        operands: args.to_vec(),
        shell_refusal,
    })
}

/// C43/C47. `timeout DURATION COMMAND...`: the duration stays raw (parsed at
/// dispatch so an invalid duration refuses where the reference refuses) and
/// the child is recorded for the runtime dispatcher.
/// C45. The executed reference's stat rendering: two-space indents, the
/// byte size and kind on one tab-separated line, the mtime as RFC 3339 in
/// UTC, and the read-only attribute as the Access line.
fn render_stat(name: &str, metadata: &std::fs::Metadata) -> String {
    let kind = if metadata.is_dir() { "directory" } else { "regular file" };
    let modified = metadata
        .modified()
        .ok()
        .map(|m| chrono::DateTime::<chrono::Utc>::from(m).to_rfc3339())
        .unwrap_or_else(|| "unknown".to_string());
    let access = if metadata.permissions().readonly() { "read-only" } else { "read-write" };
    format!("  File: {name}\n  Size: {}\t{kind}\nModify: {modified}\nAccess: {access}\n", metadata.len())
}

pub(crate) fn parse_timeout_plan(args: &[String]) -> Result<TimeoutPlan, FlintError> {
    let Some(seconds_raw) = args.first().cloned() else {
        return Ok(TimeoutPlan {
            seconds_raw: String::new(),
            child_head: String::new(),
            child_args: Vec::new(),
        });
    };
    let child_head = args.get(1).cloned().unwrap_or_default();
    let child_args = args[2.min(args.len())..].to_vec();
    Ok(TimeoutPlan {
        seconds_raw,
        child_head,
        child_args,
    })
}

/// Interpret `cat`'s operands into the ordered input list it will execute.
///
/// Three operand spellings are inputs rather than paths, and each has to be
/// recognized BEFORE it becomes a filesystem grant:
///
/// - no operand at all — the command reads its own stdin;
/// - `-` or `/dev/stdin` — stdin again, at this operand's position;
/// - `/dev/null` — an always-empty input.
///
/// Everything else is an ordinary file operand. `cat` reads no flags, so a
/// `-`-prefixed word is either the stdin operand or a refusal: it is never
/// silently dropped. `--` ends option parsing, exactly as it does for `ls` and
/// `du` here, so `cat -- -weird` names a file called `-weird`.
fn parse_cat_plan(args: &[String]) -> Result<CatPlan, FlintError> {
    let mut inputs = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            return Err(unsupported_option(arg));
        }
        inputs.push(match arg.as_str() {
            "-" | "/dev/stdin" => CatInput::Stdin,
            "/dev/null" => CatInput::Empty,
            path => CatInput::File(path.to_string()),
        });
    }
    Ok(CatPlan { inputs })
}

/// The cd operand exactly as embedded reads it (D-14): the FIRST argument --
/// never an option scan, never more than one -- else the shell's HOME, else
/// `.`. Nothing here refuses: `cd -x sub2` tries to enter `-x`, `cd a b`
/// tries to enter `a`, `cd --` tries to enter `--`, and each reports the
/// operand as written when it fails. An empty first argument stays empty (the
/// reference rejects `cd ''` as a null directory before touching the
/// filesystem); HOME is consulted only when there is no argument at all.
fn parse_cd_target(args: &[String], home: Option<&str>) -> String {
    args.first()
        .cloned()
        .or_else(|| home.map(str::to_string))
        .unwrap_or_else(|| ".".to_string())
}

/// The observed CD grep supported-flag list, verbatim from the executed
/// C55 receipt (g4/g5). `--exclude` is deliberately absent: it is dead code
/// in the reference (the flag guard refuses it before grep() runs), so ST
/// refuses it too instead of honoring the unreachable parser intent.
const GREP_SUPPORTED_FLAGS: &str = "-i --ignore-case -v --invert-match -n --line-number -c --count -l --files-with-matches -h --no-filename -r -R --recursive --exclude-dir --include -E --extended-regexp -F --fixed-strings -G --basic-regexp -A --after-context -B --before-context -C --context -o --only-matching -a --text";

fn grep_flag_refusal(arg: &str) -> FlintError {
    let construct = format!("grep flag {arg} (supported: {GREP_SUPPORTED_FLAGS})");
    FlintError::new(
        ErrorCode::UnsupportedConstruct,
        format!(
            "Flint does not support {construct}; rewrite using the supported batch-shell subset"
        ),
    )
    .construct(construct)
}

fn grep_count_refusal(flag: &str) -> FlintError {
    let construct = format!("grep {flag} with a non-numeric count");
    FlintError::new(
        ErrorCode::UnsupportedConstruct,
        format!(
            "Flint does not support {construct}; rewrite using the supported batch-shell subset"
        ),
    )
    .construct(construct)
}

fn parse_grep_count(text: &str, flag: &str) -> Result<usize, FlintError> {
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        if let Ok(count) = text.parse::<usize>() {
            return Ok(count);
        }
    }
    Err(grep_count_refusal(flag))
}

/// C55 dialect rows (a1/a2/a6): the default and `-G` dialect is BRE, so the
/// unescaped `( ) { } + ? |` metacharacters are literals and the escaped
/// `\(+\){+}...` forms are the ERE operators. Translate BRE to the ERE
/// syntax the regex crate compiles.
fn bre_to_ere(pattern: &str) -> String {
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some(next) if matches!(next, '(' | ')' | '{' | '}' | '+' | '?' | '|') => {
                    chars.next();
                    out.push(next);
                }
                Some(next) => {
                    chars.next();
                    out.push('\\');
                    out.push(next);
                }
                None => out.push('\\'),
            }
            continue;
        }
        if matches!(ch, '(' | ')' | '{' | '}' | '+' | '?' | '|') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// C55 a4: `-E` refuses backreferences with the observed construct.
fn find_backreference(pattern: &str) -> Option<char> {
    let bytes = pattern.as_bytes();
    for index in 0..bytes.len().saturating_sub(1) {
        if bytes[index] == b'\\'
            && bytes[index + 1].is_ascii_digit()
            && bytes[index + 1] != b'0'
        {
            return Some(bytes[index + 1] as char);
        }
    }
    None
}

/// `-F -o` spans: non-overlapping fixed-string occurrences, ASCII
/// case-insensitive when `-i` is set.
fn fixed_spans(needle: &str, hay: &str, insensitive: bool) -> Vec<(usize, usize)> {
    let needle_bytes = needle.as_bytes();
    let hay_bytes = hay.as_bytes();
    let mut spans = Vec::new();
    if needle_bytes.is_empty() {
        return spans;
    }
    let mut start = 0usize;
    while start + needle_bytes.len() <= hay_bytes.len() {
        let candidate = &hay_bytes[start..start + needle_bytes.len()];
        let hit = if insensitive {
            candidate
                .iter()
                .zip(needle_bytes)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        } else {
            candidate == needle_bytes
        };
        if hit {
            spans.push((start, start + needle_bytes.len()));
            start += needle_bytes.len();
        } else {
            start += 1;
        }
    }
    spans
}

fn parse_grep_plan(args: &[String]) -> Result<GrepPlan, FlintError> {
    // C54: combined short flags (`-rn`, `-rc`) are observed CD run forms;
    // `A`/`B`/`C` take a context length attached (`-A1`) or as the next
    // argument (`-A 1`). C55 pins the full observed surface: `-o`, `-l`,
    // `-h`, the -E/-F/-G dialects, and the verbatim refusal for anything
    // outside the advertised list — including `--exclude`, which is dead
    // code in the CD reference (g4/g5) and must refuse, not filter.
    let mut plan = GrepPlan {
        number: false,
        insensitive: false,
        invert: false,
        fixed: false,
        recursive: false,
        count: false,
        text_mode: false,
        after: 0,
        before: 0,
        include: Vec::new(),
        exclude_dir: Vec::new(),
        only_matching: false,
        files_with_matches: false,
        no_prefix: false,
        extended: false,
        pattern: None,
        paths: Vec::new(),
    };
    let mut saw_pattern = false;
    let mut index = 0usize;
    while index < args.len() {
        let value = args[index].as_str();
        let mut consumed_next = false;
        if let Some(rest) = value.strip_prefix("--include=") {
            plan.include.push(rest.to_string());
        } else if value == "--include" {
            match args.get(index + 1) {
                Some(next) => {
                    plan.include.push(next.clone());
                    consumed_next = true;
                }
                None => return Err(grep_flag_refusal(value)),
            }
        } else if let Some(rest) = value.strip_prefix("--exclude-dir=") {
            plan.exclude_dir.push(rest.to_string());
        } else if value == "--exclude-dir" {
            match args.get(index + 1) {
                Some(next) => {
                    plan.exclude_dir.push(next.clone());
                    consumed_next = true;
                }
                None => return Err(grep_flag_refusal(value)),
            }
        } else if value == "--ignore-case" {
            plan.insensitive = true;
        } else if value == "--invert-match" {
            plan.invert = true;
        } else if value == "--line-number" {
            plan.number = true;
        } else if value == "--count" {
            plan.count = true;
        } else if value == "--files-with-matches" {
            plan.files_with_matches = true;
        } else if value == "--no-filename" {
            plan.no_prefix = true;
        } else if value == "--recursive" {
            plan.recursive = true;
        } else if value == "--extended-regexp" {
            plan.extended = true;
        } else if value == "--fixed-strings" {
            plan.fixed = true;
        } else if value == "--basic-regexp" {
            // The basic dialect is the default translation.
        } else if value == "--only-matching" {
            plan.only_matching = true;
        } else if value == "--text" {
            plan.text_mode = true;
        } else if let Some(rest) = value.strip_prefix("--after-context=") {
            plan.after = parse_grep_count(rest, "--after-context")?;
        } else if let Some(rest) = value.strip_prefix("--before-context=") {
            plan.before = parse_grep_count(rest, "--before-context")?;
        } else if let Some(rest) = value.strip_prefix("--context=") {
            let count = parse_grep_count(rest, "--context")?;
            plan.after = count;
            plan.before = count;
        } else if value.starts_with("--") {
            // C55 g4/g5: refused with the verbatim observed construct.
            return Err(grep_flag_refusal(value));
        } else if value.starts_with('-') && value.len() > 1 {
            let chars: Vec<char> = value.chars().skip(1).collect();
            let mut cursor = 0usize;
            while cursor < chars.len() {
                match chars[cursor] {
                    'n' => plan.number = true,
                    'i' => plan.insensitive = true,
                    'v' => plan.invert = true,
                    'E' => plan.extended = true,
                    'F' => plan.fixed = true,
                    'G' => {}
                    'R' | 'r' => plan.recursive = true,
                    'c' => plan.count = true,
                    'a' => plan.text_mode = true,
                    'o' => plan.only_matching = true,
                    'l' => plan.files_with_matches = true,
                    'h' => plan.no_prefix = true,
                    'A' | 'B' | 'C' => {
                        let flag = chars[cursor];
                        let rest: String = chars[cursor + 1..].iter().collect();
                        let (count, ate_next) = if !rest.is_empty() {
                            if !rest.bytes().all(|byte| byte.is_ascii_digit()) {
                                return Err(grep_count_refusal(&format!("-{flag}")));
                            }
                            (
                                rest.parse::<usize>()
                                    .map_err(|_| grep_count_refusal(&format!("-{flag}")))?,
                                false,
                            )
                        } else {
                            match args.get(index + 1) {
                                Some(next) => match next.parse::<usize>() {
                                    Ok(count) => (count, true),
                                    Err(_) => {
                                        return Err(grep_count_refusal(&format!("-{flag}")))
                                    }
                                },
                                None => return Err(grep_flag_refusal(value)),
                            }
                        };
                        match flag {
                            'A' => plan.after = count,
                            'B' => plan.before = count,
                            _ => {
                                plan.after = count;
                                plan.before = count;
                            }
                        }
                        if ate_next {
                            consumed_next = true;
                        }
                        break;
                    }
                    _ => return Err(grep_flag_refusal(value)),
                }
                cursor += 1;
            }
        } else if !saw_pattern {
            saw_pattern = true;
            plan.pattern = Some(value.to_string());
        } else {
            plan.paths.push(value.to_string());
        }
        index += consumed_next as usize + 1;
    }
    Ok(plan)
}

/// Everything else is an ordinary file operand.
///
/// Checksums read no flags (`--binary`/`--tag` are not offered), so a
/// `-`-prefixed word is either the stdin operand or a refusal: it is never
/// silently dropped, and never mistaken for a file literally named `-`.
/// `--` ends option parsing exactly as it does for `cat`, so
/// `sha256sum -- -weird` names a file called `-weird`.
///
/// The single-operand restriction that used to live here ("accepts one file or
/// stdin") was the divergence C33 closed: the reference digests every operand
/// it can read, in argument order.
fn parse_hash_plan(
    algorithm: HashAlgorithm,
    args: &[String],
) -> Result<HashPlan, FlintError> {
    let mut inputs = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            return Err(unsupported_option(arg));
        }
        inputs.push(match arg.as_str() {
            "-" | "/dev/stdin" => HashInput::Stdin(arg.clone()),
            "/dev/null" => HashInput::Empty(arg.clone()),
            path => HashInput::File(path.to_string()),
        });
    }
    Ok(HashPlan { algorithm, inputs })
}

fn parse_mkdir_plan(args: &[String]) -> Result<MkdirPlan, FlintError> {
    let mut parents = false;
    let mut paths = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && matches!(arg.as_str(), "-p" | "--parents") {
            parents = true;
        } else if options && arg.starts_with('-') && arg != "-" {
            return Err(unsupported_option(arg));
        } else {
            paths.push(arg.clone());
        }
    }
    Ok(MkdirPlan { parents, paths })
}

fn parse_touch_plan(args: &[String]) -> Result<TouchPlan, FlintError> {
    let mut timestamp = None;
    let mut paths = Vec::new();
    let mut options = true;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if options && arg == "--" {
            options = false;
            index += 1;
        } else if options && arg == "-t" {
            let Some(value) = args.get(index + 1) else {
                return Err(FlintError::new(
                    ErrorCode::ExecutionFailed,
                    "touch: option requires an argument -- 't'",
                ));
            };
            timestamp.get_or_insert_with(|| value.clone());
            index += 2;
        } else if options && arg.starts_with('-') && arg != "-" {
            return Err(unsupported_option(arg));
        } else {
            paths.push(arg.clone());
            index += 1;
        }
    }
    Ok(TouchPlan { timestamp, paths })
}

fn parse_rm_plan(args: &[String]) -> Result<RmPlan, FlintError> {
    let mut force = false;
    let mut recursive = false;
    let mut paths = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && matches!(arg.as_str(), "--force") {
            force = true;
        } else if options && matches!(arg.as_str(), "--recursive") {
            recursive = true;
        } else if options && arg.starts_with('-') && arg != "-" {
            let flags = arg.strip_prefix('-').unwrap();
            if flags.is_empty() || !flags.chars().all(|flag| matches!(flag, 'f' | 'r' | 'R')) {
                return Err(unsupported_option(arg));
            }
            force |= flags.contains('f');
            recursive |= flags.contains('r') || flags.contains('R');
        } else {
            paths.push(arg.clone());
        }
    }
    Ok(RmPlan {
        force,
        recursive,
        paths,
        recursive_targets: Vec::new(),
    })
}

fn parse_touch_stamp(raw: &str) -> Result<std::time::SystemTime, FlintError> {
    use chrono::{Local, TimeZone};
    let (digits, seconds) = match raw.split_once('.') {
        Some((head, tail)) => (head, Some(tail)),
        None => (raw, None),
    };
    if !digits.chars().all(|ch| ch.is_ascii_digit())
        || !matches!(digits.len(), 8 | 10 | 12)
        || seconds.is_some_and(|value| value.len() != 2 || !value.chars().all(|ch| ch.is_ascii_digit()))
    {
        return Err(FlintError::new(
            ErrorCode::ExecutionFailed,
            format!("touch: invalid date format '{raw}'"),
        ));
    }
    let number = |start: usize, length: usize| digits[start..start + length].parse::<u32>().unwrap();
    let (year, offset) = match digits.len() {
        8 => (chrono::Local::now().year(), 0),
        10 => {
            let year = number(0, 2) as i32;
            (if year < 70 { 2000 + year } else { 1900 + year }, 2)
        }
        _ => (number(0, 4) as i32, 4),
    };
    let month = number(offset, 2);
    let day = number(offset + 2, 2);
    let hour = number(offset + 4, 2);
    let minute = number(offset + 6, 2);
    let second = seconds.map(|value| value.parse::<u32>().unwrap()).unwrap_or(0);
    use chrono::Datelike;
    let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|date| date.and_hms_opt(hour, minute, second))
        .ok_or_else(|| {
            FlintError::new(
                ErrorCode::ExecutionFailed,
                format!("touch: invalid date format '{raw}'"),
            )
        })?;
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(value) | chrono::LocalResult::Ambiguous(value, _) => {
            Ok(std::time::SystemTime::from(value.with_timezone(&chrono::Utc)))
        }
        chrono::LocalResult::None => Err(FlintError::new(
            ErrorCode::ExecutionFailed,
            format!("touch: invalid date format '{raw}'"),
        )),
    }
}

fn parse_cp_plan(args: &[String]) -> Result<CpPlan, FlintError> {
    let mut recursive = false;
    let mut paths = Vec::new();
    for arg in args {
        if arg == "-r" {
            recursive = true;
        } else if arg.starts_with('-') {
            return Err(unsupported_option(arg));
        } else {
            paths.push(arg.clone());
        }
    }
    Ok(CpPlan {
        recursive,
        paths: (paths.len() == 2).then(|| (paths[0].clone(), paths[1].clone())),
    })
}

fn parse_mv_plan(args: &[String]) -> Result<MvPlan, FlintError> {
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(unsupported_option(option));
    }
    Ok(MvPlan {
        paths: (args.len() == 2).then(|| (args[0].clone(), args[1].clone())),
    })
}

fn parse_diff_plan(args: &[String]) -> Result<DiffPlan, FlintError> {
    let mut operands = Vec::new();
    let mut labels = Vec::new();
    let mut operands_only = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if operands_only {
            operands.push(arg.to_string());
            i += 1;
            continue;
        }
        match arg {
            // `-u` is accepted and changes nothing: unified is the only mode.
            "-u" | "--unified" => {}
            "--" => operands_only = true,
            "--label" => {
                i += 1;
                let value = args
                    .get(i)
                    .cloned()
                    .ok_or_else(text_coreutils::diff_label_missing)?;
                labels.push(value);
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(text_coreutils::diff_unknown_flag(other));
            }
            _ => operands.push(arg.to_string()),
        }
        i += 1;
    }
    Ok(DiffPlan { operands, labels })
}

fn parse_du_plan(args: &[String]) -> Result<DuPlan, FlintError> {
    let mut targets = Vec::new();
    let mut summarize = false;
    let mut human_readable = false;
    let mut operands_only = false;
    for arg in args {
        if operands_only {
            targets.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => operands_only = true,
            "-s" | "--summarize" => summarize = true,
            "-sh" => {
                summarize = true;
                human_readable = true;
            }
            option if option.starts_with('-') => return Err(unsupported_option(arg)),
            _ => targets.push(arg.clone()),
        }
    }
    if targets.is_empty() {
        targets.push(".".into());
    }
    Ok(DuPlan { targets, summarize, human_readable })
}

fn parse_test_plan(args: &[String]) -> Result<TestPlan, FlintError> {
    // C30: every `]` word is the closing bracket, wherever it appears -- the
    // executed reference filters them out of the argv entirely, which is why
    // `[ abc ] ]` and `[ -f README.md` (no closer at all) both evaluate.
    let args: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "]")
        .cloned()
        .collect();
    if args.first().is_some_and(|arg| {
        arg.starts_with('-') && !matches!(arg.as_str(), "-e" | "-f" | "-d" | "-s")
    }) {
        return Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!(
                "Flint does not support test option {}; rewrite using the supported batch-shell subset",
                args[0]
            ),
        ));
    }
    match args.as_slice() {
        [] => Ok(TestPlan::NoArgs),
        [operator, path] if matches!(operator.as_str(), "-e" | "-f" | "-d" | "-s") => {
            Ok(TestPlan::File {
                operator: operator.clone(),
                path: path.clone(),
            })
        }
        [left, operator, right] if matches!(operator.as_str(), "=" | "==" | "!=") => {
            Ok(TestPlan::String {
                left: left.clone(),
                operator: operator.clone(),
                right: right.clone(),
            })
        }
        [left, operator, right]
            if matches!(operator.as_str(), "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") =>
        {
            Ok(TestPlan::Numeric {
                left: left
                    .parse()
                    .map_err(|_| FlintError::new(ErrorCode::ParseError, "invalid integer"))?,
                operator: operator.clone(),
                right: right
                    .parse()
                    .map_err(|_| FlintError::new(ErrorCode::ParseError, "invalid integer"))?,
            })
        }
        [value] => Ok(TestPlan::Single(value.clone())),
        _ => {
            let rendered = args.join(" ");
            Err(FlintError::new(
                ErrorCode::UnsupportedConstruct,
                format!(
                    "Flint does not support test/[ expression: {rendered}; rewrite using the supported batch-shell subset"
                ),
            ))
        }
    }
}

/// Why an operand could not be read. Mirrors embedded Flint's classifier:
/// these are ORDINARY COMMAND FAILURES — a shell diagnostic plus a nonzero
/// status that the list machinery and `$?` observe — not Flint execution
/// failures. The script continues.
enum OperandFailure {
    Missing,
    IsDirectory,
    NotADirectory,
    /// The OS refused a directory that exists (FLINT-CD-003): reporting it as
    /// missing would be a lie about the filesystem.
    PermissionDenied,
    /// `cd ''`. The reference rejects an empty operand outright rather than
    /// treating it as the current directory, and says so in its own words.
    NullDirectory,
    Unreadable(String),
}

impl OperandFailure {
    fn reason(&self) -> &str {
        match self {
            Self::Missing => "No such file or directory",
            Self::IsDirectory => "Is a directory",
            Self::NotADirectory => "Not a directory",
            Self::PermissionDenied => "Permission denied",
            Self::NullDirectory => "null directory",
            Self::Unreadable(reason) => reason,
        }
    }
}

/// The shared read-path classifier: does this operand name something a
/// builtin can read? Existence and kind come from metadata; the read itself
/// can still fail (`Unreadable`).
fn classify_operand(
    filesystem: &FileSystem,
    cwd: &Path,
    path: &str,
) -> Result<(), OperandFailure> {
    match filesystem.metadata(cwd, Path::new(path)) {
        Ok(metadata) if metadata.is_dir() => Err(OperandFailure::IsDirectory),
        Ok(_) => Ok(()),
        Err(_) => Err(OperandFailure::Missing),
    }
}

/// One `digest<SP><SP>label\n` line, in GNU's layout.
///
/// The separator is TWO SPACES, not a tab: that is the coreutils checksum
/// format, and it is load-bearing because a `*`/` ` marker (GNU's binary-mode
/// flag) is what tells the format apart from a bare `digest<SP>label`. Flint
/// emits the text-mode spelling unconditionally — see the C33 contract test,
/// which pins the exact bytes against the reference for both algorithms.
///
/// Digests are computed over RAW BYTES, never over a decoded `String`, so a
/// file holding NUL or invalid UTF-8 still hashes to its true digest.
fn hash_line(algorithm: HashAlgorithm, bytes: &[u8], label: &str) -> String {
    format!("{}  {label}\n", algorithm.digest(bytes))
}

/// The failed-operand result: diagnostic on stderr, nonzero status, script
/// continues. Message shapes are embedded's (`operand_failure`).
fn operand_failure(command: &str, name: &str, failure: OperandFailure, cwd: &Path) -> BuiltinOutput {
    let (message, code) = match (command, &failure) {
        ("head" | "tail", OperandFailure::Missing) => (
            format!("{command}: cannot open '{name}' for reading: {}\n", failure.reason()),
            1,
        ),
        ("head" | "tail", _) => (
            format!("{command}: error reading '{name}': {}\n", failure.reason()),
            1,
        ),
        ("sort", OperandFailure::Missing) => (
            format!("sort: cannot read: {name}: {}\n", failure.reason()),
            2,
        ),
        ("sort", _) => (
            format!("sort: read failed: {name}: {}\n", failure.reason()),
            2,
        ),
        // `cd: null directory` names no operand -- there is not one to name.
        (_, OperandFailure::NullDirectory) => (format!("{command}: {}\n", failure.reason()), 1),
        _ => (format!("{command}: {name}: {}\n", failure.reason()), 1),
    };
    output_with_stderr(message.into_bytes(), code, cwd)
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

fn printf_integer(value: &str) -> (i64, Option<&'static str>) {
    let value = value.trim_start();
    let (negative, value) = if let Some(value) = value.strip_prefix('-') {
        (true, value)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    let bytes = value.as_bytes();
    let (radix, start) = if bytes.starts_with(b"0x") || bytes.starts_with(b"0X") {
        (16u32, 2)
    } else if bytes.first() == Some(&b'0') {
        (8, 0)
    } else {
        (10, 0)
    };
    let limit = if negative {
        i64::MAX as u128 + 1
    } else {
        i64::MAX as u128
    };
    let mut number = 0u128;
    let mut overflow = false;
    let mut end = start;
    while let Some(byte) = bytes.get(end) {
        let digit = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'a'..=b'f' => u32::from(byte - b'a') + 10,
            b'A'..=b'F' => u32::from(byte - b'A') + 10,
            _ => break,
        };
        if digit >= radix {
            break;
        }
        number = match number
            .checked_mul(u128::from(radix))
            .and_then(|number| number.checked_add(u128::from(digit)))
        {
            Some(number) => number,
            None => {
                overflow = true;
                u128::MAX
            }
        };
        end += 1;
    }
    if end == start {
        return (0, Some("invalid number"));
    }

    let out_of_range = overflow || number > limit;
    let number = if out_of_range {
        if negative { i64::MIN } else { i64::MAX }
    } else if negative && number == limit {
        i64::MIN
    } else if negative {
        -(number as i64)
    } else {
        number as i64
    };
    let error = if out_of_range {
        Some("Numerical result out of range")
    } else if end < bytes.len() {
        Some(if radix == 8 && matches!(bytes[end], b'8' | b'9') {
            "invalid octal number"
        } else {
            "invalid number"
        })
    } else {
        None
    };
    (number, error)
}

fn printf_bytes(format: &str, values: &[String]) -> Result<(Vec<u8>, Vec<u8>, i32), FlintError> {
    let mut out = Vec::new();
    let mut stderr = Vec::new();
    let mut status = 0;
    let mut value_index = 0;
    loop {
        let pass_start = value_index;
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                if c == '\\' {
                    match chars.next() {
                        Some('a') => out.push(0x07),
                        Some('b') => out.push(0x08),
                        Some('e' | 'E') => out.push(0x1b),
                        Some('f') => out.push(0x0c),
                        Some('n') => out.push(b'\n'),
                        Some('t') => out.push(b'\t'),
                        Some('r') => out.push(b'\r'),
                        Some('v') => out.push(0x0b),
                        Some('\\') => out.push(b'\\'),
                        Some('0') => {
                            let mut byte = 0u8;
                            for _ in 0..2 {
                                let Some(next @ '0'..='7') = chars.peek().copied() else {
                                    break;
                                };
                                chars.next();
                                byte = byte * 8 + next.to_digit(8).unwrap() as u8;
                            }
                            out.push(byte);
                        }
                        Some(other) => {
                            out.push(b'\\');
                            out.extend(other.to_string().as_bytes());
                        }
                        None => out.push(b'\\'),
                    }
                } else {
                    out.extend(c.to_string().as_bytes());
                }
                continue;
            }
            match chars.next() {
                Some('%') => out.push(b'%'),
                Some(kind @ ('s' | 'd' | 'c')) => {
                    let value = values.get(value_index).map(String::as_str);
                    match kind {
                        's' => out.extend(value.unwrap_or_default().as_bytes()),
                        'd' => match value {
                            Some(value) => {
                                let (number, error) = printf_integer(value);
                                out.extend(number.to_string().as_bytes());
                                if let Some(error) = error {
                                    status = 1;
                                    stderr.extend(
                                        format!("printf: {value}: {error}\n").as_bytes(),
                                    );
                                }
                            }
                            None => out.push(b'0'),
                        },
                        'c' => {
                            out.push(value.and_then(|value| value.as_bytes().first().copied()).unwrap_or(0));
                        }
                        _ => unreachable!(),
                    }
                    value_index += 1;
                }
                Some(other) => return Err(unsupported_option(&format!("%{other}"))),
                None => out.push(b'%'),
            }
        }
        if value_index >= values.len() || value_index == pass_start {
            break;
        }
    }
    Ok((out, stderr, status))
}

/// Execute a builtin directly without a runtime policy engine.
///
/// Recursive `du` is intentionally unavailable here: descendant reads must be
/// authorized and snapshotted by `FlintRuntime::execute` before execution.
/// C56: DOS `findstr` aliased to grep with its common slash-flags translated
/// (/I -> -i, /N -> -n; the uppercase mapping accepts lowercase /i too).
/// `/S` and `/R` have no honest map -- Flint's grep reads explicit operands,
/// so silently dropping them would return incomplete results. They pass
/// through untranslated and fail as grep pattern/operands, exactly as the
/// executed CD reference observed (b5/b6: literal pattern "/S", missing
/// operand "needle", status 2).
pub fn findstr_to_grep_args(args: &[String]) -> Vec<String> {
    args.iter()
        .map(|arg| match arg.to_ascii_uppercase().as_str() {
            "/I" => "-i".to_string(),
            "/N" => "-n".to_string(),
            _ => arg.clone(),
        })
        .collect()
}

pub fn run_builtin(
    name: &str,
    args: &[String],
    input: &[u8],
    cwd: &Path,
    filesystem: &FileSystem,
) -> Result<BuiltinOutput, FlintError> {
    if name == "du" {
        return Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            "du requires recursive read authorization; invoke it through FlintRuntime::execute",
        ));
    }
    let effects = interpret_builtin_effects(name, args)?;
    run_builtin_with_effects(name, args, input, cwd, filesystem, &effects)
}

/// Execute a builtin using the already-derived target interpretation.
///
/// Runtime authorization calls [`interpret_builtin_effects`] once and passes
/// this exact value here. Keeping this lower-level entry point crate-private
/// prevents the execution path from silently selecting a different operand
/// set after authorization.
pub(crate) fn run_builtin_with_effects(
    name: &str,
    args: &[String],
    input: &[u8],
    cwd: &Path,
    filesystem: &FileSystem,
    effects: &BuiltinEffects,
) -> Result<BuiltinOutput, FlintError> {
    match name {
        ":" | "true" | "false" => {
            Ok(output(Vec::new(), if name == "false" { 1 } else { 0 }, cwd))
        }
        "echo" => {
            let suppress_newline = args.first().map(String::as_str) == Some("-n");
            let values = if suppress_newline { &args[1..] } else { args };
            let mut bytes = values.join(" ").into_bytes();
            if !suppress_newline {
                bytes.push(b'\n');
            }
            Ok(output(bytes, 0, cwd))
        }
        "printf" => {
            let format = args.first().map(String::as_str).unwrap_or_default();
            let (stdout, stderr, status) = printf_bytes(format, &args[args.len().min(1)..])?;
            let mut result = output(stdout, status, cwd);
            result.stderr = stderr;
            Ok(result)
        }
        "pwd" => {
            // D-13: the reference reads no operands and no options -- `pwd
            // extra`, `pwd -L`, even `pwd --` all just print the directory.
            // Any refusal here would be this side's invention, so operands are
            // ignored outright, exactly as embedded ignores them.
            Ok(output(format!("{}\n", cwd.display()).into_bytes(), 0, cwd))
        }
        "cd" => {
            let target = effects
                .cd_target
                .as_deref()
                .unwrap_or(".");
            // D-14: `cd ''` is rejected as a null directory before the
            // filesystem is touched, and the message names no operand -- there
            // is not one to name.
            if target.is_empty() {
                return Ok(operand_failure("cd", target, OperandFailure::NullDirectory, cwd));
            }
            // The stdin sentinel and /dev/ spellings are never declared as
            // reads (interpret skips them exactly as embedded's authorization
            // closure does), and embedded's IO layer refuses an undeclared
            // read with a denial rather than reporting a missing directory.
            // This side authorizes up front, so the same refusal is raised
            // here with the same code, outcome, and message. The path in the
            // message is built the way embedded's resolve_path builds it:
            // separator-normalized, absolute as written, else joined to cwd.
            let virtual_path = target.replace('\\', "/").to_ascii_lowercase();
            if target == "-" || virtual_path.starts_with("/dev/") {
                let normalized = PathBuf::from(target.replace('/', std::path::MAIN_SEPARATOR_STR));
                let declared_absent = if normalized.is_absolute() {
                    normalized
                } else {
                    cwd.join(normalized)
                };
                return Err(FlintError::new(
                    ErrorCode::IoDenied,
                    format!(
                        "FlintIo rejected an undeclared Read effect on {}",
                        declared_absent.display()
                    ),
                ));
            }
            let next = if Path::new(target).is_absolute() {
                PathBuf::from(target)
            } else {
                cwd.join(target)
            };
            // Embedded: a cd that cannot happen is an operand-failure RESULT
            // (`cd: nope: No such file or directory`, status 1) and the cwd
            // stays put -- the script continues. A confinement refusal is a
            // denial, not a missing directory: propagate it instead of
            // flattening every resolve error into Missing. The remaining
            // resolve failures are classified by the OS failure the layer
            // carried across, so a denied directory does not claim to be
            // absent and an unreadable one says why.
            let resolved = match filesystem.resolve_existing(cwd, &next, crate::filesystem::EffectKind::Read) {
                Ok(resolved) => resolved,
                Err(error) if error.code == ErrorCode::PolicyDenied => return Err(error),
                Err(error) => {
                    let failure = match error.io_failure {
                        Some(IoFailure::PermissionDenied) => OperandFailure::PermissionDenied,
                        Some(IoFailure::NotADirectory) => OperandFailure::NotADirectory,
                        Some(IoFailure::NotFound) => OperandFailure::Missing,
                        Some(IoFailure::Other) | None => {
                            OperandFailure::Unreadable(error.message.clone())
                        }
                    };
                    return Ok(operand_failure("cd", target, failure, cwd));
                }
            };
            if !filesystem.metadata(cwd, &resolved)?.is_dir() {
                return Ok(operand_failure(
                    "cd",
                    target,
                    OperandFailure::NotADirectory,
                    cwd,
                ));
            }
            Ok(output(Vec::new(), 0, &resolved))
        }
        "cat" => {
            // D-15: `cat` is the only reader that takes more than one operand,
            // so it is the only one that can show multi-operand continuation.
            // Each operand contributes in the order it was written; a failed
            // operand contributes its own diagnostic WITHOUT stopping the ones
            // after it and WITHOUT discarding what already read. Any failure
            // makes the command fail, and that is a shell result, not an abort.
            let plan = effects.cat_plan.as_ref().expect("cat interpretation");
            let mut out = Vec::new();
            let mut stderr = Vec::new();
            let mut code = 0;
            if plan.inputs.is_empty() {
                out.extend_from_slice(input);
            }
            for source in &plan.inputs {
                let path = match source {
                    CatInput::Stdin => {
                        out.extend_from_slice(input);
                        continue;
                    }
                    CatInput::Empty => continue,
                    CatInput::File(path) => path,
                };
                if let Err(failure) = classify_operand(filesystem, cwd, path) {
                    let reported = operand_failure("cat", path, failure, cwd);
                    stderr.extend_from_slice(&reported.stderr);
                    code = reported.code;
                    continue;
                }
                match read_path(filesystem, path, cwd) {
                    Ok(bytes) => out.extend(bytes),
                    Err(error) => {
                        let reported = operand_failure(
                            "cat",
                            path,
                            OperandFailure::Unreadable(error.message),
                            cwd,
                        );
                        stderr.extend_from_slice(&reported.stderr);
                        code = reported.code;
                    }
                }
            }
            let mut result = output(out, code, cwd);
            result.stderr = stderr;
            Ok(result)
        }
        "head" | "tail" => text_coreutils::head_tail(name, effects.head_tail_plan.as_ref().expect("head/tail interpretation"), filesystem, cwd, input),
        "nl" => {
            let plan = effects.nl_plan.as_ref().expect("nl interpretation");
            if let Some(message) = &plan.refusal {
                return Ok(refusal(message.clone(), cwd));
            }
            let mut out = String::new();
            let mut number = 0usize;
            for spec in &plan.inputs {
                let bytes = read_text_input(filesystem, cwd, spec, input)?;
                let text = String::from_utf8_lossy(&bytes);
                // Inputs are read per-file so an operand without a trailing
                // newline keeps its last line separate from the next operand's
                // first line. Numbering continues across operands.
                for line in text.lines() {
                    if line.is_empty() && !plan.number_all {
                        out.push_str("       \n");
                    } else {
                        number += 1;
                        out.push_str(&format!("{number:>6}\t{line}\n"));
                    }
                }
            }
            Ok(output(out.into_bytes(), 0, cwd))
        }
        "comm" => {
            let plan = effects.comm_plan.as_ref().expect("comm interpretation");
            if let Some(message) = &plan.refusal {
                return Ok(refusal(message.clone(), cwd));
            }
            run_comm(plan, filesystem, cwd, input)
        }
        "paste" => {
            let plan = effects.paste_plan.as_ref().expect("paste interpretation");
            if let Some(message) = &plan.refusal {
                return Ok(refusal(message.clone(), cwd));
            }
            run_paste(plan, filesystem, cwd, input)
        }
        "rev" => {
            let plan = effects.rev_plan.as_ref().expect("rev interpretation");
            if let Some(message) = &plan.refusal {
                return Ok(refusal(message.clone(), cwd));
            }
            run_rev(plan, filesystem, cwd, input)
        }
        "wc" => text_coreutils::wc(effects.wc_plan.as_ref().expect("wc interpretation"), filesystem, cwd, input),
        "diff" => {
            let plan = effects.diff_plan.as_ref().expect("diff interpretation");
            if plan.operands.len() != 2 {
                // Embedded: a wrong operand count is a shell result (status 1),
                // not a Flint refusal.
                return Ok(output_with_stderr(
                    b"diff: expected exactly two files\n".to_vec(),
                    1,
                    cwd,
                ));
            }
            let (left_operand, right_operand) = (&plan.operands[0], &plan.operands[1]);
            let left_label = plan
                .labels
                .first()
                .cloned()
                .unwrap_or_else(|| left_operand.clone());
            let right_label = plan
                .labels
                .get(1)
                .cloned()
                .unwrap_or_else(|| right_operand.clone());
            let mut sides = Vec::new();
            for (operand, label) in [(left_operand, left_label), (right_operand, right_label)] {
                let bytes = if text_coreutils::real_path(operand) {
                    match read_path(filesystem, operand, cwd) {
                        Ok(bytes) => bytes,
                        // An unreadable operand is operational, so it surfaces
                        // as Flint's own open error rather than a refusal.
                        Err(error) => {
                            let resolved = filesystem
                                .resolve_existing(cwd, Path::new(operand), crate::filesystem::EffectKind::Read)
                                .unwrap_or_else(|_| Path::new(operand).to_path_buf());
                            return Err(text_coreutils::open_failure(
                                &resolved,
                                &error.message,
                            ));
                        }
                    }
                } else {
                    input.to_vec()
                };
                sides.push(text_coreutils::diff_side(label, &bytes)?);
            }
            let body = text_coreutils::unified_diff(&sides[0], &sides[1]);
            // Equal sides produce no output and status 0; any difference is
            // status 1, matching the observed reference.
            if body.is_empty() {
                Ok(output(Vec::new(), 0, cwd))
            } else {
                Ok(output(body.into_bytes(), 1, cwd))
            }
        }
        "cut" => {
            let plan = effects.cut_plan.as_ref().expect("cut interpretation");
            text_coreutils::cut(plan, filesystem, cwd, input)
        }
        "tr" => {
            let plan = effects.tr_plan.as_ref().expect("tr interpretation");
            text_coreutils::tr(plan, filesystem, cwd, input)
        }
        "tee" => {
            let plan = effects.tee_plan.as_ref().expect("tee interpretation");
            text_coreutils::tee(plan, filesystem, cwd, input)
        }
        "du" => {
            let plan = effects.du_plan.as_ref().ok_or_else(|| {
                FlintError::new(ErrorCode::InternalError, "du interpretation is missing")
            })?;
            let snapshot = effects.du_snapshot.as_ref().ok_or_else(|| {
                FlintError::new(ErrorCode::InternalError, "du traversal was not authorized")
            })?;
            if plan.targets.len() != snapshot.targets.len() {
                return Err(FlintError::new(ErrorCode::InternalError, "du traversal does not match its targets"));
            }
            let mut out = String::new();
            for (target, snapshot) in plan.targets.iter().zip(&snapshot.targets) {
                let display = target.trim_end_matches(['/', '\\']);
                if snapshot.display != display {
                    return Err(FlintError::new(ErrorCode::InternalError, "du traversal target changed after authorization"));
                }
                if plan.summarize || !snapshot.is_directory {
                    let size = if plan.human_readable { human_size(snapshot.bytes) } else { snapshot.bytes.div_ceil(1024).to_string() };
                    out.push_str(&format!("{size}\t{display}\n"));
                } else {
                    for entry in &snapshot.entries_postorder {
                        if entry.is_directory {
                            out.push_str(&format!("{}\t{}\n", entry.bytes.div_ceil(1024), entry.display));
                        }
                    }
                }
            }
            Ok(output(out.into_bytes(), 0, cwd))
        }
        "sort" => text_coreutils::sort(effects.sort_plan.as_ref().expect("sort interpretation"), filesystem, cwd, input),
        "uniq" => text_coreutils::uniq(effects.uniq_plan.as_ref().expect("uniq interpretation"), filesystem, cwd, input),
        "grep" | "findstr" => {
            let plan = effects.grep_plan.as_ref().expect("grep interpretation");
            let pattern = match &plan.pattern {
                Some(pattern) => pattern,
                // Embedded: a missing pattern is a shell result, not a
                // refusal (`grep: missing pattern`, status 1).
                None => {
                    return Ok(output_with_stderr(b"grep: missing pattern\n".to_vec(), 1, cwd))
                }
            };
            let regex = if plan.fixed {
                None
            } else {
                if plan.extended {
                    if let Some(digit) = find_backreference(pattern) {
                        let construct =
                            format!("grep -E backreference {digit} (no backreference support)");
                        return Err(FlintError::new(
                            ErrorCode::UnsupportedConstruct,
                            format!(
                                "Flint does not support grep -E backreference \\{digit} (no backreference support); rewrite using the supported batch-shell subset"
                            ),
                        )
                        .construct(construct));
                    }
                }
                // C55 a1/a2/a6: the default dialect is BRE; -E passes through.
                let source = if plan.extended {
                    pattern.clone()
                } else {
                    bre_to_ere(pattern)
                };
                let expanded = if plan.insensitive {
                    format!("(?i){source}")
                } else {
                    source
                };
                // C55 a7: an invalid pattern is the observed ExecutionFailed
                // refusal carrying the regex crate's parse error.
                Some(Regex::new(&expanded).map_err(|e| {
                    FlintError::new(
                        ErrorCode::ExecutionFailed,
                        format!("grep: invalid regex: {e}"),
                    )
                })?)
            };
            let line_matches = |line: &[u8]| -> bool {
                let text = String::from_utf8_lossy(line);
                let matched = if let Some(re) = &regex {
                    re.is_match(&text)
                } else {
                    let needle = if plan.insensitive {
                        pattern.to_ascii_lowercase()
                    } else {
                        pattern.clone()
                    };
                    let hay = if plan.insensitive {
                        text.to_ascii_lowercase()
                    } else {
                        text.to_string()
                    };
                    hay.contains(&needle)
                };
                matched != plan.invert
            };
            // Embedded (FLINT-GREP-002): grep's status is three-valued —
            // 0 selected, 1 nothing selected, 2 could not search. Keep every
            // successfully opened operand in order, while collecting ordinary
            // operand failures so later files still run.
            //
            // C54 (CD-observed, batches 1-2): a recursive operand expands to
            // one source PER FILE, each displayed as `operand/relative` with
            // forward slashes, in the sorted walk order `search::find`
            // already produces (T01/T02/T04). `--include` filters files by
            // basename glob (T05) and `--exclude-dir` prunes any walk entry
            // with a matching path component (T06). Binary detection is the
            // whole-file NUL rule: any NUL byte anywhere in a source
            // classifies it as binary (P07: a match after the NUL still
            // reports), `-a` forces the text path (P03/P06/P09/P12), and
            // `-c` counts matching lines per source even for binary sources
            // (P02/P05/P08/P11/T04). A binary source with a match reports
            // `Binary file <name> matches` where <name> is the operand as
            // given (P01) or `(standard input)` for stdin (T09); a
            // non-matching binary is silent (T03).
            struct GrepSource {
                display: Option<String>,
                binary_name: String,
                bytes: Vec<u8>,
            }
            let mut sources: Vec<GrepSource> = Vec::new();
            let mut grep_stderr: Vec<u8> = Vec::new();
            let mut searchable_targets = 0usize;
            if plan.paths.is_empty() {
                sources.push(GrepSource {
                    display: None,
                    binary_name: "(standard input)".to_string(),
                    bytes: input.to_vec(),
                });
            } else {
                for path in &plan.paths {
                    let report_failure = |failure: OperandFailure| {
                        operand_failure("grep", path, failure, cwd)
                    };
                    let p = match filesystem.resolve_existing(cwd, Path::new(path), crate::filesystem::EffectKind::Read) {
                        Ok(p) => p,
                        Err(_) => {
                            grep_stderr.extend_from_slice(
                                &report_failure(OperandFailure::Missing).stderr,
                            );
                            continue;
                        }
                    };
                    let metadata = match filesystem.metadata(cwd, &p) {
                        Ok(metadata) => metadata,
                        Err(_) => {
                            grep_stderr.extend_from_slice(
                                &report_failure(OperandFailure::Missing).stderr,
                            );
                            continue;
                        }
                    };
                    if metadata.is_dir() {
                        if !plan.recursive {
                            grep_stderr.extend_from_slice(
                                &report_failure(OperandFailure::IsDirectory).stderr,
                            );
                            continue;
                        }
                        // CD T01/T02/T04: a recursive operand is one source
                        // per file, prefixed `operand/relative` in sorted
                        // walk order — not one flattened stream.
                        for entry in crate::search::find(
                            filesystem,
                            cwd,
                            &p,
                            None,
                            Some(crate::search::EntryType::File),
                            None,
                        )? {
                            let relative = entry
                                .strip_prefix(&p)
                                .unwrap_or(entry.as_path())
                                .to_string_lossy()
                                .replace('\\', "/");
                            // T06: an excluded directory prunes every entry
                            // beneath it.
                            if plan.exclude_dir.iter().any(|dir| {
                                relative.split('/').any(|component| {
                                    crate::search::wildcard(dir, component)
                                })
                            }) {
                                continue;
                            }
                            // T05: `--include` filters by basename glob.
                            if !plan.include.is_empty() {
                                let base = entry
                                    .file_name()
                                    .and_then(|name| name.to_str())
                                    .unwrap_or("");
                                if !plan.include.iter().any(|pattern| {
                                    crate::search::wildcard(pattern, base)
                                }) {
                                    continue;
                                }
                            }
                            match filesystem.read(cwd, &entry) {
                                Ok(bytes) => {
                                    searchable_targets += 1;
                                    let display = format!("{path}/{relative}");
                                    sources.push(GrepSource {
                                        display: Some(display.clone()),
                                        binary_name: display,
                                        bytes,
                                    });
                                }
                                Err(error) => {
                                    grep_stderr.extend_from_slice(
                                        format!("grep: {}: {}\n", entry.display(), error.message)
                                            .as_bytes(),
                                    );
                                }
                            }
                        }
                    } else {
                        // C55 g1: `--include` filters explicit file operands
                        // by basename glob exactly like walk entries; a
                        // filtered operand produces no source and no target.
                        if !plan.include.is_empty() {
                            let base =
                                p.file_name().and_then(|name| name.to_str()).unwrap_or("");
                            if !plan
                                .include
                                .iter()
                                .any(|pattern| crate::search::wildcard(pattern, base))
                            {
                                continue;
                            }
                        }
                        // Embedded counts a metadata-valid target for prefix
                        // selection even if its later open/read fails. Keep
                        // that distinction from missing and directory
                        // operands, which never enter the target set.
                        searchable_targets += 1;
                        match filesystem.read(cwd, &p) {
                            Ok(bytes) => sources.push(GrepSource {
                                display: Some(path.clone()),
                                binary_name: path.clone(),
                                bytes,
                            }),
                            Err(error) => {
                                grep_stderr.extend_from_slice(
                                    &report_failure(OperandFailure::Unreadable(error.message)).stderr,
                                );
                            }
                        }
                    }
                }
            }
            // Match embedded Flint's successful-target rule: an error that
            // leaves only one searchable target does not force a filename
            // prefix onto that remaining target. Recursive mode always
            // prefixes (CD T01/T04).
            let show_names = !plan.no_prefix && (plan.recursive || searchable_targets > 1);
            let mut out = Vec::new();
            let mut matched_any = false;
            // C55 f4: the `--` separator state is global across sources.
            let mut prev_group: Option<(usize, usize)> = None;
            for (source_index, source) in sources.iter().enumerate() {
                let lines: Vec<&[u8]> =
                    source.bytes.split_inclusive(|b| *b == b'\n').collect();
                let selected: Vec<usize> = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| line_matches(line))
                    .map(|(index, _)| index)
                    .collect();
                if plan.count {
                    // CD P02/P05/P08/P11/T04: `-c` prints one count per
                    // source — prefixed in recursive mode, zero counts
                    // included, binary sources counted as ordinary lines.
                    if show_names {
                        if let Some(display) = &source.display {
                            out.extend_from_slice(display.as_bytes());
                            out.push(b':');
                        }
                    }
                    out.extend_from_slice(format!("{}\n", selected.len()).as_bytes());
                    matched_any |= !selected.is_empty();
                    continue;
                }
                if plan.files_with_matches {
                    // C55 c1-c6: `-l` names each source with a selection —
                    // `(standard input)` for stdin (c3), matching binaries
                    // named like text (c5) — and its status counts FILES
                    // (c4: no match is status 1 with no output).
                    if !selected.is_empty() {
                        let name =
                            source.display.as_deref().unwrap_or(source.binary_name.as_str());
                        out.extend_from_slice(name.as_bytes());
                        out.push(b'\n');
                        matched_any = true;
                    }
                    continue;
                }
                let is_binary = !plan.text_mode && source.bytes.contains(&0);
                if is_binary {
                    if !selected.is_empty() {
                        out.extend_from_slice(
                            format!("Binary file {} matches\n", source.binary_name).as_bytes(),
                        );
                        matched_any = true;
                    }
                    continue;
                }
                if plan.only_matching {
                    // C55 b1-b6: `-o` emits each non-empty match span and
                    // ignores context entirely (b3); a zero-length match
                    // still selects its line but emits nothing (b6); `-c`
                    // already counted selected lines above (b4).
                    for &index in &selected {
                        let raw = String::from_utf8_lossy(lines[index]);
                        let text = raw.trim_end_matches('\n');
                        if let Some(re) = &regex {
                            for found in re.find_iter(text) {
                                if found.is_empty() {
                                    continue;
                                }
                                if show_names {
                                    if let Some(display) = &source.display {
                                        out.extend_from_slice(display.as_bytes());
                                        out.push(b':');
                                    }
                                }
                                if plan.number {
                                    out.extend(format!("{}:", index + 1).as_bytes());
                                }
                                out.extend_from_slice(found.as_str().as_bytes());
                                out.push(b'\n');
                            }
                        } else {
                            for (start, end) in fixed_spans(pattern, text, plan.insensitive) {
                                if show_names {
                                    if let Some(display) = &source.display {
                                        out.extend_from_slice(display.as_bytes());
                                        out.push(b':');
                                    }
                                }
                                if plan.number {
                                    out.extend(format!("{}:", index + 1).as_bytes());
                                }
                                out.extend_from_slice(&text.as_bytes()[start..end]);
                                out.push(b'\n');
                            }
                        }
                    }
                    matched_any |= !selected.is_empty();
                    continue;
                }
                if plan.after == 0 && plan.before == 0 {
                    for &index in &selected {
                        if show_names {
                            if let Some(display) = &source.display {
                                out.extend_from_slice(display.as_bytes());
                                out.push(b':');
                            }
                        }
                        if plan.number {
                            out.extend(format!("{}:", index + 1).as_bytes());
                        }
                        out.extend_from_slice(lines[index]);
                    }
                } else {
                    // CD T08: contiguous or overlapping selections merge into
                    // one group; disjoint groups are separated by a bare
                    // `--` line, with no trailing separator. With `-n`,
                    // selected lines are `N:` and context lines are `N-`.
                    let mut groups: Vec<(usize, usize)> = Vec::new();
                    for &index in &selected {
                        let start = index.saturating_sub(plan.before);
                        let end = (index + plan.after).min(lines.len().saturating_sub(1));
                        match groups.last_mut() {
                            Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
                            _ => groups.push((start, end)),
                        }
                    }
                    for &(start, end) in groups.iter() {
                        // C55 f1-f5: the `--` separator logic is global across
                        // the whole output stream — disjoint groups separate
                        // (f1), touching windows merge (f2), and the
                        // separator carries across files (f4).
                        let needs_separator = match prev_group {
                            Some((prev_source, prev_end)) => {
                                prev_source != source_index || start > prev_end + 1
                            }
                            None => false,
                        };
                        if needs_separator {
                            out.extend_from_slice(b"--\n");
                        }
                        prev_group = Some((source_index, end));
                        for (index, line) in lines.iter().enumerate().take(end + 1).skip(start) {
                            let is_selected = selected.contains(&index);
                            if show_names {
                                if let Some(display) = &source.display {
                                    out.extend_from_slice(display.as_bytes());
                                    out.push(if is_selected { b':' } else { b'-' });
                                }
                            }
                            if plan.number {
                                out.extend_from_slice(
                                    format!(
                                        "{}{}",
                                        index + 1,
                                        if is_selected { ':' } else { '-' }
                                    )
                                    .as_bytes(),
                                );
                            }
                            out.extend_from_slice(line);
                        }
                    }
                }
                matched_any |= !selected.is_empty();
            }
            // Embedded's three-valued grep status: 2 when a diagnostic was
            // produced (could not search), else 0 selected / 1 none.
            let mut result = output(
                out.clone(),
                if !grep_stderr.is_empty() {
                    2
                } else if matched_any {
                    0
                } else {
                    1
                },
                cwd,
            );
            result.stderr = grep_stderr;
            Ok(result)
        }
        "sha256sum" | "md5sum" => {
            // C33 / B-13. The reference digests EVERY operand it can read, in
            // argument order, and an unreadable one contributes a diagnostic
            // without stopping the operands after it:
            //
            // ```text
            //   sha256sum a missing b
            //     reference:  <a> + "sha256sum: missing: No such file..." + <b>, status 1
            //     aborting:   "sha256sum: missing: No such file...",            status 1
            // ```
            //
            // Aborting threw away digests that were already in hand, so the
            // bytes a user actually asked for depended on which operand
            // happened to fail. Continuation is the tool's contract; the
            // nonzero status is what keeps it failing closed.
            let command = if name == "md5sum" { "md5sum" } else { "sha256sum" };
            let plan = effects.sha256_plan.as_ref().expect("checksum interpretation");
            let mut out = Vec::new();
            let mut stderr = Vec::new();
            let mut code = 0;
            // No operand at all digests stdin, labelled `-`. That is NOT the
            // same as an operand list containing only `/dev/null`.
            let sources: Vec<Option<&HashInput>> = if plan.inputs.is_empty() {
                vec![None]
            } else {
                plan.inputs.iter().map(Some).collect()
            };
            for source in sources {
                let path = match source {
                    None | Some(HashInput::Stdin(_)) => {
                        out.extend_from_slice(
                            hash_line(plan.algorithm, input, source.map_or("-", HashInput::label))
                                .as_bytes(),
                        );
                        continue;
                    }
                    Some(HashInput::Empty(label)) => {
                        // `/dev/null` digests the EMPTY input, which is a real
                        // digest and not an error.
                        out.extend_from_slice(
                            hash_line(plan.algorithm, &[], label).as_bytes(),
                        );
                        continue;
                    }
                    Some(HashInput::File(path)) => path,
                };
                if let Err(failure) = classify_operand(filesystem, cwd, path) {
                    let reported = operand_failure(command, path, failure, cwd);
                    stderr.extend_from_slice(&reported.stderr);
                    code = reported.code;
                    continue;
                }
                match read_path(filesystem, path, cwd) {
                    Ok(bytes) => out.extend_from_slice(
                        hash_line(plan.algorithm, &bytes, path).as_bytes(),
                    ),
                    Err(error) => {
                        let reported = operand_failure(
                            command,
                            path,
                            OperandFailure::Unreadable(error.message),
                            cwd,
                        );
                        stderr.extend_from_slice(&reported.stderr);
                        code = reported.code;
                    }
                }
            }
            let mut result = output(out, code, cwd);
            result.stderr = stderr;
            Ok(result)
        }
        "ls" | "dir" => {
            let plan = effects.ls_plan.as_ref().expect("ls interpretation");
            run_ls(&plan.options, &plan.targets, cwd, filesystem)
        }
        "mkdir" | "md" => {
            let plan = effects.mkdir_plan.as_ref().expect("mkdir interpretation");
            let mut mutations = Vec::new();
            for path in &plan.paths {
                mutations.push(filesystem.create_dir(cwd, Path::new(path), plan.parents)?);
            }
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        "touch" => {
            let plan = effects.touch_plan.as_ref().expect("touch interpretation");
            let stamp = plan.timestamp.as_deref().map(parse_touch_stamp).transpose()?;
            let mut mutations = Vec::new();
            for path in &plan.paths {
                mutations.push(filesystem.touch(cwd, Path::new(path), stamp)?);
            }
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        "rm" => {
            let plan = effects.rm_plan.as_ref().expect("rm interpretation");
            let mut mutations = Vec::new();
            let mut first_io_error = None;
            for (index, path) in plan.paths.iter().enumerate() {
                let targets = if plan.recursive {
                    plan.recursive_targets
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| vec![PathBuf::from(path)])
                } else {
                    vec![PathBuf::from(path)]
                };
                for target in targets.iter().rev() {
                    match filesystem.remove(cwd, target, false, plan.force) {
                        Ok(path) => mutations.push(path),
                        Err(error) if error.io_failure.is_some() => {
                            first_io_error.get_or_insert(error);
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            if let Some(error) = first_io_error {
                return Err(error);
            }
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        "cp" => {
            let plan = effects.cp_plan.as_ref().expect("cp interpretation");
            let Some((source, destination)) = &plan.paths else {
                // Embedded: `cp: expected source and destination` is a shell
                // result (status 1), not a Flint refusal.
                return Ok(output_with_stderr(
                    b"cp: expected source and destination\n".to_vec(),
                    1,
                    cwd,
                ));
            };
            let mutations = filesystem.copy(cwd, Path::new(source), Path::new(destination), plan.recursive)?;
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        "mv" | "move" | "ren" | "rename" => {
            let plan = effects.mv_plan.as_ref().expect("mv interpretation");
            let Some((source, destination)) = &plan.paths else {
                // Embedded: `mv: expected source and destination` is a shell
                // result (status 1), not a Flint refusal.
                return Ok(output_with_stderr(
                    b"mv: expected source and destination\n".to_vec(),
                    1,
                    cwd,
                ));
            };
            let mutations = filesystem.rename(cwd, Path::new(source), Path::new(destination))?;
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        // C56: `copy` executes cp's non-recursive path, but a missing source
        // is reported as CD's read-entry failure with the absolute path (f3).
        "copy" => {
            let plan = effects.cp_plan.as_ref().expect("copy interpretation");
            let Some((source, destination)) = &plan.paths else {
                // Embedded: `cp: expected source and destination` is a shell
                // result (status 1), not a Flint refusal.
                return Ok(output_with_stderr(
                    b"cp: expected source and destination\n".to_vec(),
                    1,
                    cwd,
                ));
            };
            if let Err(error) =
                filesystem.resolve_entry(cwd, Path::new(source), crate::filesystem::EffectKind::Read)
            {
                let target = crate::filesystem::absolute(cwd, Path::new(source));
                return Err(FlintError::new(
                    ErrorCode::ExecutionFailed,
                    format!(
                        "Flint could not open read entry {}: {}",
                        target.display(),
                        error.message
                    ),
                ));
            }
            let mutations = filesystem.copy(cwd, Path::new(source), Path::new(destination), false)?;
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        // C56: `del`/`erase` remove through the filesystem layer with the
        // alias's own force/recursive flags; failures carry CD's io wording
        // ("Flint could not remove {path}: ...", d2/e2).
        "del" | "erase" => {
            let plan = effects.del_plan.as_ref().expect("del interpretation");
            let mut mutations = Vec::new();
            for path in &plan.paths {
                match filesystem.remove(cwd, Path::new(path), plan.recursive, plan.force) {
                    Ok(mutation) => mutations.push(mutation),
                    Err(error) => {
                        let target = crate::filesystem::absolute(cwd, Path::new(path));
                        let detail = if error.io_failure == Some(IoFailure::NotFound) {
                            "target does not exist".to_string()
                        } else {
                            error.message.clone()
                        };
                        return Err(FlintError::new(
                            ErrorCode::ExecutionFailed,
                            format!(
                                "Flint could not remove {}: {}",
                                target.display(),
                                detail
                            ),
                        ));
                    }
                }
            }
            let mut result = output(Vec::new(), 0, cwd); result.mutations = mutations; Ok(result)
        }
        "find" => {
            let validated = effects.find_plan.as_ref().expect("find interpretation");
            let bytes = crate::find::run_find(filesystem, cwd, validated)?;
            Ok(output(bytes, 0, cwd))
        }
        "test" | "[" => {
            let plan = effects.test_plan.as_ref().expect("test interpretation");
            let success = match plan {
                TestPlan::File { operator, path } => match filesystem.metadata(cwd, Path::new(path)) { Ok(metadata) => match operator.as_str() { "-e" => true, "-f" => metadata.is_file(), "-d" => metadata.is_dir(), "-s" => metadata.len() > 0, _ => false }, Err(_) => false },
                TestPlan::String { left, operator, right } => match operator.as_str() { "=" | "==" => left == right, "!=" => left != right, _ => false },
                TestPlan::Numeric { left, operator, right } => match operator.as_str() { "-eq" => left == right, "-ne" => left != right, "-lt" => left < right, "-le" => left <= right, "-gt" => left > right, "-ge" => left >= right, _ => false },
                // C30: no operand is false; one operand is a nonempty test.
                TestPlan::NoArgs => false,
                TestPlan::Single(value) => !value.is_empty(),
            };
            Ok(output(Vec::new(), if success { 0 } else { 1 }, cwd))
        }
        // C30. Both are pure string operations over the operand as written --
        // no filesystem access, so nothing is declared or authorized. The
        // algorithms are the executed reference's: std Path semantics.
        "basename" => {
            let name = args.first().map(String::as_str).unwrap_or("");
            let base = Path::new(name)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let text = match args.get(1).map(String::as_str).filter(|s| !s.is_empty()) {
                None => base,
                Some(suffix) => base
                    .strip_suffix(suffix)
                    .filter(|stripped| !stripped.is_empty())
                    .unwrap_or(&base)
                    .to_string(),
            };
            Ok(output(format!("{text}\n").into_bytes(), 0, cwd))
        }
        "dirname" => {
            let text = Path::new(args.first().map(String::as_str).unwrap_or(""))
                .parent()
                .unwrap_or(Path::new("."))
                .display()
                .to_string();
            Ok(output(format!("{text}\n").into_bytes(), 0, cwd))
        }
        "df" => {
            // C45. Windows queries the volume under the operand (default:
            // the workspace root); POSIX refuses — the executed reference's
            // platform split. The query declares no file effects, so an
            // operand outside the workspace fails closed here rather than
            // reaching the operating system.
            // The executed reference displays the mount as the cwd joined
            // with the operand (or "." when none was given), keeping the
            // dot component: the observed mount is <tmp>\. for both the
            // default and the `.` operand. Containment is checked on the
            // lexically normalized form so a `..` operand fails closed.
            let operand = args.first().cloned().unwrap_or_else(|| ".".to_string());
            let joined = cwd.join(&operand);
            if !filesystem.contains(&filesystem.lexical(cwd, Path::new(&operand))) {
                return Err(FlintError::new(
                    ErrorCode::ExecutionFailed,
                    format!("df: could not query disk space for {}", joined.display()),
                ));
            }
            let target = joined;
            let mount = target.display().to_string();
            match crate::process::disk_space_kib(&target) {
                Ok((total_kib, used_kib, avail_kib)) => {
                    let pct = (used_kib * 100).checked_div(total_kib).unwrap_or(0);
                    let stdout = format!(
                        "Filesystem     1K-blocks       Used  Available Use% Mounted on\n{:<14} {:>9} {:>10} {:>10} {:>3}% {}\n",
                        "volume", total_kib, used_kib, avail_kib, pct, mount
                    );
                    Ok(output(stdout.into_bytes(), 0, cwd))
                }
                Err(_) => Err(FlintError::new(
                    ErrorCode::ExecutionFailed,
                    format!("df: could not query disk space for {}", target.display()),
                )),
            }
        }
        "realpath" => {
            // C45. Each operand canonicalizes to its absolute identity and
            // the verbatim prefix is stripped for display. No operand
            // completes silently with status 0 (the executed reference's
            // shape). A missing operand is the operational open failure.
            let mut stdout = Vec::new();
            for operand in args {
                let canonical =
                    match filesystem.resolve_existing(cwd, Path::new(operand), crate::filesystem::EffectKind::Read)
                    {
                        Ok(canonical) => canonical,
                        // CD's open-failure form embeds the absolute path and
                        // the host's own wording (FLINT-CD-003); the io
                        // failure kind rides along.
                        Err(error) => {
                            let lexical = filesystem.lexical(cwd, Path::new(operand));
                            let mut refusal =
                                text_coreutils::open_failure(&lexical, &error.message);
                            refusal.io_failure = error.io_failure;
                            return Err(refusal);
                        }
                    };
                stdout.extend_from_slice(
                    format!("{}\n", crate::process::host_execution_form(&canonical).display()).as_bytes(),
                );
            }
            Ok(output(stdout, 0, cwd))
        }
        "readlink" => {
            // C45. No operand is a status-1 shell result with the reference
            // diagnostic. The -f form declares nothing in interpretation, so
            // its access refuses as an undeclared Read effect (the strict
            // declaration check — the workspace standing scope does not
            // apply to this builtin's own boundary). A regular file is
            // status 1 with no diagnostic; a link prints its target.
            let Some(first) = args.first() else {
                return Ok(output_with_stderr(b"readlink: missing operand\n".to_vec(), 1, cwd));
            };
            let (flag_form, target) = if first == "-f" {
                match args.get(1) {
                    Some(next) => (true, next.clone()),
                    None => return Ok(output_with_stderr(b"readlink: missing operand\n".to_vec(), 1, cwd)),
                }
            } else {
                (false, first.clone())
            };
            let lexical = filesystem.lexical(cwd, Path::new(&target));
            if flag_form {
                filesystem.ensure_declared(crate::filesystem::EffectKind::Read, &lexical)?;
                let canonical = filesystem.resolve_existing(
                    cwd,
                    Path::new(&target),
                    crate::filesystem::EffectKind::Read,
                )?;
                return Ok(output(
                    format!("{}\n", crate::process::host_execution_form(&canonical).display()).into_bytes(),
                    0,
                    cwd,
                ));
            }
            let metadata = filesystem.entry_metadata(cwd, Path::new(&target))?;
            if metadata.file_type().is_symlink() {
                let link = filesystem.read_link(cwd, Path::new(&target))?;
                Ok(output(format!("{}\n", link.display()).into_bytes(), 0, cwd))
            } else {
                Ok(output(Vec::new(), 1, cwd))
            }
        }
        "stat" => {
            // C45. The executed reference declares only its final operand;
            // execution walks the remaining operands, skipping the -c flag
            // word, and refuses an undeclared one — the flag-value form
            // pins exactly that refusal. No operand completes silently.
            let operands: Vec<&String> = args.iter().filter(|a| a.as_str() != "-c").collect();
            if operands.is_empty() {
                return Ok(output(Vec::new(), 0, cwd));
            }
            let mut stdout = Vec::new();
            for operand in operands {
                let lexical = filesystem.lexical(cwd, Path::new(operand));
                filesystem.ensure_declared(crate::filesystem::EffectKind::Read, &lexical)?;
                let metadata = filesystem.metadata(cwd, Path::new(operand))?;
                stdout.extend_from_slice(render_stat(operand, &metadata).as_bytes());
            }
            Ok(output(stdout, 0, cwd))
        }
        "ps" => {
            // C46. ps lists the processes Flint itself started: the header
            // plus one row per registered child. Arguments are ignored (the
            // executed reference answers `ps zzz` with the same header).
            let mut stdout = String::from("  PID ELAPSED CMD\n");
            for (pid, command, elapsed) in crate::process::registry::snapshot() {
                stdout.push_str(&format!("{:>5} {:>7} {}\n", pid, elapsed, command));
            }
            Ok(output(stdout.into_bytes(), 0, cwd))
        }
        "kill" => {
            // C46. kill is scoped to the processes Flint itself started: a
            // missing or non-numeric operand is a status-1 diagnostic, a pid
            // outside Flint's own registry is refused with the reference
            // wording and the foreign process is left untouched, and a
            // registered child is terminated (status 0).
            let Some(raw) = args.first() else {
                return Ok(output_with_stderr(b"kill: missing pid operand\n".to_vec(), 1, cwd));
            };
            let Ok(pid) = raw.parse::<u32>() else {
                return Ok(output_with_stderr(
                    format!("kill: invalid pid: {raw}\n").into_bytes(),
                    1,
                    cwd,
                ));
            };
            if crate::process::registry::terminate_registered(pid) {
                Ok(output(Vec::new(), 0, cwd))
            } else {
                Ok(output_with_stderr(
                    format!(
                        "kill: pid {pid} is not a running Flint child; kill is scoped to processes Flint started\n"
                    )
                    .into_bytes(),
                    1,
                    cwd,
                ))
            }
        }
        "sed" => {
            // C57. Missing program and -i-without-file are status-1 shell
            // results; a missing or unreadable operand is the status-2
            // "can't read" form; everything else runs the plan.
            let invocation = effects.sed_plan.as_ref().expect("sed interpretation");
            if !invocation.has_program {
                return Ok(output_with_stderr(b"sed: missing expression\n".to_vec(), 1, cwd));
            }
            if invocation.plan.in_place && invocation.file.is_none() {
                return Ok(output_with_stderr(b"sed: -i requires a file operand\n".to_vec(), 1, cwd));
            }
            let input_bytes: Vec<u8> = match &invocation.file {
                Some(file) => match filesystem.read(cwd, Path::new(file)) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        return Ok(output_with_stderr(
                            format!("sed: can't read {file}: No such file or directory\n").into_bytes(),
                            2,
                            cwd,
                        ));
                    }
                },
                None => input.to_vec(),
            };
            let input = String::from_utf8_lossy(&input_bytes).into_owned();
            let result = sed_awk::run_sed(&invocation.plan, &input);
            if invocation.plan.in_place {
                let file = invocation.file.as_ref().expect("checked above");
                if !invocation.plan.backup_suffix.is_empty() {
                    filesystem.write(cwd, Path::new(&format!("{file}{}", invocation.plan.backup_suffix)), &input_bytes, false)?;
                }
                filesystem.write(cwd, Path::new(file), result.as_bytes(), false)?;
                Ok(output(Vec::new(), 0, cwd))
            } else {
                Ok(output(result.into_bytes(), 0, cwd))
            }
        }
        "awk" => {
            // C58. A missing program is a status-1 shell result; a missing
            // or non-regular operand is the status-2 fatal form (the
            // executed directory row uses the same wording); FILENAME is the
            // operand as written, or `-` for stdin.
            let invocation = effects.awk_plan.as_ref().expect("awk interpretation");
            if !invocation.has_program {
                return Ok(output_with_stderr(b"awk: missing program\n".to_vec(), 1, cwd));
            }
            let (input_bytes, filename): (Vec<u8>, String) = match &invocation.file {
                Some(file) => match filesystem.read(cwd, Path::new(file)) {
                    Ok(bytes) => (bytes, file.clone()),
                    Err(_) => {
                        return Ok(output_with_stderr(
                            format!("awk: fatal: cannot open file `{file}' for reading: No such file or directory\n").into_bytes(),
                            2,
                            cwd,
                        ));
                    }
                },
                None => (input.to_vec(), "-".to_string()),
            };
            let input = String::from_utf8_lossy(&input_bytes).into_owned();
            let result = sed_awk::run_awk(&invocation.rules, &input, &filename, invocation.separator);
            Ok(output(result.into_bytes(), 0, cwd))
        }
        "which" => {
            // Observed reference semantics: flag words are dropped, builtin
            // operands produce a stderr note, and the status is 0 when any
            // operand named a builtin (the builtin+unknown mix pins 0), 1
            // when none did or no operand was given. Non-builtin operands
            // are silent either way.
            let operands: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
            let mut stderr_text = String::new();
            let mut found_builtin = false;
            for name in &operands {
                if FOUNDATION_BUILTINS.contains(&name.as_str()) {
                    stderr_text.push_str(&format!("which: {name} is a Flint builtin, not a file\n"));
                    found_builtin = true;
                }
            }
            let status = if !operands.is_empty() && found_builtin { 0 } else { 1 };
            let mut result = output(Vec::new(), status, cwd);
            result.stderr = stderr_text.into_bytes();
            Ok(result)
        }
        "type" => {
            // Observed reference semantics: every operand reports on STDOUT
            // (both the builtin line and `name: not found`), and the status
            // is 0 only when every operand resolved.
            let mut stdout_text = String::new();
            let mut all_found = true;
            for name in args {
                if FOUNDATION_BUILTINS.contains(&name.as_str()) {
                    stdout_text.push_str(&format!("{name} is a Flint builtin\n"));
                } else {
                    stdout_text.push_str(&format!("{name}: not found\n"));
                    all_found = false;
                }
            }
            let status = if args.is_empty() || all_found { 0 } else { 1 };
            Ok(output(stdout_text.into_bytes(), status, cwd))
        }
        "sleep" => run_sleep(args, None, cwd),
        "date" => {
            let plan = effects.date_plan.as_ref().expect("date interpretation");
            let now = std::time::SystemTime::now();
            let text = match &plan.format {
                Some(format) => render_strftime(now, format, "date", plan.utc)?,
                None => render_strftime(now, "%a %b %e %H:%M:%S %:z %Y", "date", plan.utc)?,
            };
            Ok(output(format!("{text}\n").into_bytes(), 0, cwd))
        }
        "seq" => {
            let plan = effects.seq_plan.as_ref().expect("seq interpretation");
            if let Some(message) = &plan.shell_refusal {
                let mut result = output(Vec::new(), 1, cwd);
                result.stderr = message.clone().into_bytes();
                return Ok(result);
            }
            let (start, step, end) = parse_seq_operands(&plan.operands)?;
            let decimals = plan
                .operands
                .iter()
                .map(|operand| decimals_in(operand))
                .max()
                .unwrap_or(0);
            let count: i64 = if step > 0.0 {
                if end < start {
                    0
                } else {
                    ((end - start) / step).floor() as i64 + 1
                }
            } else if step < 0.0 {
                if end > start {
                    0
                } else {
                    ((start - end) / (-step)).floor() as i64 + 1
                }
            } else {
                // A zero increment is a shell result, not an error envelope:
                // status 1 plus the observed stderr line.
                let mut result = output(Vec::new(), 1, cwd);
                result.stderr = b"seq: increment must not be zero\n".to_vec();
                return Ok(result);
            };
            if count > 1_000_000 {
                return Err(FlintError::new(
                    ErrorCode::ExecutionFailed,
                    "seq output exceeds the 1,000,000-line builtin cap",
                ));
            }
            let mut out = String::new();
            for index in 0..count {
                let value = start + (index as f64) * step;
                out.push_str(&format_seq_value(value, decimals));
                out.push('\n');
            }
            Ok(output(out.into_bytes(), 0, cwd))
        }
        // `env` prints and dispatches through the runtime (it needs the
        // shell's environment and the capability path for children); `timeout`
        // dispatches its child under a deadline the runtime owns.
        "env" | "timeout" => Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!("{name} requires runtime dispatch through FlintRuntime::execute"),
        )
        .construct(name)),
        "xargs" => {
            let plan = plan_xargs(args, input)?;
            let mut combined = output(Vec::new(), 0, cwd);
            let mut any_child_failed = false;
            for invocation in plan.invocations {
                let effects = interpret_builtin_effects(&plan.command, &invocation)?;
                let result = run_builtin_with_effects(
                    &plan.command,
                    &invocation,
                    &[],
                    cwd,
                    filesystem,
                    &effects,
                )?;
                combined.stdout.extend(result.stdout); combined.stderr.extend(result.stderr); combined.mutations.extend(result.mutations);
                // Keep dispatching after a failing child, then report the one
                // aggregate status the reference uses.
                any_child_failed |= result.code != 0;
            }
            combined.code = if any_child_failed { XARGS_CHILD_FAILURE_STATUS } else { 0 };
            Ok(combined)
        }
        // ponytail: xargs network children need C32's governed async dispatch;
        // refuse until they can share the parent authority, budget, and evidence.
        "fetch" | "curl" | "wget" => Err(FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!("{name} inside xargs requires governed fetch dispatch"),
        )
        .construct("xargs_fetch")),
        "tar" | "zip" | "unzip" => Err(FlintError::new(
            ErrorCode::InternalError,
            format!("{name} requires broker dispatch through FlintRuntime"),
        )
        .construct(name)),
        _ => Err(FlintError::new(
            ErrorCode::CapabilityRequired,
            format!("{name} is not a builtin capability"),
        )
        .construct("command")
        .with_steer(flint_core::Steer::new("request_capability").detail("command", name))),
    }
}

/// C43. Sleep the requested interval, in slices, so a `timeout` deadline can
/// end the wait early. `deadline: None` sleeps the full (clamped) interval.
///
/// The observed reference contract: a missing operand is a status-1 shell
/// result, an unparseable interval refuses as `ExecutionFailed`, negative
/// values clamp to zero, and anything above 300 seconds clamps to the 300
/// second upper bound. A deadline that fires returns exit 124 -- the
/// convention `timeout` reports, and the only path that produces it here.
pub(crate) fn run_sleep(
    args: &[String],
    deadline: Option<std::time::Instant>,
    cwd: &Path,
) -> Result<BuiltinOutput, FlintError> {
    run_sleep_with_clock(args, deadline, cwd, std::time::Instant::now, std::thread::sleep)
}

fn run_sleep_with_clock(
    args: &[String],
    deadline: Option<std::time::Instant>,
    cwd: &Path,
    now: impl Fn() -> std::time::Instant,
    sleep: impl Fn(std::time::Duration),
) -> Result<BuiltinOutput, FlintError> {
    let Some(raw) = args.first() else {
        let mut result = output(Vec::new(), 1, cwd);
        result.stderr = b"sleep: missing operand\n".to_vec();
        return Ok(result);
    };
    let text = raw.strip_suffix('s').unwrap_or(raw);
    let seconds: f64 = text.parse().map_err(|_| {
        FlintError::new(
            ErrorCode::ExecutionFailed,
            format!("sleep: invalid time interval: {raw}"),
        )
    })?;
    let seconds = seconds.clamp(0.0, 300.0);
    let start = now();
    loop {
        // The deadline wins the boundary tie: the executed reference
        // reports 124 for `timeout 5 sleep 5`, where the sleep would end
        // exactly at the deadline, so the deadline is checked BEFORE the
        // sleep's own completion.
        if let Some(deadline) = deadline {
            if now() >= deadline {
                return Ok(output(Vec::new(), 124, cwd));
            }
        }
        let elapsed = now().duration_since(start).as_secs_f64();
        if elapsed >= seconds {
            break;
        }
        let remaining = seconds - elapsed;
        let slice = remaining.min(0.05);
        sleep(std::time::Duration::from_secs_f64(slice));
    }
    Ok(output(Vec::new(), 0, cwd))
}

/// C30. `exit [N]`: the observed reference contract, parsed here and applied
/// by the runtime dispatcher (which owns the script loop that termination
/// stops). Bare `exit` ends the script with status 0; more than one operand
/// reports `too many arguments` and does NOT exit; an unparseable operand
/// still exits, with status 2 and the numeric-argument diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExitPlan {
    Bare,
    TooMany,
    Status(i64),
    Malformed(String),
}

pub(crate) fn plan_exit(args: &[String]) -> ExitPlan {
    let Some(raw) = args.first() else {
        return ExitPlan::Bare;
    };
    if args.len() > 1 {
        return ExitPlan::TooMany;
    }
    match raw.parse::<i64>() {
        Ok(code) => ExitPlan::Status(code),
        Err(_) => ExitPlan::Malformed(raw.clone()),
    }
}

/// One piece of a strftime-style format: either a chrono specifier (already
/// validated against the supported set) or the nanoseconds field, which has
/// no chrono specifier and is rendered directly.
enum StrftimePiece {
    Chrono(String),
    Nanos,
}

/// Translate a user `+FORMAT` into renderable pieces, refusing any specifier
/// outside the supported set with the tool's observed refusal shape
/// (`date does not support %Q`). The set covers everything the executed
/// reference matrices use plus the pieces the default formats need.
fn translate_strftime(format: &str, tool: &str) -> Result<Vec<StrftimePiece>, FlintError> {
    let mut pieces = Vec::new();
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            pieces.push(StrftimePiece::Chrono(c.to_string()));
            continue;
        }
        let Some(spec) = chars.next() else {
            return Err(FlintError::new(
                ErrorCode::UnsupportedConstruct,
                format!("{tool} does not support %"),
            ));
        };
        match spec {
            'Y' | 'm' | 'd' | 'H' | 'M' | 'S' | 'a' | 'b' | 'e' | 'z' | 'Z' => {
                pieces.push(StrftimePiece::Chrono(format!("%{spec}")));
            }
            ':' => match chars.next() {
                Some('z') => pieces.push(StrftimePiece::Chrono("%:z".into())),
                _ => {
                    return Err(FlintError::new(
                        ErrorCode::UnsupportedConstruct,
                        format!("{tool} does not support %:"),
                    ));
                }
            },
            '.' => {
                let mut digits = String::new();
                while let Some(d) = chars.peek() {
                    if d.is_ascii_digit() {
                        digits.push(*d);
                        chars.next();
                    } else {
                        break;
                    }
                }
                match chars.next() {
                    Some('f') => pieces.push(StrftimePiece::Chrono(format!("%.{digits}f"))),
                    _ => {
                        return Err(FlintError::new(
                            ErrorCode::UnsupportedConstruct,
                            format!("{tool} does not support %."),
                        ));
                    }
                }
            }
            'N' => pieces.push(StrftimePiece::Nanos),
            '%' => pieces.push(StrftimePiece::Chrono("%%".into())),
            other => {
                return Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    format!("{tool} does not support %{other}"),
                ));
            }
        }
    }
    Ok(pieces)
}

/// Render `format` against `time`, in UTC when `utc` else the shell's local
/// zone. Used by `date` and by `ls --time-style=+FORMAT`.
pub(crate) fn render_strftime(
    time: std::time::SystemTime,
    format: &str,
    tool: &str,
    utc: bool,
) -> Result<String, FlintError> {
    let pieces = translate_strftime(format, tool)?;
    let dt: chrono::DateTime<chrono::FixedOffset> = if utc {
        chrono::DateTime::<chrono::Utc>::from(time).fixed_offset()
    } else {
        chrono::DateTime::<chrono::Local>::from(time).fixed_offset()
    };
    let mut out = String::new();
    for piece in pieces {
        match piece {
            StrftimePiece::Chrono(spec) => out.push_str(&dt.format(&spec).to_string()),
            StrftimePiece::Nanos => out.push_str(&format!("{:09}", dt.timestamp_subsec_nanos())),
        }
    }
    Ok(out)
}

/// Parse `seq`'s 1-3 operands into (start, step, end). An unparseable operand
/// refuses as `ExecutionFailed` with the observed message.
fn parse_seq_operands(operands: &[String]) -> Result<(f64, f64, f64), FlintError> {
    let numbers: Vec<f64> = operands
        .iter()
        .map(|operand| {
            operand.parse::<f64>().map_err(|_| {
                FlintError::new(ErrorCode::ExecutionFailed, "seq: invalid numeric operand")
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(match numbers.len() {
        1 => (1.0, 1.0, numbers[0]),
        2 => (numbers[0], 1.0, numbers[1]),
        _ => (numbers[0], numbers[1], numbers[2]),
    })
}

/// Decimal places after the '.' in an operand as written; drives `seq`'s
/// output precision so `seq 0 0.5 1` renders `0`, `0.5`, `1`.
fn decimals_in(text: &str) -> usize {
    match text.split_once('.') {
        Some((_, fraction)) => fraction.len(),
        None => 0,
    }
}

/// Render one `seq` value with the operands' precision, then trim trailing
/// zeros and a trailing dot so integral values print as integers.
fn format_seq_value(value: f64, decimals: usize) -> String {
    let text = format!("{:.*}", decimals, value);
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LsOptions {
    all: bool,
    almost_all: bool,
    directory: bool,
    /// C38: `-l`/`--long` long-format rows.
    long: bool,
    /// C38: `-t` newest-first ordering.
    time_sort: bool,
    /// C38: `--time-style=full-iso` or `+FORMAT`; `locale` is refused at
    /// parse with the observed supported-list message.
    time_style: Option<LsTimeStyle>,
}

/// The `--time-style` renderings ls supports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LsTimeStyle {
    FullIso,
    Format(String),
}

fn parse_ls_args(args: &[String]) -> Result<(LsOptions, Vec<String>), FlintError> {
    let mut options = LsOptions::default();
    let mut paths = Vec::new();
    let mut options_enabled = true;
    for arg in args {
        if options_enabled && arg == "--" {
            options_enabled = false;
            continue;
        }
        if options_enabled && arg == "--time-style=locale" {
            return Err(FlintError::new(
                ErrorCode::UnsupportedConstruct,
                "Flint does not support ls --time-style=locale; supported: full-iso or +FORMAT; rewrite using the supported batch-shell subset",
            ));
        }
        if options_enabled && arg.starts_with("--time-style=") {
            let value = arg["--time-style=".len()..].to_string();
            options.time_style = Some(if value == "full-iso" {
                LsTimeStyle::FullIso
            } else if let Some(spec) = value.strip_prefix('+') {
                // Validate the strftime set now so an unknown specifier
                // refuses at parse, exactly as the date refusal does.
                translate_strftime(spec, "ls")?;
                LsTimeStyle::Format(spec.to_string())
            } else {
                return Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    format!(
                        "Flint does not support ls --time-style={value}; supported: full-iso or +FORMAT; rewrite using the supported batch-shell subset"
                    ),
                ));
            });
            continue;
        }
        if options_enabled && arg == "-a" {
            options.all = true;
            continue;
        }
        if options_enabled && arg == "-A" {
            options.almost_all = true;
            continue;
        }
        if options_enabled && arg == "-d" {
            options.directory = true;
            continue;
        }
        if options_enabled && arg == "-l" {
            options.long = true;
            continue;
        }
        if options_enabled && arg == "-t" {
            options.time_sort = true;
            continue;
        }
        if options_enabled && matches!(arg.as_str(), "--all" | "--almost-all" | "--directory" | "--long") {
            match arg.as_str() {
                "--all" => options.all = true,
                "--almost-all" => options.almost_all = true,
                "--directory" => options.directory = true,
                "--long" => options.long = true,
                _ => unreachable!(),
            }
            continue;
        }
        if options_enabled && arg.starts_with('-') && arg != "-" {
            for flag in arg[1..].chars() {
                match flag {
                    'a' => options.all = true,
                    'A' => options.almost_all = true,
                    'd' => options.directory = true,
                    'l' => options.long = true,
                    't' => options.time_sort = true,
                    '1' => {}
                    _ => {
                        return Err(FlintError::new(
                            ErrorCode::UnsupportedConstruct,
                            format!(
                                "Flint does not support ls flag {arg} (supported: -a --all -A --almost-all -l --long -d --directory -t -1); rewrite using the supported batch-shell subset"
                            ),
                        ));
                    }
                }
            }
            continue;
        }
        paths.push(arg.clone());
    }
    Ok((options, paths))
}

fn run_ls(
    options: &LsOptions,
    interpreted_targets: &[String],
    cwd: &Path,
    filesystem: &FileSystem,
) -> Result<BuiltinOutput, FlintError> {
    let options = options.clone();
    let targets = interpreted_targets.to_vec();

    let mut files: Vec<(String, Option<std::fs::Metadata>)> = Vec::new();
    let mut directories = Vec::new();
    let mut stderr = Vec::new();
    for target in targets {
        match filesystem.metadata(cwd, Path::new(&target)) {
            Ok(metadata) if metadata.is_dir() && !options.directory => {
                directories.push(target);
            }
            Ok(metadata) => files.push((target, Some(metadata))),
            Err(_) => stderr.push(format!(
                "ls: cannot access '{target}': No such file or directory"
            )),
        }
    }

    // `-t` orders newest-first; the name breaks ties. Byte-order sort is the
    // default everywhere else (the observed Alpha/Beta/delta/gamma order).
    let order_entries = |entries: &mut Vec<(String, Option<std::fs::Metadata>)>| {
        if options.time_sort {
            entries.sort_by(|(a, a_meta), (b, b_meta)| {
                let a_time = a_meta.as_ref().and_then(|m| m.modified().ok());
                let b_time = b_meta.as_ref().and_then(|m| m.modified().ok());
                b_time.cmp(&a_time).then_with(|| a.cmp(b))
            });
        } else {
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
        }
    };
    order_entries(&mut files);
    directories.sort();

    let section_count = usize::from(!files.is_empty()) + directories.len();
    let labelled = section_count > 1;
    let mut sections: Vec<(Option<String>, Vec<String>)> = Vec::new();
    if !files.is_empty() {
        let mut rows = Vec::new();
        for (name, metadata) in &files {
            rows.push(render_ls_entry(name, metadata.as_ref(), &options)?);
        }
        sections.push((None, rows));
    }
    for directory in directories {
        let mut entries: Vec<(String, Option<std::fs::Metadata>)> = filesystem
            .read_dir(cwd, Path::new(&directory))?
            .into_iter()
            .filter_map(|entry| entry.file_name().map(|name| name.to_string_lossy().into_owned()))
            .filter(|name| {
                options.all || options.almost_all || !name.starts_with('.')
            })
            .map(|name| {
                let path = Path::new(&directory).join(&name);
                let metadata = filesystem.metadata(cwd, &path).ok();
                (name, metadata)
            })
            .collect();
        if options.all {
            let dot = filesystem.metadata(cwd, Path::new(&directory)).ok();
            entries.push((String::from("."), dot.clone()));
            entries.push((String::from(".."), dot));
        }
        order_entries(&mut entries);
        let mut rows = Vec::new();
        for (name, metadata) in &entries {
            rows.push(render_ls_entry(name, metadata.as_ref(), &options)?);
        }
        sections.push((labelled.then_some(directory.clone()), rows));
    }

    let mut out = String::new();
    for (index, (label, entries)) in sections.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if let Some(label) = label {
            out.push_str(label);
            out.push_str(":\n");
        }
        for entry in entries {
            out.push_str(entry);
            out.push('\n');
        }
    }
    let status = if stderr.is_empty() { 0 } else { 2 };
    let mut result = output(out.into_bytes(), status, cwd);
    if !stderr.is_empty() {
        result.stderr = format!("{}\n", stderr.join("\n")).into_bytes();
    }
    Ok(result)
}

/// One ls entry: a plain name, or a `-l` row in the observed reference shape
/// `{mode} ? ? ? {size} {date} {name}`. Directories report size 0; the
/// executable bit comes from a case-insensitive Windows-executable extension
/// (the observed `tool.CMD` row).
fn render_ls_entry(
    name: &str,
    metadata: Option<&std::fs::Metadata>,
    options: &LsOptions,
) -> Result<String, FlintError> {
    let Some(metadata) = metadata else {
        return Ok(name.to_string());
    };
    if !options.long {
        return Ok(name.to_string());
    }
    let is_dir = metadata.is_dir();
    let executable = !is_dir && executable_by_extension(name);
    let type_char = if is_dir { 'd' } else { '-' };
    let permission = if is_dir || executable { "rwx" } else { "rw-" };
    let size = if is_dir { 0 } else { metadata.len() };
    let modified = metadata
        .modified()
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let rendered = match &options.time_style {
        None => render_strftime(modified, "%b %e %H:%M", "ls", false)?,
        Some(LsTimeStyle::FullIso) => render_strftime(modified, "%Y-%m-%d %H:%M:%S%.9f %z", "ls", false)?,
        Some(LsTimeStyle::Format(spec)) => render_strftime(modified, spec, "ls", false)?,
    };
    Ok(format!("{type_char}{permission}?????? ? ? ? {size} {rendered} {name}"))
}

/// Windows executable extensions, matched case-insensitively: the observed
/// `tool.CMD` row renders `-rwx` while `.txt` and `.bin` stay `-rw-`.
fn executable_by_extension(name: &str) -> bool {
    matches!(
        Path::new(name)
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .as_deref(),
        Some("cmd" | "bat" | "exe" | "com")
    )
}

#[cfg(test)]
mod tests {
    use super::{
        interpret_builtin_effects, run_builtin, run_builtin_with_effects, DuEntrySnapshot,
        DuTargetSnapshot, DuTraversalSnapshot, ErrorCode,
    };
    use crate::filesystem::FileSystem;

    #[test]
    fn sleep_clamp_and_deadline_use_controllable_time() {
        use std::cell::Cell;
        use std::path::Path;
        use std::time::{Duration, Instant};

        let cases = [
            ("-5", None, 0, Duration::ZERO),
            ("0.05s", None, 0, Duration::from_millis(50)),
            ("299", None, 0, Duration::from_secs(299)),
            ("300", None, 0, Duration::from_secs(300)),
            ("3600", None, 0, Duration::from_secs(300)),
            ("3600", Some(1), 124, Duration::from_secs(1)),
            ("5", Some(5), 124, Duration::from_secs(5)),
        ];
        for (raw, deadline_secs, expected_code, expected_elapsed) in cases {
            let start = Instant::now();
            let clock = Cell::new(start);
            let deadline = deadline_secs.map(|seconds| start + Duration::from_secs(seconds));
            let result = super::run_sleep_with_clock(
                &[raw.into()], deadline, Path::new("."),
                || clock.get(),
                |duration| {
                    assert!(duration > Duration::ZERO && duration <= Duration::from_millis(50));
                    clock.set(clock.get() + duration);
                },
            ).unwrap();
            assert_eq!(result.code, expected_code, "{raw}, deadline {deadline_secs:?}");
            assert_eq!(clock.get().duration_since(start), expected_elapsed, "{raw}");
            assert!(result.stdout.is_empty() && result.stderr.is_empty());
        }
    }

    #[test]
    fn c10_effect_interpretation_is_side_effect_free_and_uses_builtin_targets() {
        let ls = interpret_builtin_effects("ls", &["--".into(), "-secret".into()]).unwrap();
        assert_eq!(ls.reads, vec!["-secret"]);
        assert_eq!(ls.ls_plan.unwrap().targets, vec!["-secret"]);
        // C34: multiple operands are refused, but only after BOTH operands
        // are declared as reads, so an authorization denial still outranks
        // the refusal. The refusal is deferred to execution (D-17).
        let effects = interpret_builtin_effects("head", &["denied.txt".into(), "allowed.txt".into()]).unwrap();
        assert_eq!(effects.reads, vec!["denied.txt", "allowed.txt"]);
        assert_eq!(
            effects.head_tail_plan.as_ref().and_then(|plan| plan.refusal.as_deref()),
            Some("head/tail with multiple files")
        );
        assert_eq!(interpret_builtin_effects("wc", &["denied.txt".into(), "allowed.txt".into()]).unwrap().reads, vec!["denied.txt", "allowed.txt"]);
        assert_eq!(
            interpret_builtin_effects("test", &["-s".into(), "empty-or-not.txt".into()])
                .unwrap()
                .reads,
            vec!["empty-or-not.txt"]
        );
    }

    #[test]
    fn du_execution_uses_only_its_interpreted_root_target() {
        let workspace = tempfile::tempdir().unwrap();
        let filesystem = FileSystem::new(workspace.path()).unwrap();
        filesystem
            .write(
                workspace.path(),
                std::path::Path::new("authorized.bin"),
                &vec![b'a'; 1536],
                false,
            )
            .unwrap();
        filesystem
            .write(
                workspace.path(),
                std::path::Path::new("broader.bin"),
                &vec![b'b'; 3072],
                false,
            )
            .unwrap();

        let authorized = ["-sh".into(), "authorized.bin".into()];
        let mut effects = interpret_builtin_effects("du", &authorized).unwrap();
        assert_eq!(effects.reads, vec!["authorized.bin"]);
        effects.du_snapshot = Some(DuTraversalSnapshot {
            targets: vec![DuTargetSnapshot {
                display: "authorized.bin".into(),
                bytes: 1536,
                is_directory: false,
                entries_postorder: vec![DuEntrySnapshot {
                    display: "authorized.bin".into(),
                    bytes: 1536,
                    is_directory: false,
                }],
            }],
        });

        let changed = ["-sh".into(), "broader.bin".into()];
        let result = run_builtin_with_effects(
            "du",
            &changed,
            &[],
            workspace.path(),
            &filesystem,
            &effects,
        )
        .unwrap();

        assert_eq!(result.stdout, b"1.5K\tauthorized.bin\n");
    }

    #[test]
    fn du_effects_authorize_default_and_every_explicit_target() {
        let default = interpret_builtin_effects("du", &[]).unwrap();
        assert_eq!(default.reads, vec!["."]);

        let multiple = interpret_builtin_effects(
            "du",
            &["-s".into(), "Alpha".into(), "Beta".into()],
        )
        .unwrap();
        assert_eq!(multiple.reads, vec!["Alpha", "Beta"]);
        let plan = multiple.du_plan.unwrap();
        assert!(plan.summarize);
        assert!(!plan.human_readable);
        assert_eq!(plan.targets, vec!["Alpha", "Beta"]);
    }

    /// Whether an argument is one of `comm`'s bundled column selectors (`-1`, `-12`).
fn is_column_selector(arg: &str) -> bool {
    arg.len() > 1
        && arg.starts_with('-')
        && arg[1..].bytes().all(|byte| matches!(byte, b'1' | b'2' | b'3'))
}

#[test]
    fn c44_text_utilities_match_the_pinned_gnu_fixture() {
        // The same fixture drives the Code Dweller implementation, so both
        // sides are held to one set of captured expectations.
        #[derive(serde::Deserialize)]
        struct Fixture {
            files: std::collections::BTreeMap<String, String>,
            cases: Vec<Case>,
            /// Forms outside the owned scope. Agreement required is between the
            /// two Flint implementations, not with the reference.
            #[serde(default)]
            refusals: Vec<Refusal>,
        }
        #[derive(serde::Deserialize)]
        struct Refusal {
            id: String,
            builtin: String,
            args: Vec<String>,
            #[serde(default)]
            stderr: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Case {
            id: String,
            builtin: String,
            args: Vec<String>,
            expected: Expected,
        }
        #[derive(serde::Deserialize)]
        struct Expected {
            status: i32,
            stdout: String,
            stderr: String,
        }

        let fixture: Fixture =
            serde_json::from_str(include_str!("../../../corpus/convergence/c44-cases-v1.json"))
                .expect("C44 fixture parses");
        assert!(fixture.cases.len() + fixture.refusals.len() >= 40, "fixture lost cases");

        // Authorization is derived separately from dispatch here, so this checks
        // the two agree: the declared reads are exactly the file operands, and a
        // rejected argv declares none at all.
        let invocations: Vec<(&str, &Vec<String>)> = fixture
            .cases
            .iter()
            .map(|case| (case.builtin.as_str(), &case.args))
            .chain(
                fixture.refusals.iter().map(|item| (item.builtin.as_str(), &item.args)),
            )
            .collect();
        for (builtin, args) in invocations {
            let effects = interpret_builtin_effects(builtin, args).expect("interpretation");
            // Operands are matched the way each parser sees them: option-shaped
            // arguments are not operands unless `--` ended option parsing, and
            // `-d` swallows its following argument -- which is why
            // `paste -d p1.txt p2.txt` reads p2.txt alone.
            let expected: Vec<String> = {
                let mut options = true;
                let mut out = Vec::new();
                let mut index = 0usize;
                while index < args.len() {
                    let arg = args[index].as_str();
                    if options && arg == "--" {
                        options = false;
                        index += 1;
                        continue;
                    }
                    if options && arg == "-d" && builtin == "paste" {
                        // `-d` swallows its argument; an unusable escape there
                        // is itself a refusal, so parsing stops with no reads.
                        match args.get(index + 1) {
                            Some(raw) if super::expand_delimiters(raw).is_ok() => {}
                            _ => break,
                        }
                        index += 2;
                        continue;
                    }
                    if options && arg.starts_with('-') && arg != "-" {
                        // A recognised option is skipped; an unrecognised one
                        // ends parsing, because a rejected argv declares no
                        // reads and execution refuses before opening anything.
                        let recognised = arg == "-ba"
                            || arg == "--check-order"
                            || arg == "--nocheck-order"
                            || arg == "-s"
                            || (builtin == "comm" && is_column_selector(arg));
                        if !recognised {
                            break;
                        }
                        index += 1;
                        continue;
                    }
                    if fixture.files.contains_key(arg) {
                        out.push(arg.to_string());
                    }
                    index += 1;
                }
                out
            };
            assert_eq!(
                effects.reads, expected,
                "{builtin} {args:?}: declared reads must match dispatch operands"
            );
        }

        for case in &fixture.cases {
            let workspace = tempfile::tempdir().unwrap();
            let filesystem = FileSystem::new(workspace.path()).unwrap();
            for (name, content) in &fixture.files {
                filesystem
                    .write(
                        workspace.path(),
                        &workspace.path().join(name),
                        content.as_bytes(),
                        false,
                    )
                    .unwrap();
            }
            // Cases pass `-` to mean stdin; supply an empty stdin so the
            // expectation matches what the reference saw.
            let result = run_builtin(
                &case.builtin,
                &case.args,
                b"",
                workspace.path(),
                &filesystem,
            )
            .unwrap_or_else(|error| panic!("{} ({}) returned error: {error:?}", case.id, case.builtin));

            assert_eq!(result.code, case.expected.status, "{}: status mismatch", case.id);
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
            let filesystem = FileSystem::new(workspace.path()).unwrap();
            for (name, content) in &fixture.files {
                filesystem
                    .write(
                        workspace.path(),
                        &workspace.path().join(name),
                        content.as_bytes(),
                        false,
                    )
                    .unwrap();
            }
            let result = run_builtin(
                &refusal.builtin,
                &refusal.args,
                b"",
                workspace.path(),
                &filesystem,
            )
            .unwrap_or_else(|error| panic!("{} returned error: {error:?}", refusal.id));

            // A refusal must be a shell failure -- status 1, empty stdout -- not
            // a silent success and not a runtime error.
            assert_eq!(result.code, 1, "{}: refusal must set status 1", refusal.id);
            assert_eq!(result.stdout.len(), 0, "{}: refusal must not write stdout", refusal.id);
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
    fn direct_du_helper_fails_closed_without_runtime_authorization() {
        let workspace = tempfile::tempdir().unwrap();
        let filesystem = FileSystem::new(workspace.path()).unwrap();

        let error = run_builtin(
            "du",
            &["-sh".into(), ".".into()],
            &[],
            workspace.path(),
            &filesystem,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
        assert!(error.message.contains("FlintRuntime::execute"));
    }

    #[test]
    fn c10_find_execution_consumes_the_authorized_interpretation() {
        let workspace = tempfile::tempdir().unwrap();
        let filesystem = FileSystem::new(workspace.path()).unwrap();
        filesystem
            .create_dir(workspace.path(), std::path::Path::new("allowed"), false)
            .unwrap();
        filesystem
            .create_dir(workspace.path(), std::path::Path::new("broader"), false)
            .unwrap();
        let authorized = ["allowed".into(), "-maxdepth".into(), "0".into()];
        let effects = interpret_builtin_effects("find", &authorized).unwrap();

        let broadened = [".".into(), "-maxdepth".into(), "0".into()];
        let result = run_builtin_with_effects(
            "find",
            &broadened,
            &[],
            workspace.path(),
            &filesystem,
            &effects,
        )
        .unwrap();

        assert_eq!(result.stdout, b"allowed\n");
    }

    #[test]
    fn c10_ls_execution_consumes_the_authorized_target_and_mode() {
        let workspace = tempfile::tempdir().unwrap();
        let filesystem = FileSystem::new(workspace.path()).unwrap();
        filesystem
            .create_dir(workspace.path(), std::path::Path::new("allowed"), false)
            .unwrap();
        filesystem
            .write(
                workspace.path(),
                std::path::Path::new("allowed/inside.txt"),
                b"inside\n",
                false,
            )
            .unwrap();
        filesystem
            .create_dir(workspace.path(), std::path::Path::new("broader"), false)
            .unwrap();
        filesystem
            .write(
                workspace.path(),
                std::path::Path::new("broader/other.txt"),
                b"other\n",
                false,
            )
            .unwrap();
        let authorized = ["-d".into(), "allowed".into()];
        let effects = interpret_builtin_effects("ls", &authorized).unwrap();

        let broadened = ["broader".into()];
        let result = run_builtin_with_effects(
            "ls",
            &broadened,
            &[],
            workspace.path(),
            &filesystem,
            &effects,
        )
        .unwrap();

        assert_eq!(result.stdout, b"allowed\n");
    }
}
