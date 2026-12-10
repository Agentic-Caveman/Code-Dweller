use super::{
    archive, coreutils,
    error::{FlintError, FlintErrorCode, IoFailure, MutationOperand},
    fetch,
    host::FlintHost,
    http::NetworkEvidence,
    io::{resolve_path, FlintIo},
    manifest::CapabilityManifest,
    search::{self, FileOutcome, SearchTarget},
};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct CommandResult {
    pub status: i32,
    pub native_status: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Effect-ledger record for builtins that touched the network (`fetch`).
    pub network: Option<NetworkEvidence>,
}

impl CommandResult {
    pub fn success(stdout: impl Into<Vec<u8>>) -> Self {
        Self { status: 0, native_status: None, stdout: stdout.into(), stderr: Vec::new(), network: None }
    }

    pub fn failure(message: impl Into<String>) -> Self {
        Self { status: 1, native_status: None, stdout: Vec::new(), stderr: message.into().into_bytes(), network: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CpPlan {
    pub recursive: bool,
    pub paths: Option<(Vec<String>, String)>,
    pub lone_operand: Option<String>,
}

pub(crate) enum C31Plan {
    Cp(CpPlan),
    Diff(coreutils::DiffPlan),
    Test(TestPlan),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TestPlan {
    NoArgs,
    Single(String),
    File { operator: String, path: String },
    String { left: String, operator: String, right: String },
    Numeric { left: i64, operator: String, right: i64 },
}

pub struct BuiltinContext<'a> {
    pub io: &'a FlintIo<'a>,
    pub cwd: &'a mut PathBuf,
    pub logical_cwd: Option<&'a mut PathBuf>,
    pub env: &'a mut BTreeMap<String, String>,
    pub host: &'a dyn FlintHost,
    pub manifest: &'a CapabilityManifest,
    /// Set by `exit` to stop the script after the current command. `exit` is the
    /// one builtin whose effect is on the shell rather than on its own output,
    /// so it needs a channel a return value cannot provide.
    pub pending_exit: &'a mut Option<i32>,
}

pub fn run(
    name: &str,
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<Option<CommandResult>, FlintError> {
    run_with_plan(name, args, stdin, context, None)
}

pub(crate) fn run_with_plan(
    name: &str,
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
    plan: Option<&C31Plan>,
) -> Result<Option<CommandResult>, FlintError> {
    let result = match name {
        ":" | "true" => CommandResult::success(Vec::new()),
        "false" => CommandResult::failure(""),
        "echo" => echo(args),
        "printf" => printf(args)?,
        "pwd" => {
            let path = if args.iter().any(|arg| arg == "-P") { context.cwd.as_path() }
                else { context.logical_cwd.as_deref().map(PathBuf::as_path).unwrap_or(context.cwd.as_path()) };
            CommandResult::success(format!("{}\n", path.display()).into_bytes())
        },
        "cd" => change_dir(args, context)?,
        "export" => export(args, context)?,
        "unset" => unset(args, context)?,
        // FLINT-FLAG-001: `cat` reads no flags at all, so -n/-A/-v/-b/-E were
        // discarded and the file came out unnumbered at exit 0.
        // `cat` is the ONLY builtin here that accepts more than one operand —
        // every other reader refuses the form outright — so it is the only one
        // that can exhibit multi-operand continuation at all.
        "cat" => {
            reject_unknown_flags("cat", args, &[])?;
            let read = read_inputs(args, stdin, context)?;
            let mut result = CommandResult::success(read.bytes);
            // Each failed operand contributes its own diagnostic, and any
            // failure makes the command fail while the operands that DID read
            // still produce their output.
            for (name, failure) in &read.failures {
                let reported = operand_failure("cat", name, failure);
                result.stderr.extend(reported.stderr);
                result.status = reported.status;
            }
            result
        }
        "ls" => list(args, context)?,
        "mkdir" => mkdir(args, context)?,
        "rm" => remove(args, context)?,
        "cp" | "copy" => {
            let owned;
            let copy_plan = match plan {
                Some(C31Plan::Cp(plan)) => plan,
                _ => {
                    owned = parse_copy_args(name, args)?;
                    &owned
                }
            };
            copy(copy_plan, context)?
        }
        "mv" => move_path(args, context)?,
        // Windows CMD/DOS file verbs, aliased to their coreutils equivalents.
        // Local models on native Windows emit these constantly; serving them
        // (rather than steering) mirrors the windows-paths accommodation. Slash
        // flags are not translated — see docs/specs/flint-dos-verb-aliasing.md.
        "move" | "ren" | "rename" => move_path(args, context)?,
        "del" | "erase" => remove_dos_alias(args, context)?,
        "md" => mkdir_dos_alias(args, context)?,
        "dir" => list(args, context)?,
        // DOS text search aliased to grep, with its common slash-flags
        // translated (/I → -i, /N → -n). See findstr_to_grep_args.
        "findstr" => grep(&findstr_to_grep_args(args), stdin, context)?,
        "touch" => touch(args, context)?,
        "head" => head_tail(args, stdin, context, true)?,
        "tail" => head_tail(args, stdin, context, false)?,
        "wc" => wc(args, stdin, context)?,
        "sort" => sort_lines(args, stdin, context)?,
        "uniq" => uniq(args, stdin, context)?,
        "grep" => grep(args, stdin, context)?,
        "sed" => sed(args, stdin, context)?,
        "awk" => awk(args, stdin, context)?,
        "test" | "[" => {
            let owned;
            let test_plan = match plan {
                Some(C31Plan::Test(plan)) => plan,
                _ => {
                    owned = parse_test_invocation(name, args)?;
                    &owned
                }
            };
            test(test_plan, context)?
        }
        "exit" => exit_builtin(args, context),
        "basename" => CommandResult::success(basename(args).into_bytes()),
        "dirname" => dirname(args)?,
        // WS-A: first-party HTTP.
        "fetch" | "curl" | "wget" => fetch::run(name, args, context)?,
        // WS-B Tier 1.
        "find" => coreutils::find(args, context)?,
        "diff" => {
            let owned;
            let diff_plan = match plan {
                Some(C31Plan::Diff(plan)) => plan,
                _ => {
                    owned = coreutils::parse_diff_args(args)?;
                    &owned
                }
            };
            coreutils::diff(diff_plan, stdin, context)?
        }
        "cut" => coreutils::cut(args, stdin, context)?,
        "tr" => coreutils::tr(args, stdin)?,
        "tee" => coreutils::tee(args, stdin, context)?,
        "which" => coreutils::which(args, context)?,
        "type" => coreutils::type_builtin(args, context)?,
        "command" => coreutils::command_v(args, context)?,
        "sleep" => coreutils::sleep_builtin(args, context)?,
        "date" => coreutils::date(args)?,
        "seq" => coreutils::seq(args)?,
        // WS-B Tier 2: archives and integrity.
        "tar" => archive::tar(args, stdin, context)?,
        "zip" => archive::zip(args, context)?,
        "unzip" => archive::unzip(args, context)?,
        "sha256sum" | "md5sum" => archive::hash_sum(name, args, stdin, context)?,
        // WS-B Tier 3.
        "nl" => coreutils::nl(args, stdin, context)?,
        "rev" => coreutils::rev(args, stdin, context)?,
        "paste" => coreutils::paste(args, stdin, context)?,
        "comm" => coreutils::comm(args, stdin, context)?,
        "du" => coreutils::du(args, context)?,
        "df" => coreutils::df(args, context)?,
        "realpath" => coreutils::realpath(args, context)?,
        "readlink" => coreutils::readlink(args, context)?,
        "stat" => coreutils::stat(args, context)?,
        "ps" => coreutils::ps(args, context)?,
        "kill" => coreutils::kill(args, context)?,
        _ => return Ok(None),
    };
    Ok(Some(result))
}

/// Every builtin name, including the executor-handled special forms (`xargs`,
/// `timeout`, `env`) that need full command-dispatch context. One registry so
/// `is_builtin` and dispatch can never drift apart.
pub const BUILTIN_NAMES: &[&str] = &[
    ":", "true", "false", "echo", "printf", "pwd", "cd", "export", "unset", "cat", "ls", "mkdir",
    "rm", "cp", "mv", "touch", "head", "tail", "wc", "sort", "uniq", "grep", "sed", "awk", "test",
    "[", "basename", "dirname", "exit",
    // Windows CMD/DOS aliases (see dispatch above).
    "move", "ren", "rename", "copy", "del", "erase", "md", "dir", "findstr",
    // WS-A
    "fetch", "curl", "wget",
    // WS-B Tier 1
    "find", "diff", "cut", "tr", "tee", "which", "type", "command", "sleep", "date", "seq", "xargs", "env",
    // WS-B Tier 2
    "tar", "zip", "unzip", "sha256sum", "md5sum",
    // WS-B Tier 3
    "nl", "rev", "paste", "comm", "du", "df", "realpath", "readlink", "stat", "timeout", "ps",
    "kill",
];

pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

#[cfg(test)]
mod simple_status_builtin_contract_tests {
    use super::{is_builtin, run, BuiltinContext};
    use crate::flint::{host::StandaloneHost, io::FlintIo, manifest::CapabilityManifest};
    use std::collections::BTreeMap;

    #[test]
    fn colon_true_and_false_ignore_arguments_and_return_shell_statuses() {
        let workspace = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(workspace.path(), &io).unwrap();
        let mut cwd = workspace.path().to_path_buf();
        let mut env = BTreeMap::new();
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

        for (name, arguments, expected_status) in [
            (":", &["operand", "--unknown"][..], 0),
            ("true", &["--unknown"][..], 0),
            ("false", &["operand", "-x"][..], 1),
        ] {
            assert!(is_builtin(name));
            let args = arguments
                .iter()
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>();
            let result = run(name, &args, &[], &mut context)
                .unwrap()
                .expect("registered builtin must dispatch");
            assert_eq!(result.status, expected_status, "{name} {arguments:?}");
            assert!(result.stdout.is_empty(), "{name} {arguments:?}");
            assert!(result.stderr.is_empty(), "{name} {arguments:?}");
        }
    }
}

/// `exit [N]` — end the script with a status.
///
/// Missing entirely until now, and its absence was not quiet. Anything not in
/// [`BUILTIN_NAMES`] falls through to `manifest.resolve`, which asks the operator
/// to pin an absolute path for the command — so `exit` reached users as a
/// capability request to resolve `exit` from `PATH`. There is no `exit` binary on
/// any platform; it is a shell keyword. The request could not be granted, and
/// denying it teaches the agent to avoid an ordinary shell word.
///
/// Reported once in the mined corpus, which is exactly why it was never built:
/// the head census counted only the first command of a line, and `exit` almost
/// always follows a `||`.
///
/// Bash truncates the status to the low 8 bits, and a non-numeric operand is an
/// error that still exits — `exit foo` prints a diagnostic and leaves with 2.
fn exit_builtin(args: &[String], context: &mut BuiltinContext<'_>) -> CommandResult {
    let Some(raw) = args.first() else {
        *context.pending_exit = Some(0);
        return CommandResult::success(Vec::new());
    };
    // Bash reports too many arguments, returns 1, and does NOT exit.
    if args.len() > 1 {
        return CommandResult::failure("exit: too many arguments\n");
    }
    let Ok(code) = raw.parse::<i64>() else {
        // Bash still exits here, with a diagnostic and status 2.
        *context.pending_exit = Some(2);
        let mut result =
            CommandResult::failure(format!("exit: {raw}: numeric argument required\n"));
        result.status = 2;
        return result;
    };
    let status = (code & 0xff) as i32;
    *context.pending_exit = Some(status);
    let mut result = CommandResult::success(Vec::new());
    result.status = status;
    result
}

/// `basename NAME [SUFFIX]` — POSIX, including the suffix operand.
///
/// The suffix was read as nothing at all: `basename a/b/three.txt .txt` returned
/// `three.txt`, having taken the file name and discarded the second operand
/// without a word. Same defect as [`reject_unknown_flags`] documents for flags —
/// an operation doing something other than what it was asked and reporting
/// success — and it survived because no oracle fixture exercised `basename`.
///
/// A suffix equal to the whole result is left alone, so `basename .txt .txt` is
/// `.txt` rather than empty, matching coreutils.
// The operand list is lexical, not filesystem I/O. GNU dirname accepts
// multiple names; a leaf has parent ".", and a root remains its root.
pub(super) fn dirname_operands(args: &[String]) -> Result<Vec<&str>, FlintError> {
    let mut operands = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" { options = false; continue; }
        if options && arg.starts_with('-') && arg.len() > 1 {
            return Err(FlintError::runtime(FlintErrorCode::UnsupportedConstruct,
                format!("dirname does not support option {arg}; use dirname -- NAME")));
        }
        operands.push(arg.as_str());
    }
    Ok(operands)
}

fn dirname(args: &[String]) -> Result<CommandResult, FlintError> {
    let operands = dirname_operands(args)?;
    if operands.is_empty() {
        return Ok(CommandResult::failure("dirname: missing operand\n"));
    }
    let mut out = String::new();
    for operand in operands {
        let path = Path::new(operand);
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| if path.has_root() && path.parent().is_none() { path } else { Path::new(".") });
        out.push_str(&parent.to_string_lossy());
        out.push('\n');
    }
    Ok(CommandResult::success(out.into_bytes()))
}

fn basename(args: &[String]) -> String {
    let name = args.first().map(String::as_str).unwrap_or("");
    let base = Path::new(name)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let Some(suffix) = args.get(1).map(String::as_str).filter(|s| !s.is_empty()) else {
        return format!("{base}\n");
    };
    let trimmed = base
        .strip_suffix(suffix)
        .filter(|stripped| !stripped.is_empty())
        .unwrap_or(&base);
    format!("{trimmed}\n")
}

/// FLINT-FLAG-001: refuse a flag rather than discard it.
///
/// `operands` skips every argument that starts with `-` so the file operands can
/// be found, and each builtin then looks only for the flags it happens to
/// implement. Anything else vanished: `sort -u` returned duplicates, `mv -n`
/// overwrote the file it was told not to clobber, `cp -p` dropped the mode it
/// was asked to preserve. Exit 0 every time.
///
/// That is the same defect as the literal `sed s///` and the case-folded write
/// path: an operation quietly doing something other than what it was asked, and
/// reporting success. A matrix over these builtins is what surfaced it, which is
/// why the matrix is now a test.
/// `pub(super)` because C33 moved `md5sum`/`sha256sum` into `archive`, which
/// shares this module's operand rules rather than re-deriving them.
pub(super) fn reject_unknown_flags(
    command: &str,
    args: &[String],
    known: &[&str],
) -> Result<(), FlintError> {
    reject_unknown_flags_inner(command, args, known, false)
}

/// Run the same `reject_unknown_flags` guard dispatch runs, without executing.
///
/// The accepted sets live at the dispatch call sites; this keeps one copy by
/// delegating to the same helper rather than restating them.
// Part of the census/test validation façade in `flint::validate`, which is
// `cfg(test)`. Execution never calls this: dispatch runs the same guards
// inline. Gated to match its only caller rather than silenced with an allow,
// so it still fails the build if it genuinely stops being used.
#[cfg(test)]
pub fn validate_flag_guarded_argv(name: &str, args: &[String]) -> Result<(), FlintError> {
    match name {
        "cat" => reject_unknown_flags("cat", args, &[]),
        "grep" => reject_unknown_flags("grep", args, GREP_SUPPORTED_FLAGS),
        "head" | "tail" => parse_head_tail(name,args).map(|_|()),
        "uniq" => reject_unknown_flags("uniq", args, &["-c", "--count"]),
        "du" => super::coreutils::validate_du_args(args),
        "tee" => reject_unknown_flags("tee", args, &["-a", "--append"]),
        "cp" => parse_copy_args("cp", args).map(|_| ()),
        "mv" => reject_unknown_flags("mv", args, &[]),
        // C33: `hash_sum` guards its own flags, so the non-executing validator
        // has to reach the same verdict. Leaving the checksums out made this
        // table say "accepted" for exactly the argv dispatch refuses — the
        // drift this function exists to prevent.
        "md5sum" | "sha256sum" => reject_unknown_flags(name, args, &[]),
        _ => Ok(()),
    }
}

/// Same guard, reachable from the sibling builtin modules.
pub(super) fn reject_unknown_flags_for(
    command: &str,
    args: &[String],
    known: &[&str],
) -> Result<(), FlintError> {
    reject_unknown_flags(command, args, known)
}

fn reject_unknown_flags_inner(
    command: &str,
    args: &[String],
    known: &[&str],
    numeric_is_a_count: bool,
) -> Result<(), FlintError> {
    for arg in args {
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            continue;
        }
        if numeric_is_a_count && arg[1..].chars().all(|ch| ch.is_ascii_digit()) && arg.len() > 1 {
            continue;
        }
        // Long options and their `=value` forms.
        let name = arg.split('=').next().unwrap_or(arg);
        if known.contains(&name) {
            continue;
        }
        // A cluster of known single-letter flags (`-rn`) is fine; one unknown
        // letter in it is not.
        if !arg.starts_with("--") && arg.len() > 2 {
            let letters: Vec<String> = arg[1..].chars().map(|ch| format!("-{ch}")).collect();
            if letters.iter().all(|letter| known.contains(&letter.as_str())) {
                continue;
            }
        }
        return Err(FlintError::unsupported(
            format!("{command} flag {arg} (supported: {})", known.join(" ")),
            0,
        ));
    }
    Ok(())
}

pub(super) fn parse_mkdir_args(args: &[String]) -> Result<(bool, Vec<&str>), FlintError> {
    let mut parents = false;
    let mut operands = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && matches!(arg.as_str(), "-p" | "--parents") {
            parents = true;
        } else if options && arg.starts_with('-') && arg != "-" {
            return Err(FlintError::unsupported(
                format!("mkdir flag {arg} (supported: -p --parents)"),
                0,
            ));
        } else {
            operands.push(arg.as_str());
        }
    }
    Ok((parents, operands))
}

pub(super) fn parse_rm_args(args: &[String]) -> Result<(bool, bool, Vec<&str>), FlintError> {
    let mut force = false;
    let mut recursive = false;
    let mut operands = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && arg == "--force" {
            force = true;
        } else if options && arg == "--recursive" {
            recursive = true;
        } else if options && arg.starts_with('-') && arg != "-" {
            let flags = arg.strip_prefix('-').unwrap();
            if flags.is_empty() || !flags.chars().all(|flag| matches!(flag, 'f' | 'r' | 'R')) {
                return Err(FlintError::unsupported(
                    format!("rm flag {arg} (supported: -f -r -R -rf --force --recursive)"),
                    0,
                ));
            }
            force |= flags.contains('f');
            recursive |= flags.contains('r') || flags.contains('R');
        } else {
            operands.push(arg.as_str());
        }
    }
    Ok((force, recursive, operands))
}

pub(super) fn parse_touch_args(args: &[String]) -> Result<(Option<&str>, Vec<&str>), FlintError> {
    let mut timestamp = None;
    let mut operands = Vec::new();
    let mut options = true;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if options && arg == "--" {
            options = false;
            index += 1;
        } else if options && arg == "-t" {
            let Some(value) = args.get(index + 1) else {
                return Err(FlintError::unsupported("touch -t requires a timestamp", 0));
            };
            timestamp.get_or_insert(value.as_str());
            index += 2;
        } else if options && arg.starts_with('-') && arg != "-" {
            return Err(FlintError::unsupported(
                format!("touch flag {arg} (supported: -t)"),
                0,
            ));
        } else {
            operands.push(arg);
            index += 1;
        }
    }
    Ok((timestamp, operands))
}

fn echo(args: &[String]) -> CommandResult {
    let suppress_newline = args.first().is_some_and(|arg| arg == "-n");
    let values = if suppress_newline { &args[1..] } else { args };
    let mut output = values.join(" ");
    if !suppress_newline {
        output.push('\n');
    }
    CommandResult::success(output.into_bytes())
}

#[cfg(test)]
mod echo_contract_tests {
    use super::echo;

    #[test]
    fn only_exact_leading_n_is_a_flag_and_other_dash_args_are_literal() {
        let cases: &[(&[&str], &[u8])] = &[
            (&["-e"], b"-e\n"),
            (&["--", "-n"], b"-- -n\n"),
            (&["-nn"], b"-nn\n"),
            (&["-n", "-e"], b"-e"),
            (&["value", "-n"], b"value -n\n"),
            (&["-n"], b""),
            (&["-n", "value"], b"value"),
        ];

        for (args, expected) in cases {
            let argv = args.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
            let result = echo(&argv);
            assert_eq!(result.status, 0, "args={argv:?}");
            assert_eq!(result.stdout.as_slice(), *expected, "args={argv:?}");
        }
    }
}

/// Which formatting operations a `printf` format string asks for.
///
/// Recorded so the capability census can group by *operation requested* rather
/// than by "unsupported verb" — `%5.2f` and `%x` are different asks, and both
/// differ from a format that only uses `%s`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(test)]
pub struct ValidatedPrintf {
    /// Conversion characters present, in order of appearance.
    pub verbs: Vec<char>,
    /// Verbs outside the implemented `%s`/`%d`/`%c`/`%%` set. Non-empty means the
    /// builtin refuses.
    pub unsupported: Vec<char>,
}

pub(crate) fn printf_format_args(args: &[String]) -> &[String] {
    if args.first().is_some_and(|arg| arg == "--") { &args[1..] } else { args }
}

// Part of the census/test validation façade in `flint::validate`, which is
// `cfg(test)`. Execution never calls this: dispatch runs the same guards
// inline. Gated to match its only caller rather than silenced with an allow,
// so it still fails the build if it genuinely stops being used.
#[cfg(test)]
pub fn validate_printf_argv(args: &[String]) -> Result<ValidatedPrintf, FlintError> {
    let args = printf_format_args(args);
    let mut verbs = Vec::new();
    let mut unsupported = Vec::new();
    let Some(format) = args.first() else {
        return Ok(ValidatedPrintf { verbs, unsupported });
    };
    let mut chars = format.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            chars.next();
            continue;
        }
        if ch != '%' {
            continue;
        }
        match chars.next() {
            Some('%') => {}
            Some(verb) => {
                verbs.push(verb);
                if !matches!(verb, 's' | 'd' | 'c') {
                    unsupported.push(verb);
                }
            }
            None => {}
        }
    }
    if let Some(verb) = unsupported.first() {
        return Err(FlintError::unsupported(format!("printf %{verb}"), 0));
    }
    Ok(ValidatedPrintf { verbs, unsupported })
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
            b'0'..=b'9' => u32::from(*byte - b'0'),
            b'a'..=b'f' => u32::from(*byte - b'a') + 10,
            b'A'..=b'F' => u32::from(*byte - b'A') + 10,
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

fn printf(args: &[String]) -> Result<CommandResult, FlintError> {
    let args = printf_format_args(args);
    let Some(format) = args.first() else { return Ok(CommandResult::success(Vec::new())); };
    let mut out = Vec::new();
    let mut stderr = Vec::new();
    let mut status = 0;
    let mut value_index = 1usize;
    loop {
        let mut consumed = false;
        let mut chars = format.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '%' {
                match chars.next() {
                    Some('%') => out.push(b'%'),
                    Some('s') => { out.extend(args.get(value_index).map(String::as_bytes).unwrap_or_default()); value_index += 1; consumed = true; }
                    Some('d') => {
                        if let Some(value) = args.get(value_index) {
                            let (number, error) = printf_integer(value);
                            out.extend(number.to_string().as_bytes());
                            if let Some(error) = error {
                                status = 1;
                                stderr.extend(format!("printf: {value}: {error}\n").as_bytes());
                            }
                        } else {
                            out.push(b'0');
                        }
                        value_index += 1;
                        consumed = true;
                    }
                    Some('c') => {
                        out.push(args.get(value_index).and_then(|value| value.as_bytes().first().copied()).unwrap_or(0));
                        value_index += 1;
                        consumed = true;
                    }
                    Some(other) => return Err(FlintError::unsupported(format!("printf %{other}"), 0)),
                    None => out.push(b'%'),
                }
            } else if ch == '\\' {
                match chars.next() {
                    Some('a') => out.push(0x07),
                    Some('b') => out.push(0x08),
                    Some('e' | 'E') => out.push(0x1b),
                    Some('f') => out.push(0x0c),
                    Some('n') => out.push(b'\n'),
                    Some('r') => out.push(b'\r'),
                    Some('t') => out.push(b'\t'),
                    Some('v') => out.push(0x0b),
                    Some('\\') => out.push(b'\\'),
                    Some('0') => {
                        let mut byte = 0u8;
                        for _ in 0..2 {
                            let Some(next @ '0'..='7') = chars.peek().copied() else { break };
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
                out.extend(ch.to_string().as_bytes());
            }
        }
        if !consumed || value_index >= args.len() { break; }
    }
    Ok(CommandResult { status, native_status: None, stdout: out, stderr, network: None })
}

#[cfg(test)]
mod printf_contract_tests {
    use super::printf;

    #[test]
    fn decimal_conversion_uses_shell_integer_syntax() {
        let result = printf(&["%d".into(), "010".into()]).unwrap();
        assert_eq!(result.status, 0);
        assert_eq!(result.stdout, b"8");
    }

    #[test]
    fn character_conversion_is_supported() {
        let result = printf(&["%c|%c".into(), "Ω".into(), "".into()]).unwrap();
        assert_eq!(result.stdout, b"\xce|\0");
    }

    #[test]
    fn invalid_decimal_keeps_its_numeric_prefix() {
        let result = printf(&["%d".into(), "12abc".into()]).unwrap();
        assert_eq!(result.status, 1);
        assert_eq!(result.stdout, b"12");
        assert_eq!(result.stderr, b"printf: 12abc: invalid number\n");
    }

    #[test]
    fn invalid_octal_keeps_the_parsed_prefix_and_diagnostic() {
        let result = printf(&["%d".into(), "09".into()]).unwrap();
        assert_eq!(result.status, 1);
        assert_eq!(result.stdout, b"0");
        assert_eq!(result.stderr, b"printf: 09: invalid octal number\n");
    }

    #[test]
    fn octal_escape_after_zero_is_supported() {
        assert_eq!(printf(&[r"x\012y".into()]).unwrap().stdout, b"x\ny");
    }

    #[test]
    fn unknown_escape_keeps_its_backslash() {
        assert_eq!(printf(&[r"\q".into()]).unwrap().stdout, b"\\q");
    }

    #[test]
    fn character_conversion_is_included_in_validation() {
        let validated = super::validate_printf_argv(&["%c".into()]).unwrap();
        assert!(validated.unsupported.is_empty());
    }
}

/// FLINT-CD-002. `cd nope` used to abort the whole run.
///
/// The boundary was one character: `context.io.metadata(&path)?`. `metadata`
/// answers two different questions through one channel — "you may not look at
/// this" (IoDenied, a protected-boundary refusal) and "there is nothing here"
/// (an ordinary OS error) — and `?` propagated both. The `is_dir()` test below
/// it only ever saw targets that existed, so a MISSING target never reached a
/// command result at all: it escaped as a fatal Flint error, killing the
/// enclosing script.
///
/// In the reference, `cd` failing is a COMMAND failing. It writes a diagnostic,
/// returns non-zero, leaves the cwd alone, and the shell carries on — so
/// `cd nope || fallback` recovers and `cd nope; echo after` still prints.
///
/// The distinction that stays: an authorization denial is NOT an ordinary
/// failure. `IoDenied` from the read broker still aborts, and the Cwd effect
/// check below still aborts, because "you may not enter this directory" is a
/// confinement decision and must never be downgraded into a recoverable
/// operand error a script can branch around.
// The same operand selection is used by the effect declaration and dispatch.
pub(super) fn cd_target<'a>(
    args: &'a [String],
    home: Option<&'a str>,
    oldpwd: Option<&'a str>,
) -> Result<(&'a str, bool), (&'static str, i32)> {
    match args {
        [] => home.map(|value| (value, false)).ok_or(("cd: HOME not set\n", 1)),
        [arg] if arg == "-" => oldpwd.map(|value| (value, true)).ok_or(("cd: OLDPWD not set\n", 1)),
        [arg] if arg.is_empty() => Err(("cd: null directory\n", 1)),
        [arg] => Ok((arg.as_str(), false)),
        _ => Err(("cd: too many arguments\n", 2)),
    }
}

pub(super) struct CdPathPlan {
    pub path: PathBuf,
    logical: PathBuf,
    discarded: Vec<PathBuf>,
}

// Shell-visible logical navigation is distinct from the verified physical cwd.
// The same pure plan is used for effect declaration and the actual transition.
pub(super) fn cd_path_plan(cwd: &Path, logical_cwd: &Path, value: &str) -> CdPathPlan {
    use std::path::Component;
    let value = if value.is_empty() { "." } else { value };
    let raw = resolve_path(cwd, value);
    let logical_raw = resolve_path(logical_cwd, value);
    let operand = resolve_path(Path::new(""), value);
    let relative = !operand.has_root() && !matches!(operand.components().next(), Some(Component::Prefix(_)));
    if super::io::path_is_unsafe(&operand) || super::io::path_is_unsafe(&raw) || super::io::path_is_unsafe(&logical_raw) {
        // Retain the unsafe spelling so the existing broker denies it rather
        // than accepting a path with the offending component normalized away.
        return CdPathPlan { path: operand, logical: logical_raw, discarded: Vec::new() };
    }
    let map_physical = |path: &Path| {
        if relative {
            if let Ok(suffix) = path.strip_prefix(logical_cwd) { return cwd.join(suffix); }
        }
        path.to_path_buf()
    };
    // Joining a verbatim Windows cwd can itself normalize dot components.
    // Walk the original operand before joining, not the already joined path.
    let mut logical = if relative { logical_cwd.to_path_buf() } else { PathBuf::new() };
    let mut discarded = Vec::new();
    let mut parent = false;
    if !relative && operand.has_root() && !operand.is_absolute() {
        if let Some(Component::Prefix(prefix)) = logical_cwd.components().next() {
            logical.push(prefix.as_os_str());
        }
    }
    for component in operand.components() {
        match component {
            Component::ParentDir => {
                parent = true;
                if matches!(logical.components().next_back(), Some(Component::Normal(_))) {
                    // The starting cwd and its logical ancestry are already
                    // known shell state. Newly traversed components must be
                    // checked even if '..' removes them from the final path.
                    if !relative || !logical_cwd.starts_with(&logical) {
                        discarded.push(map_physical(&logical));
                    }
                    logical.pop();
                }
            }
            Component::CurDir => {}
            _ => logical.push(component.as_os_str()),
        }
    }
    let path = if parent { map_physical(&logical) } else { raw };
    CdPathPlan { path, logical, discarded }
}

fn change_dir(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let (value, print_destination) = match cd_target(
        args, context.env.get("HOME").map(String::as_str),
        context.env.get("OLDPWD").map(String::as_str),
    ) {
        Ok(selection) => selection,
        Err((diagnostic, status)) => {
            let mut result = if diagnostic == "cd: null directory\n" {
                operand_failure("cd", "", &OperandFailure::NullDirectory)
            } else { CommandResult::failure(diagnostic) };
            result.status = status;
            return Ok(result);
        }
    };
    let value = value.to_owned();
    // The operand is reported AS WRITTEN, matching the reference: `cd nope`
    // says `nope`, not the absolute path it resolved to.
    let failed = |failure| Ok(operand_failure("cd", &value, &failure));

    // Empty HOME/OLDPWD are distinct from an explicit empty operand.
    // The former resolve to the current directory; cd_target rejects the latter.
    let logical_cwd = context.logical_cwd.as_deref().map(PathBuf::as_path).unwrap_or(context.cwd.as_path());
    let plan = cd_path_plan(context.cwd, logical_cwd, &value);
    let path = plan.path;
    if let Err(error) = context.io.validate_cd_discarded(&path, &plan.discarded) {
        if error.code == FlintErrorCode::IoDenied { return Err(error); }
        return failed(OperandFailure::from_open_error(error)?);
    }

    match context.io.metadata_for_stat(&path) {
        // Authorization. Decided before the filesystem was consulted, carries
        // no `io_failure`, and stays fatal.
        Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
        // FLINT-CD-003. The reason is read from the TYPE the IO layer carried
        // across, never from the message: the host's wording is not the
        // reference's, and matching on English would be a bug waiting for a
        // locale.
        Err(error) => return failed(OperandFailure::from_open_error(error)?),
        Ok(metadata) if !metadata.is_dir() => return failed(OperandFailure::NotADirectory),
        Ok(_) => {}
    }

    // The read of the target was always brokered; the *directory change* was
    // not, and it is the effect that matters — every later relative path in the
    // script resolves against it. A denial here is the confinement boundary and
    // stays fatal.
    context.io.enter_directory(&path)?;

    // TRANSACTIONAL: nothing above this line has touched `cwd` or `PWD`, and
    // the last operation that can fail is resolved BEFORE either is written. A
    // half-applied `cd` would silently relocate every later relative path in
    // the script, which is worse than either outcome it sits between.
    let canonical = match context.io.canonicalize(&path) {
        Ok(canonical) => canonical,
        Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
        // Same classifier as the stat. On Windows this is the arm the
        // permission case actually reaches.
        Err(error) => return failed(OperandFailure::from_open_error(error)?),
    };
    // The final physical identity must carry Cwd authority as well as Read.
    context.io.enter_directory(&canonical)?;
    // Publish shell state only after the authorized transition succeeds.
    // Bash copies the previous PWD variable, not a newly resolved path.
    let previous_pwd = context.env.get("PWD").cloned();
    if let Some(previous_pwd) = previous_pwd {
        context.env.insert("OLDPWD".to_string(), previous_pwd);
    } else {
        context.env.remove("OLDPWD");
    }
    let logical = if context.host.normalize_path(&plan.logical.to_string_lossy())
        == context.host.normalize_path(&canonical.to_string_lossy()) { canonical.clone() }
        else { plan.logical };
    *context.cwd = canonical;
    if let Some(logical_cwd) = context.logical_cwd.as_deref_mut() {
        *logical_cwd = logical.clone();
    }
    context.env.insert("PWD".to_string(), logical.to_string_lossy().to_string());
    let stdout = if print_destination { format!("{value}\n").into_bytes() } else { Vec::new() };
    Ok(CommandResult::success(stdout))
}

fn export(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    for arg in args {
        let key = arg.split_once('=').map_or(arg.as_str(), |(key, _)| key);
        context.io.mutate_env(key)?;
        if let Some((_, value)) = arg.split_once('=') {
            context.env.insert(key.to_string(), value.to_string());
        }
    }
    Ok(CommandResult::success(Vec::new()))
}

fn unset(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    for arg in args {
        context.io.mutate_env(arg)?;
        context.env.remove(arg);
    }
    Ok(CommandResult::success(Vec::new()))
}

/// FLINT-MISSING-001. A file that is not there is an ordinary runtime failure,
/// not a script-aborting error.
///
/// `read_one_input` used to propagate the broker's I/O error straight out of
/// the builtin, so `cat nope.txt` aborted the whole run instead of printing a
/// diagnostic and returning 1. Every recovery idiom an agent writes —
/// `cat f || fallback`, `head -1 f 2>/dev/null`, `[ -f x ] || …` after a failed
/// read — was broken by it, and each tool's exact wording and exit status were
/// wrong too.
///
/// Found by the differential, not by reading: no output-only comparison would
/// have caught it either, because the run never reached the comparison.
///
/// A broker *denial* still aborts. That distinction is the whole point: "you
/// may not read this" and "this is not here" are different answers and must not
/// share a path.
/// FLINT-DIRREAD-001. The FLINT-MISSING-001 repair was too narrow.
///
/// It classified by "can the broker stat this", which answers the wrong
/// question. A directory stats perfectly well and then fails at `read`, so the
/// error escaped through the `?` below and aborted the run — the very failure
/// mode the missing-file repair existed to remove, reached by a different door:
///
/// ```text
///   cat nope   metadata Err  -> Missing      -> diagnostic, exit 1   (fixed)
///   cat dir    metadata Ok   -> read Err     -> FlintError, run dies (was not)
/// ```
///
/// The question is not "is it there" but "is this a readable regular file", and
/// there are three ordinary ways for the answer to be no.
/// `pub(super)` for C33: `archive::hash_sum` reports checksum operand failures
/// through the same `operand_failure` shapes rather than inventing its own, so
/// `md5sum missing.txt` says exactly what `cat missing.txt` says.
pub(super) enum OperandFailure {
    Missing,
    IsDirectory,
    AlreadyExists,
    /// The target exists and is not a directory. The mirror image of
    /// `IsDirectory`, and not interchangeable with it: reading tools fail
    /// because a directory is not a file, `cd` fails because a file is not a
    /// directory, and the two diagnostics differ.
    NotADirectory,
    /// The target is there and the OS refuses it. FLINT-CD-003: this used to
    /// collapse into `Missing`, so `cd` said a directory that plainly exists
    /// does not. Distinct from a broker denial, which is not an
    /// `OperandFailure` at all.
    PermissionDenied,
    /// `cd ''`. The reference rejects an empty operand outright rather than
    /// treating it as the current directory, and says so in its own words.
    NullDirectory,
    /// Any other non-denial read failure. Carries the reason so the tool can
    /// print it the way the reference does.
    Unreadable(String),
    /// An open/lookup failed for a reason not otherwise classified.
    OpenFailed(String),
}

impl OperandFailure {
    /// Only typed OS failures are recoverable operands. Broker denials,
    /// cancellation, resource limits and untyped execution failures retain
    /// their original error identity and cannot be converted into misses.
    pub(super) fn from_open_error(error: FlintError) -> Result<Self, FlintError> {
        if error.code != FlintErrorCode::ExecutionFailed { return Err(error); }
        Ok(match error.io_failure {
            Some(IoFailure::NotFound) => Self::Missing,
            Some(IoFailure::NotADirectory) => Self::NotADirectory,
            Some(IoFailure::IsDirectory) => Self::IsDirectory,
            Some(IoFailure::AlreadyExists) => Self::AlreadyExists,
            Some(IoFailure::SameFile) => Self::OpenFailed("same file".into()),
            Some(IoFailure::DirectoryNotEmpty) => Self::OpenFailed("Directory not empty".into()),
            Some(IoFailure::InvalidInput) => Self::OpenFailed("Invalid argument".into()),
            Some(IoFailure::PermissionDenied) => Self::PermissionDenied,
            Some(IoFailure::Other) => Self::OpenFailed(os_reason(&error)),
            None => return Err(error),
        })
    }
    pub(super) fn reason(&self) -> String {
        match self {
            Self::Missing => "No such file or directory".into(),
            Self::IsDirectory => "Is a directory".into(),
            Self::AlreadyExists => "File exists".into(),
            Self::NotADirectory => "Not a directory".into(),
            Self::PermissionDenied => "Permission denied".into(),
            Self::NullDirectory => "null directory".into(),
            Self::OpenFailed(reason) | Self::Unreadable(reason) => reason.clone(),
        }
    }
}

pub(super) enum InputRead {
    Bytes(Vec<u8>),
    Failed { name: String, failure: OperandFailure },
}

/// Per-tool diagnostics, taken from the reference rather than invented.
///
/// Shared classification decides *that* an operand failed; this decides how
/// each tool says so, and they agree about almost nothing. Every message is
/// worded differently, the exit codes are 0, 1, 2 and 4, and `uniq` declines to
/// say why at all:
///
/// ```text
///   cat  d   cat: d: Is a directory                                exit 1
///   head d   head: error reading 'd': Is a directory               exit 1
///   sort d   sort: read failed: d: Is a directory                  exit 2
///   uniq d   uniq: error reading 'd'                               exit 1
///   sed  d   sed: read error on d: Is a directory                  exit 4
///   awk  d   awk: warning: … `d' is a directory: skipped           exit 0
/// ```
///
/// `awk` is not a mistake: a directory operand is a *warning* there, the
/// operand is skipped, and the exit status is success.
pub(super) fn operand_failure(command: &str, name: &str, failure: &OperandFailure) -> CommandResult {
    let reason = failure.reason();
    let (message, status) = match (command, failure) {
        ("awk", OperandFailure::IsDirectory) => (
            format!("awk: warning: command line argument `{name}' is a directory: skipped\n"),
            0,
        ),
        ("uniq", OperandFailure::IsDirectory | OperandFailure::Unreadable(_)) => {
            (format!("uniq: error reading '{name}'\n"), 1)
        }
        ("head" | "tail", OperandFailure::Missing | OperandFailure::NotADirectory |
            OperandFailure::PermissionDenied | OperandFailure::OpenFailed(_)) => (
            format!("{command}: cannot open '{name}' for reading: {reason}\n"),
            1,
        ),
        ("head" | "tail", _) => (format!("{command}: error reading '{name}': {reason}\n"), 1),
        ("sed", OperandFailure::Missing | OperandFailure::NotADirectory |
            OperandFailure::PermissionDenied | OperandFailure::OpenFailed(_)) => (format!("sed: can't read {name}: {reason}\n"), 2),
        ("sed", _) => (format!("sed: read error on {name}: {reason}\n"), 4),
        ("sort", OperandFailure::PermissionDenied) => (format!("sort: open failed: {name}: {reason}\n"), 2),
        ("sort", OperandFailure::Missing | OperandFailure::NotADirectory | OperandFailure::OpenFailed(_)) => {
            (format!("sort: cannot read: {name}: {reason}\n"), 2)
        }
        ("sort", _) => (format!("sort: read failed: {name}: {reason}\n"), 2),
        ("awk", _) => (
            format!("awk: fatal: cannot open file `{name}' for reading: {reason}\n"),
            2,
        ),
        ("ls", _) => (format!("ls: cannot access '{name}': {reason}\n"), 2),
        // `cd: null directory` names no operand — there is not one to name.
        (_, OperandFailure::NullDirectory) => (format!("{command}: {reason}\n"), 1),
        _ => (format!("{command}: {name}: {reason}\n"), 1),
    };
    CommandResult {
        status,
        native_status: None,
        stdout: Vec::new(),
        stderr: message.into_bytes(),
        network: None,
    }
}

/// The operating system's own reason, recovered from the broker's message.
///
/// Flint wraps I/O errors as "Flint could not read PATH: REASON (os error N)".
/// The reference prints only the reason, so that is what is extracted rather
/// than inventing wording or leaking a Flint-shaped message into tool output.
fn os_reason(error: &FlintError) -> String {
    let text = error
        .message
        .rsplit_once(": ")
        .map(|(_, tail)| tail)
        .unwrap_or(&error.message);
    text.split(" (os error")
        .next()
        .unwrap_or(text)
        .trim()
        .to_string()
}

/// `pub(super)` for C33: `archive::hash_sum` reads checksum operands through the
/// same classifier `cat` uses, so "is this a readable regular file" is answered
/// identically by every reader instead of per-builtin.
pub(super) fn read_one_input(
    path: Option<&str>,
    stdin: &[u8],
    context: &BuiltinContext<'_>,
) -> Result<InputRead, FlintError> {
    match path {
        Some("-") | Some("/dev/stdin") | None => Ok(InputRead::Bytes(stdin.to_vec())),
        Some("/dev/null") => Ok(InputRead::Bytes(Vec::new())),
        Some(path) => {
            let resolved = resolve_path(context.cwd, path);
            let failed = |failure| {
                Ok(InputRead::Failed { name: path.to_string(), failure })
            };
            let mut file = match context.io.open_read(&resolved) {
                Ok(file) => file,
                Err(error) => return failed(OperandFailure::from_open_error(error)?),
            };
            if file.metadata().is_dir() { return failed(OperandFailure::IsDirectory); }
            let mut bytes = Vec::new();
            match file.read_to_end(&mut bytes) {
                Ok(_) => Ok(InputRead::Bytes(bytes)),
                Err(error) => {
                    let failure = OperandFailure::from_open_error(super::io::io_error("read", &resolved, error))?;
                    failed(OperandFailure::Unreadable(failure.reason()))
                }
            }
        }
    }
}

/// Every operand read, with the ones that failed recorded rather than fatal.
struct MultiRead {
    bytes: Vec<u8>,
    failures: Vec<(String, OperandFailure)>,
}

/// Read every operand, continuing past ordinary failures.
///
/// This used to return at the first failure, which threw away the operands
/// after it AND the ones already read:
///
/// ```text
///   cat a d b     reference:  x, "cat: d: Is a directory", y     exit 1
///                 flint was:  "cat: d: Is a directory"           exit 1
/// ```
///
/// The `x` was already in hand and was discarded on the way out. Continuation
/// is the tool's contract, not the reader's, so this returns everything it
/// managed to read alongside every failure and lets the caller decide.
///
/// **A broker denial still aborts.** `read_one_input` propagates `IoDenied`
/// through the `?` below, so an authorization refusal never becomes a
/// recoverable operand error just because ordinary read errors are recoverable.
/// The single-file-operand limit `wc`, `head`, `tail` and `uniq` enforce.
///
/// Mirrors the checks in their dispatch arms exactly, so the non-executing
/// validator reaches the same verdict dispatch does. `cat`, `ls` and `grep`
/// take any number of operands and are deliberately absent.
/// `wc` is deliberately absent: it routes through `ValidatedInvocation::Wc`
/// and now serves multiple operands. Leaving a stale arm here would be a second
/// copy of a rule the authoritative validator already owns -- which is exactly
/// how `ls` came to be served by dispatch while the validator still refused it.
// Part of the census/test validation façade in `flint::validate`, which is
// `cfg(test)`. Execution never calls this: dispatch runs the same guards
// inline. Gated to match its only caller rather than silenced with an allow,
// so it still fails the build if it genuinely stops being used.
#[cfg(test)]
pub fn reject_extra_operands(name: &str, args: &[String]) -> Result<(), FlintError> {
    let (value_flags, message) = match name {
        "head" | "tail" => (
            &["-n", "--lines", "-c", "--bytes"][..],
            "head/tail with multiple files",
        ),
        "uniq" => (&[][..], "uniq with output files"),
        _ => return Ok(()),
    };
    if operands(args, value_flags).len() > 1 {
        return Err(FlintError::unsupported(message, 0));
    }
    Ok(())
}

fn read_inputs(
    args: &[String],
    stdin: &[u8],
    context: &BuiltinContext<'_>,
) -> Result<MultiRead, FlintError> {
    let values = operands(args, &[]);
    if values.is_empty() {
        return Ok(MultiRead { bytes: stdin.to_vec(), failures: Vec::new() });
    }
    let mut bytes = Vec::new();
    let mut failures = Vec::new();
    let mut remaining_stdin = stdin;
    for value in values {
        let input = if matches!(value, "-" | "/dev/stdin") {
            std::mem::take(&mut remaining_stdin)
        } else { stdin };
        match read_one_input(Some(value), input, context)? {
            InputRead::Bytes(read) => bytes.extend(read),
            InputRead::Failed { name, failure } => failures.push((name, failure)),
        }
    }
    Ok(MultiRead { bytes, failures })
}

/// The interpretation `ls` will execute.
///
/// Lifted out of the builtin for the same reason `sed` and `grep` were: the
/// validator, the effect declaration and dispatch must agree about what was
/// asked for, and three readings of the same argv is how they stop agreeing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLs {
    /// `-l`. The long listing.
    pub long: bool,
    /// `-a`. Include entries beginning with a dot, and `.`/`..`.
    pub all: bool,
    /// `-A`. Include dotfiles but NOT `.` and `..`.
    pub almost_all: bool,
    /// `-d`. List a directory itself rather than its contents.
    pub dir_self: bool,
    /// `-t`. Sort by modification time, newest first.
    pub time_sort: bool,
    /// `-1`. One entry per line; already the layout, so it only suppresses
    /// nothing and is accepted for compatibility.
    pub one_per_line: bool,
    /// `--time-style=FORMAT`. `full-iso` or a `+strftime` form.
    pub time_style: Option<String>,
    pub operands: Vec<String>,
}

/// FLINT-LS-002. `ls` accepted `-a`/`-A` and refused everything else, so every
/// long-format invocation -- 306 weighted, the largest single capability left
/// in the corpus -- was declined.
pub fn validate_ls_argv(args: &[String]) -> Result<ValidatedLs, FlintError> {
    reject_unknown_flags(
        "ls",
        &ls_without_time_style(args),
        &[
            "-a", "--all", "-A", "--almost-all", "-l", "--long", "-d", "--directory",
            "-t", "-1",
        ],
    )?;
    let short = |ch: char| {
        args.iter().any(|arg| {
            arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.len() > 1
                && arg[1..].contains(ch)
        })
    };
    let long_flag = |name: &str| args.iter().any(|arg| arg == name);
    let time_style = args.iter().find_map(|arg| {
        arg.strip_prefix("--time-style=").map(str::to_string)
    });
    if let Some(style) = &time_style {
        // `full-iso` and `+FORMAT` are the observed spellings. The other GNU
        // keywords (`locale`, `long-iso`, `iso`) have zero observed demand and
        // are refused rather than guessed at.
        if style != "full-iso" && !style.starts_with('+') {
            return Err(FlintError::unsupported(
                format!("ls --time-style={style}; supported: full-iso or +FORMAT"),
                0,
            ));
        }
    }
    Ok(ValidatedLs {
        long: short('l') || long_flag("--long"),
        all: short('a') || long_flag("--all"),
        almost_all: short('A') || long_flag("--almost-all"),
        dir_self: short('d') || long_flag("--directory"),
        time_sort: short('t'),
        one_per_line: short('1'),
        time_style,
        operands: operands(args, &[]).into_iter().map(str::to_string).collect(),
    })
}

/// `--time-style=...` carries its value in the word, so the flag guard would
/// read the whole thing as an unknown option.
fn ls_without_time_style(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|arg| !arg.starts_with("--time-style="))
        .cloned()
        .collect()
}

fn list(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let plan = validate_ls_argv(args)?;
    let targets: Vec<String> = if plan.operands.is_empty() {
        vec![".".to_string()]
    } else {
        plan.operands.clone()
    };

    // GNU splits the operands: non-directories are listed first as one group,
    // then each directory in its own section with a `name:` header. With one
    // directory operand and nothing else there is no header at all, which is
    // why the common case looks like a plain listing.
    let mut files: Vec<LsEntry> = Vec::new();
    let mut directories: Vec<LsEntry> = Vec::new();
    let mut stderr = Vec::new();
    let mut failed = false;
    let mut minor_failed = false;
    for target in &targets {
        let path = resolve_path(context.cwd, target);
        let facts = match LsFacts::read(context.io, &path) {
            Ok(facts) => facts,
            Err(error) => {
                let failure = OperandFailure::from_open_error(error)?;
                let reported = operand_failure("ls", target, &failure);
                stderr.push(String::from_utf8_lossy(&reported.stderr).trim_end().to_string());
                failed = true;
                continue;
            }
        };
        if facts.is_dir && !plan.dir_self {
            directories.push(LsEntry { display: target.clone(), path, facts: Some(facts) });
        } else {
            files.push(LsEntry { display: target.clone(), path, facts: Some(facts) });
        }
    }

    let mut sections: Vec<(Option<String>, Vec<LsEntry>)> = Vec::new();
    if !files.is_empty() {
        ls_sort(&mut files, &plan);
        sections.push((None, std::mem::take(&mut files)));
    }
    ls_sort(&mut directories, &plan);
    let labelled = targets.len() > 1;
    for operand in &directories {
        let directory = &operand.display;
        let path = &operand.path;
        let mut entries = Vec::new();
        let names = match ls_names(context, &path, &plan) {
            Ok(names) => names,
            Err(error) => {
                let failure = OperandFailure::from_open_error(error)?;
                stderr.push(format!("ls: cannot open directory '{directory}': {}", failure.reason()));
                failed = true;
                continue;
            }
        };
        for (name, followable) in names {
            let child = if name == "." {
                path.clone()
            } else if name == ".." {
                path.join("..")
            } else {
                path.join(&name)
            };
            let facts = if (plan.long || plan.time_sort) && followable {
                match LsFacts::read(context.io, &child) {
                    Ok(facts) => Some(facts),
                    Err(error) => {
                        let failure = OperandFailure::from_open_error(error)?;
                        let display = format!("{}/{}", directory.trim_end_matches(['/', '\\']), name);
                        stderr.push(format!("ls: cannot access '{display}': {}", failure.reason()));
                        minor_failed = true;
                        continue;
                    }
                }
            } else {
                None
            };
            entries.push(LsEntry { display: name, path: child, facts });
        }
        ls_sort(&mut entries, &plan);
        sections.push((labelled.then(|| directory.clone()), entries));
    }

    let mut out = String::new();
    for (index, (label, entries)) in sections.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if let Some(label) = label {
            out.push_str(&format!("{label}:\n"));
        }
        if plan.long {
            out.push_str(&ls_long(entries, &plan)?);
        } else {
            for entry in entries {
                out.push_str(&entry.display);
                out.push('\n');
            }
        }
    }

    let mut result = CommandResult::success(out.into_bytes());
    if !stderr.is_empty() {
        result.stderr = format!("{}\n", stderr.join("\n")).into_bytes();
    }
    if failed {
        // GNU uses 2 for "could not access", which is a different answer from
        // "listed nothing".
        result.status = 2;
    } else if minor_failed {
        result.status = 1;
    }
    return Ok(result);
}

/// One entry, with the metadata already read through the broker.
struct LsEntry {
    display: String,
    path: std::path::PathBuf,
    /// `None` when the listing does not need it. A plain `ls` prints names, and
    /// stat'ing every entry to do that would widen Flint's read authority for a
    /// capability that has never needed it.
    facts: Option<LsFacts>,
}

/// Everything a long listing can truthfully say about an entry.
///
/// A snapshot rather than a borrowed host handle. What is absent from this
/// struct is as deliberate as what is present: there is no owner, no group and
/// no link count, because the host does not expose them through Flint's I/O
/// boundary -- see `DECLARED_DIVERGENCES`. The type is the contract.
struct LsFacts {
    is_dir: bool,
    is_symlink: bool,
    readonly: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

impl LsFacts {
    fn read(io: &super::io::FlintIo<'_>, path: &std::path::Path) -> Result<Self, FlintError> {
        let metadata = io.metadata_for_stat(path)?;
        Ok(Self {
            is_dir: metadata.is_dir(),
            is_symlink: metadata.is_symlink(),
            readonly: metadata.readonly(),
            // The size column is CONTENT BYTES, and a directory has none.
            // Windows does report a number for one, but it is an allocation
            // artifact: `%TEMP%` came back as 33,898,496, which is neither the
            // bytes it holds nor anything an agent reading a listing wants,
            // and it dragged the column alignment out with it.
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: metadata.modified().ok(),
        })
    }
}

/// The names inside one directory, filtered by `-a` / `-A`, each paired with
/// whether a long listing may stat it.
///
/// A link the broker will not follow is still a name in this directory and is
/// still listed; what it cannot have is facts, because reading them means
/// resolving the link. `ls -l` prints the row with `?` columns rather than
/// dropping the entry, which is the difference between "there is nothing here"
/// and "I am not allowed to look".
fn ls_names(
    context: &mut BuiltinContext<'_>,
    path: &std::path::Path,
    plan: &ValidatedLs,
) -> Result<Vec<(String, bool)>, FlintError> {
    let mut names: Vec<(String, bool)> = context
        .io
        .read_dir(path)?
        .into_iter()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                entry.followable(),
            )
        })
        .filter(|(name, _)| plan.all || plan.almost_all || !name.starts_with('.'))
        .collect();
    if plan.all {
        // `-a` includes the two directory links; `-A` is exactly the flag that
        // does not.
        names.push((".".to_string(), true));
        names.push(("..".to_string(), true));
    }
    Ok(names)
}

/// FLINT-LS-001. Byte order, which is the C locale's collation, unless `-t`
/// asked for modification time instead.
///
/// Was `sort_by_key(to_ascii_lowercase)` -- a case-insensitive order with no
/// reference behind it, so `B.txt a.txt` listed as `a.txt B.txt` and reported
/// success. Declared contract: GNU coreutils in the C locale. Byte order,
/// chosen because it is deterministic and locale-independent -- Flint runs the
/// same on a machine whose LC_COLLATE nobody set.
///
/// Byte order, the C locale's collation, unless `-t` asked for
/// modification time instead. `-t` is newest first and falls back to byte
/// order for equal times, so the answer is deterministic either way.
fn ls_sort(entries: &mut [LsEntry], plan: &ValidatedLs) {
    entries.sort_by(|left, right| left.display.cmp(&right.display));
    if plan.time_sort {
        entries.sort_by(|left, right| {
            let time = |entry: &LsEntry| entry.facts.as_ref()?.modified;
            time(right).cmp(&time(left)).then_with(|| left.display.cmp(&right.display))
        });
    }
}

/// The long listing.
///
/// THE CROSS-PLATFORM CONTRACT, and the reason this does not match GNU byte for
/// byte on Windows. Three of the seven fields name POSIX concepts the host does
/// not expose through Flint's I/O boundary:
///
///   LINK COUNT   `Metadata::number_of_links` is unstable
///                (`windows_by_handle`), so the count is not obtainable.
///   OWNER        no owner is exposed. `%USERNAME%` is the account RUNNING the
///                shell, which is a different fact from who owns an arbitrary
///                file, so it is not a substitute.
///   GROUP        Windows has no equivalent. The reference prints a numeric id
///                its own `id -gn` cannot resolve -- "cannot find name for
///                group ID 197121" -- which is a compatibility artifact rather
///                than information.
///
/// Each is rendered `?`: an explicit unknown, never a plausible-looking
/// invention. The `total` line is OMITTED for the same reason -- it sums block
/// allocations, and directories report host-specific values that no size
/// arithmetic reproduces.
///
/// What IS determinable is determined truthfully: the entry type, whether the
/// entry is writable (the read-only attribute is a real Windows fact), whether
/// it is executable (by PATHEXT extension, which is what executable MEANS on
/// this host), its size, its modification time and its name. Those are the
/// fields the observed demand reads.
///
/// Registered as a deliberate divergence in `DECLARED_DIVERGENCES`.
fn ls_long(entries: &[LsEntry], plan: &ValidatedLs) -> Result<String, FlintError> {
    let width = entries
        .iter()
        .filter_map(|entry| entry.facts.as_ref())
        .map(|facts| facts.size.to_string().len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for entry in entries {
        // No facts means the broker would not follow this entry to read them --
        // a link out of the enumerated directory, or a dangling one. It is
        // still in this directory, so it still gets a row; every column that
        // would require resolving it says `?`, which `ls_mode` and `ls_time`
        // already answer on their own. Dropping the row instead would report a
        // directory Flint could not fully inspect as one that has less in it.
        let size = entry
            .facts
            .as_ref()
            .map(|facts| facts.size.to_string())
            .unwrap_or_else(|| "?".to_string());
        out.push_str(&format!(
            "{} ? ? ? {:>width$} {} {}\n",
            ls_mode(entry),
            size,
            ls_time(entry, plan)?,
            entry.display,
            width = width,
        ));
    }
    Ok(out)
}

/// `drwx??????` and friends.
///
/// The type character and the OWNER triad are real; the group and other triads
/// are `?` because Windows has neither concept, and mirroring the owner triad
/// into them -- which is what the reference does -- would be inventing an
/// answer to a question the host cannot be asked.
fn ls_mode(entry: &LsEntry) -> String {
    let Some(facts) = entry.facts.as_ref() else { return "??????????".to_string() };
    let kind = if facts.is_dir {
        'd'
    } else if facts.is_symlink {
        'l'
    } else {
        '-'
    };
    // Readable: the entry was successfully enumerated and stat'd through the
    // broker, which is the only read authority Flint has to report.
    let write = if facts.readonly { '-' } else { 'w' };
    // Executable MEANS "the host will run it", and on Windows that is decided
    // by extension (PATHEXT), not by a stored permission bit. A directory is
    // traversable.
    let execute = if facts.is_dir || ls_executable(&entry.path) { 'x' } else { '-' };
    format!("{kind}r{write}{execute}??????")
}

/// Whether the host would execute this file, by the rule the host actually
/// uses: its extension.
fn ls_executable(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| {
            matches!(value.to_ascii_lowercase().as_str(), "exe" | "com" | "bat" | "cmd")
        })
}

/// The modification time, in the reference's default layout or the one
/// `--time-style` asked for.
fn ls_time(entry: &LsEntry, plan: &ValidatedLs) -> Result<String, FlintError> {
    use chrono::{DateTime, Local};
    let Some(modified) = entry.facts.as_ref().and_then(|facts| facts.modified) else {
        return Ok("?".to_string());
    };
    let stamp: DateTime<Local> = DateTime::from(modified);
    Ok(match plan.time_style.as_deref() {
        Some("full-iso") => stamp.format("%Y-%m-%d %H:%M:%S%.9f %z").to_string(),
        Some(custom) => super::coreutils::render_date(&stamp, Some(custom.strip_prefix('+').unwrap_or(custom)))?,
        // GNU's default: recent entries carry a time, older ones carry a year
        // in the same column width.
        None => {
            let now: DateTime<Local> = Local::now();
            if stamp <= now && (now - stamp).num_seconds() < 15_778_476 {
                stamp.format("%b %e %H:%M").to_string()
            } else {
                stamp.format("%b %e  %Y").to_string()
            }
        }
    })
}


/// Only an explicitly tagged, non-partial IO failure is a shell operand
/// failure. Authorization, timeout, transaction and unknown failures never
/// enter this recovery channel.
fn mutation_failure(error: &FlintError) -> bool {
    error.code == FlintErrorCode::ExecutionFailed && error.mutation_operand.is_some()
        && error.partial_mutations.is_empty()
}
fn append_operand_error(result: &mut CommandResult, message: String) {
    result.status = 1;
    result.stderr.extend(message.into_bytes());
}
fn mkdir_operand_path(path: &Path) -> PathBuf {
    // mkdir accepts a terminal slash on an existing non-directory and
    // reports EEXIST. Do not strip an interior dot or any volume root.
    if path.file_name().is_some() {
        PathBuf::from(path.to_string_lossy().trim_end_matches(['/', '\\']))
    } else { path.to_path_buf() }
}
fn blocker_display(raw: &str, full: &Path, ancestor: &Path) -> String {
    let Some(suffix) = full.strip_prefix(ancestor).ok() else { return raw.to_owned() };
    let mut display = raw.trim_end_matches(['/', '\\']);
    for _ in suffix.components() {
        let Some(index) = display.rfind(['/', '\\']) else { return raw.to_owned() };
        display = display[..index].trim_end_matches(['/', '\\']);
    }
    if display.is_empty() { raw.to_owned() } else { display.to_owned() }
}
fn mkdir_paths(parents: bool, paths: Vec<&str>, context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let mut result=CommandResult::success(Vec::new());
    for value in paths {
        if value.is_empty() {
            append_operand_error(&mut result,"mkdir: cannot create directory '': No such file or directory\n".into());
            continue;
        }
        let path = mkdir_operand_path(&resolve_path(context.cwd, value));
        let outcome = if parents { context.io.create_dir_all(&path) } else { context.io.create_dir(&path) };
        if let Err(error)=outcome {
            if !mutation_failure(&error) {
                return Err(error.with_partial_output(Vec::new(),result.stderr));
            }
            let display=if parents {
                match &error.mutation_operand {
                    Some(MutationOperand::BlockingAncestor(ancestor))=>blocker_display(value,&path,ancestor),
                    _=>value.to_owned(),
                }
            } else { value.to_owned() };
            let failure=OperandFailure::from_open_error(error)?;
            append_operand_error(&mut result,format!("mkdir: cannot create directory '{display}': {}\n",failure.reason()));
        }
    }
    Ok(result)
}
fn mkdir(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let (parents, paths) = parse_mkdir_args(args)?;
    if paths.is_empty() {
        return Ok(CommandResult::failure("mkdir: missing operand\nTry 'mkdir --help' for more information.\n"));
    }
    mkdir_paths(parents,paths,context)
}
fn mkdir_dos_alias(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let parents = args.iter().any(|arg| arg == "-p" || arg == "--parents");
    mkdir_paths(parents,operands(args,&[]),context)
}
fn remove_paths(force:bool, recursive:bool, paths:Vec<&str>, context:&mut BuiltinContext<'_>) -> Result<CommandResult,FlintError> {
    let mut result=CommandResult::success(Vec::new());
    for value in paths {
        if value.is_empty() {
            if !force { append_operand_error(&mut result,"rm: cannot remove '': No such file or directory\n".into()); }
            continue;
        }
        let path = resolve_path(context.cwd,value);
        if let Err(error)=context.io.remove_command(&path,recursive) {
            if !mutation_failure(&error) {
                return Err(error.with_partial_output(Vec::new(),result.stderr));
            }
            if force && matches!(error.io_failure,Some(IoFailure::NotFound|IoFailure::NotADirectory)) { continue; }
            let failure=OperandFailure::from_open_error(error)?;
            append_operand_error(&mut result,format!("rm: cannot remove '{value}': {}\n",failure.reason()));
        }
    }
    Ok(result)
}
fn remove(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let (force,recursive,paths)=parse_rm_args(args)?;
    if paths.is_empty() && !force {
        return Ok(CommandResult::failure("rm: missing operand\nTry 'rm --help' for more information.\n"));
    }
    remove_paths(force,recursive,paths,context)
}
fn remove_dos_alias(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let recursive = args.iter().any(|arg| {
        arg == "--recursive" || arg.strip_prefix('-').is_some_and(|flags| flags.contains('r') || flags.contains('R'))
    });
    let force = args.iter().any(|arg| {
        arg == "--force" || arg.strip_prefix('-').is_some_and(|flags| flags.contains('f'))
    });
    remove_paths(force,recursive,operands(args,&[]),context)
}

pub(crate) fn parse_copy_args(name: &str, args: &[String]) -> Result<CpPlan, FlintError> {
    let mut recursive = false;
    let mut paths = Vec::new();
    for arg in args {
        if name == "cp" && arg == "-r" {
            recursive = true;
        } else if arg.starts_with('-') {
            return Err(FlintError::unsupported(
                format!("cp flag {arg} (supported: -r for cp)"),
                0,
            ));
        } else {
            paths.push(arg.clone());
        }
    }
    let lone_operand = if paths.len()==1 {paths.first().cloned()}else{None};
    let paths = if paths.len() >= 2 {
        let destination = paths.pop().unwrap();
        Some((paths, destination))
    } else {
        None
    };
    Ok(CpPlan { recursive, paths, lone_operand })
}

impl CpPlan {
    /// Resolve GNU's destination-directory rule through the broker, never
    /// through an unapproved host filesystem lookup. A missing destination is
    /// valid for one source only. Keep every write scoped to its actual leaf.
    pub(crate) fn targets(&self, cwd: &Path, io: &FlintIo<'_>) -> Result<Option<Vec<(PathBuf, PathBuf)>>, FlintError> {
        let Some((sources, destination)) = &self.paths else { return Ok(None) };
        if destination.is_empty() { return Ok(None); }
        let to = resolve_path(cwd, destination);
        let is_directory = io.copy_destination_is_directory(&to)?;
        if sources.len() > 1 && !is_directory {
            return Ok(None);
        }
        let mut targets = Vec::with_capacity(sources.len());
        for source in sources {
            let from = resolve_path(cwd, source);
            let target = if is_directory {
                let leaf = from.file_name().ok_or_else(|| FlintError::runtime(
                    FlintErrorCode::ExecutionFailed, "cp: source has no basename"))?;
                to.join(leaf)
            } else {
                to.clone()
            };
            targets.push((from, target));
        }
        Ok(Some(targets))
    }
}

fn mutation_destination_display(cwd:&Path,destination:&str,from:&Path,to:&Path)->String {
    if to==resolve_path(cwd,destination){destination.to_owned()}else{
        format!("{}/{}",destination.trim_end_matches(['/', '\\']),from.file_name().unwrap_or_default().to_string_lossy())
    }
}
fn copy(plan: &CpPlan, context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let Some((sources,destination))=&plan.paths else {
        let message=if let Some(name)=&plan.lone_operand {
            format!("cp: missing destination file operand after '{name}'\nTry 'cp --help' for more information.\n")
        } else {"cp: missing file operand\nTry 'cp --help' for more information.\n".to_string()};
        return Ok(CommandResult::failure(message));
    };
    if destination.is_empty() {
        return Ok(CommandResult::failure(if sources.len()>1 {"cp: target '' is not a directory\n".into()}
            else {"cp: cannot create regular file '': No such file or directory\n".to_string()}));
    }
    let targets=match plan.targets(context.cwd,context.io) {
        Ok(Some(targets))=>targets,
        Ok(None)=>return Ok(CommandResult::failure(format!("cp: target '{destination}' is not a directory\n"))),
        Err(error) if mutation_failure(&error)=> {
            let failure=OperandFailure::from_open_error(error)?;
            return Ok(CommandResult::failure(format!("cp: failed to access '{destination}': {}\n",failure.reason())));
        },
        Err(error)=>return Err(error),
    };
    let mut completed=Vec::new();
    let mut result=CommandResult::success(Vec::new());
    for ((from,to),name) in targets.into_iter().zip(sources) {
        if name.is_empty() {
            append_operand_error(&mut result,"cp: cannot stat '': No such file or directory\n".into());
            continue;
        }
        let copied=if plan.recursive {context.io.copy_recursive(&from,&to)}else{context.io.copy(&from,&to).map(|_|())};
        if let Err(mut error)=copied {
            if mutation_failure(&error) {
                let display=mutation_destination_display(context.cwd,destination,&from,&to);
                let role=error.mutation_operand.clone();
                let kind=error.io_failure;
                let failure=OperandFailure::from_open_error(error)?;
                let message=match (role,kind) {
                    (_,Some(IoFailure::SameFile))=>format!("cp: '{name}' and '{display}' are the same file\n"),
                    (Some(MutationOperand::Source),Some(IoFailure::IsDirectory))=>format!("cp: -r not specified; omitting directory '{name}'\n"),
                    (Some(MutationOperand::Source),_)=>format!("cp: cannot stat '{name}': {}\n",failure.reason()),
                    (Some(MutationOperand::DirectoryDestination),Some(IoFailure::AlreadyExists))=>format!("cp: cannot overwrite non-directory '{display}' with directory '{name}'\n"),
                    (Some(MutationOperand::DirectoryDestination),_)=>format!("cp: cannot create directory '{display}': {}\n",failure.reason()),
                    _=>format!("cp: cannot create regular file '{display}': {}\n",failure.reason()),
                };
                append_operand_error(&mut result,message);
                continue;
            }
            completed.append(&mut error.partial_mutations);
            return Err(error.with_partial_mutations(completed).with_partial_output(Vec::new(),result.stderr));
        }
        completed.push(to);
    }
    Ok(result)
}

pub(super) fn move_targets(values: &[&str], cwd: &Path, io: &FlintIo<'_>) -> Result<Option<Vec<(PathBuf, PathBuf)>>, FlintError> {
    if values.len()<2 {return Ok(None);}
    let (destination,sources)=values.split_last().unwrap();
    if destination.is_empty() { return Ok(None); }
    let to=resolve_path(cwd,destination);
    let directory=io.copy_destination_is_directory(&to)?;
    if sources.len()>1 && !directory {return Ok(None);}
    let mut result=Vec::with_capacity(sources.len());
    for source in sources {
        let from=resolve_path(cwd,source);
        let target=if directory {
            to.join(from.file_name().ok_or_else(||FlintError::runtime(FlintErrorCode::ExecutionFailed,"mv: source has no basename"))?)
        } else {to.clone()};
        result.push((from,target));
    }
    Ok(Some(result))
}

fn move_path(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    reject_unknown_flags("mv", args, &[])?;
    let values = operands(args, &[]);
    if values.is_empty() {return Ok(CommandResult::failure("mv: missing file operand\nTry 'mv --help' for more information.\n"));}
    if values.len()==1 {return Ok(CommandResult::failure(format!("mv: missing destination file operand after '{}'\nTry 'mv --help' for more information.\n",values[0])));}
    let destination=*values.last().unwrap();
    if destination.is_empty() {
        return Ok(CommandResult::failure(if values.len()>2 {"mv: target '' is not a directory\n".into()}
            else {format!("mv: cannot move '{}' to '': No such file or directory\n",values[0])}));
    }
    let targets=match move_targets(&values,context.cwd,context.io) {
        Ok(Some(targets))=>targets,
        Ok(None)=>return Ok(CommandResult::failure(format!("mv: target '{destination}' is not a directory\n"))),
        Err(error) if mutation_failure(&error)=>{
            let failure=OperandFailure::from_open_error(error)?;
            return Ok(CommandResult::failure(format!("mv: failed to access '{destination}': {}\n",failure.reason())));
        },
        Err(error)=>return Err(error),
    };
    let mut completed=Vec::new();
    let mut result=CommandResult::success(Vec::new());
    for ((from,to),name) in targets.into_iter().zip(&values[..values.len()-1]) {
        if name.is_empty() {
            append_operand_error(&mut result,"mv: cannot stat '': No such file or directory\n".into());
            continue;
        }
        let outcome=if *name==destination && from==to {
            match context.io.check_same_rename_operand(&from) {
                Ok(())=>{
                    append_operand_error(&mut result,format!("mv: '{name}' and '{name}' are the same file\n"));
                    continue;
                }
                Err(error)=>Err(error),
            }
        } else {context.io.rename(&from,&to)};
        if let Err(error)=outcome {
            if !mutation_failure(&error) {
                return Err(error.with_partial_mutations(completed).with_partial_output(Vec::new(),result.stderr));
            }
            let display=mutation_destination_display(context.cwd,destination,&from,&to);
            let role=error.mutation_operand.clone();
            let failure=OperandFailure::from_open_error(error)?;
            let message=match role {
                Some(MutationOperand::Source)=>format!("mv: cannot stat '{name}': {}\n",failure.reason()),
                Some(MutationOperand::DirectoryDestination)=>format!("mv: cannot overwrite non-directory '{display}' with directory '{name}'\n"),
                Some(MutationOperand::SelfTree)=>format!("mv: cannot move '{name}' to a subdirectory of itself, '{display}'\n"),
                _=>format!("mv: cannot move '{name}' to '{display}': {}\n",failure.reason()),
            };
            append_operand_error(&mut result,message);
            continue;
        }
        completed.push(to);
    }
    Ok(result)
}

fn touch(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    // `-t [[CC]YY]MMDDhhmm[.ss]` stamps the operands instead of leaving them
    // at the current time. Before this was implemented the stamp value was
    // treated as an ordinary operand, so `touch -t 202608040000 f` silently
    // CREATED A FILE NAMED 202608040000 and stamped nothing -- exactly the
    // false-native behaviour this programme refuses to ship.
    let (raw_stamp, paths) = parse_touch_args(args)?;
    if paths.is_empty() {
        return Ok(CommandResult::failure("touch: missing file operand\nTry 'touch --help' for more information.\n"));
    }
    let stamp = match raw_stamp.map(parse_touch_stamp).transpose() {
        Ok(stamp) => stamp.unwrap_or_else(std::time::SystemTime::now),
        Err(error) => return Ok(CommandResult::failure(&format!("{}\n", error.message))),
    };
    let mut result = CommandResult::success(Vec::new());
    for value in paths {
        let path = resolve_path(context.cwd, value);
        if let Err(error) = context.io.set_file_times(&path, stamp) {
            if !mutation_failure(&error) { return Err(error); }
            let failure = OperandFailure::from_open_error(error)?;
            append_operand_error(&mut result, format!("touch: cannot touch '{value}': {}\n", failure.reason()));
        }
    }
    Ok(result)
}

/// `touch -t`: `[[CC]YY]MMDDhhmm[.ss]`, interpreted in LOCAL time like the
/// reference. Two-digit years count from 1970 the POSIX way (68 -> 2068,
/// 70 -> 1970).
fn parse_touch_stamp(raw: &str) -> Result<std::time::SystemTime, FlintError> {
    use chrono::{Local, TimeZone};
    let (digits, seconds) = match raw.split_once('.') {
        Some((head, tail)) => (head, Some(tail)),
        None => (raw, None),
    };
    if !digits.chars().all(|ch| ch.is_ascii_digit())
        || !matches!(digits.len(), 8 | 10 | 12)
        || seconds.is_some_and(|s| s.len() != 2 || !s.chars().all(|ch| ch.is_ascii_digit()))
    {
        return Err(FlintError::runtime(
            crate::flint::error::FlintErrorCode::ExecutionFailed,
            format!("touch: invalid date format '{raw}'"),
        ));
    }
    let num = |from: usize, len: usize| digits[from..from + len].parse::<u32>().unwrap();
    let (year, rest) = match digits.len() {
        8 => (chrono::Local::now().year(), 0usize),
        10 => {
            let yy = num(0, 2) as i32;
            (if yy < 70 { 2000 + yy } else { 1900 + yy }, 2)
        }
        _ => (num(0, 4) as i32, 4),
    };
    let month = num(rest, 2);
    let day = num(rest + 2, 2);
    let hour = num(rest + 4, 2);
    let minute = num(rest + 6, 2);
    let second = seconds.map(|s| s.parse::<u32>().unwrap()).unwrap_or(0);
    use chrono::Datelike;
    let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|date| date.and_hms_opt(hour, minute, second))
        .ok_or_else(|| {
            FlintError::runtime(
                crate::flint::error::FlintErrorCode::ExecutionFailed,
                format!("touch: invalid date format '{raw}'"),
            )
        })?;
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
            Ok(std::time::SystemTime::from(dt.with_timezone(&chrono::Utc)))
        }
        chrono::LocalResult::None => Err(FlintError::runtime(
            crate::flint::error::FlintErrorCode::ExecutionFailed,
            format!("touch: invalid date format '{raw}'"),
        )),
    }
}

/// Head/tail count modes share one parser with the effect declaration and
/// nonexecuting validator. A signed argument to -n/-c is not the legacy
/// -NUM spelling: head -n -1 excludes the last line; tail -n +1 starts at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SliceCount { Take(usize), ExceptLast(usize), From(usize) }

pub(super) struct HeadTailPlan<'a> {
    pub(super) bytes: bool,
    pub(super) count: SliceCount,
    pub(super) file: Option<&'a str>,
}

pub(super) fn parse_head_tail<'a>(name:&str,args:&'a [String])->Result<HeadTailPlan<'a>,FlintError>{
    let mut bytes=false;
    let mut count=SliceCount::Take(10);
    let mut file=None;
    let mut options=true;
    let mut i=0;
    while i<args.len(){
        let arg=args[i].as_str();i+=1;
        if options&&arg=="--"{options=false;continue;}
        if options&&arg.starts_with('-')&&arg!="-"{
            let (unit,raw,legacy)=if matches!(arg,"-n"|"-c"|"--lines"|"--bytes"){
                let raw=args.get(i).ok_or_else(||FlintError::unsupported("head/tail missing count",0))?;
                i+=1;(arg=="-c"||arg=="--bytes",raw.as_str(),false)
            }else if let Some(raw)=arg.strip_prefix("--lines="){(false,raw,false)}
            else if let Some(raw)=arg.strip_prefix("--bytes="){(true,raw,false)}
            else if let Some(raw)=arg.strip_prefix("-n"){(false,raw,false)}
            else if let Some(raw)=arg.strip_prefix("-c"){(true,raw,false)}
            else if arg[1..].bytes().all(|c|c.is_ascii_digit()){(false,&arg[1..],true)}
            else{return Err(FlintError::unsupported(format!("{name} flag {arg}"),0));};
            let digits=raw.strip_prefix(['+','-']).unwrap_or(raw);
            if digits.is_empty()||!digits.bytes().all(|c|c.is_ascii_digit()){
                return Err(FlintError::unsupported(format!("{name} count {raw}"),0));
            }
            let n=digits.parse::<usize>().map_err(|_|FlintError::unsupported(format!("{name} count out of range"),0))?;
            bytes=unit;
            count=if !legacy&&raw.starts_with('-')&&name=="head"{SliceCount::ExceptLast(n)}
            else if !legacy&&raw.starts_with('+')&&name=="tail"{SliceCount::From(n.saturating_sub(1))}
            else{SliceCount::Take(n)};
        }else{
            if file.replace(arg).is_some(){return Err(FlintError::unsupported("head/tail with multiple files",0));}
        }
    }
    Ok(HeadTailPlan{bytes,count,file})
}

fn head_tail(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>, head: bool) -> Result<CommandResult, FlintError> {
    let name=if head{"head"}else{"tail"};
    let plan=parse_head_tail(name,args)?;
    let input=match read_one_input(plan.file,stdin,context)?{
        InputRead::Bytes(bytes)=>bytes,
        InputRead::Failed{name:operand,failure}=>return Ok(operand_failure(name,&operand,&failure)),
    };
    let slice=|len:usize|match plan.count{
        SliceCount::Take(n) if head=>0..n.min(len),
        SliceCount::Take(n)=>len.saturating_sub(n)..len,
        SliceCount::ExceptLast(n)=>0..len.saturating_sub(n),
        SliceCount::From(n)=>n.min(len)..len,
    };
    if plan.bytes{return Ok(CommandResult::success(input[slice(input.len())].to_vec()));}
    // Keep original byte boundaries, CRLF and an unterminated final line.
    // GNU head/tail copy selected records without rewriting their contents.
    let mut offsets=vec![0usize];
    for (i,b) in input.iter().enumerate(){if *b==b'\n'{offsets.push(i+1);}}
    if offsets.last().copied()!=Some(input.len()){offsets.push(input.len());}
    let range=slice(offsets.len()-1);
    Ok(CommandResult::success(input[offsets[range.start]..offsets[range.end]].to_vec()))
}

/// The interpretation `wc` will execute.
///
/// FLINT-WC-002. `wc` used to decide its own fields inline by comparing whole
/// arguments (`arg == "-l"`), which a CLUSTER never equals. `reject_unknown_flags`
/// accepts `-lw` -- both letters are known -- so the cluster passed validation,
/// selected nothing, and fell into the "no selector supplied" branch that
/// restores the default field set. `wc -lw f` therefore printed lines, words AND
/// bytes.
///
/// Clustered short flags are resolved HERE, the same way `ValidatedSort` resolves
/// `-rn`, so no consumer re-expands them. That also removes the second parser:
/// the census used to rescan argv for count letters of its own, which charged
/// `wc -l -c` -- a form Flint already got right -- as defective.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedWc {
    pub lines: bool,
    pub words: bool,
    pub bytes: bool,
    /// No count selector appeared, so all three defaults are in force. Kept
    /// distinct from `lines && words && bytes`, which `wc -lwc` also produces:
    /// one is a default, the other is a choice, and a consumer asking "did the
    /// user select anything" must not have to infer it from the field set.
    pub defaulted: bool,
    pub files: Vec<String>,
}

pub fn validate_wc_argv(args: &[String]) -> Result<ValidatedWc, FlintError> {
    reject_unknown_flags(
        "wc",
        args,
        &["-l", "--lines", "-w", "--words", "-c", "--bytes"],
    )?;
    // M-MULTIOPERAND. `reject_extra_operands` used to refuse every multi-file
    // form here. It was NOT validator/dispatch drift -- execution refused them
    // too, through `read_one_input` on the first operand alone -- and this
    // repair moves both sides together rather than one.
    let files: Vec<String> = operands(args, &[]).into_iter().map(str::to_string).collect();
    let short: String = args
        .iter()
        .filter(|a| a.starts_with('-') && !a.starts_with("--") && a.len() > 1)
        .map(|a| a[1..].to_string())
        .collect();
    let has = |ch: char, long: &str| short.contains(ch) || args.iter().any(|a| a == long);
    let (lines, words, bytes) = (has('l', "--lines"), has('w', "--words"), has('c', "--bytes"));
    // Selecting ANY count disables the default set; the selection is exactly the
    // union of what was named, in GNU's fixed column order rather than the order
    // written.
    let defaulted = !(lines || words || bytes);
    Ok(ValidatedWc {
        lines: lines || defaulted,
        words: words || defaulted,
        bytes: bytes || defaulted,
        defaulted,
        files,
    })
}

/// What one operand contributed to a multi-file `wc`.
struct WcOperand {
    name: String,
    /// `None` when the operand could not be read at all, which is different
    /// from reading zero bytes: a missing file prints no line and adds nothing,
    /// while a directory prints a line of zeroes.
    counts: Option<Vec<usize>>,
    /// The operand's size, when it has one Flint can see. `None` for anything
    /// whose size is unknown, which is what forces the fallback width.
    size: Option<usize>,
    diagnostic: Option<String>,
}

/// `wc` over two or more operands.
///
/// Every rule here was measured against GNU rather than generalised from the
/// single-operand path or from `cat`, and three of them are not what a
/// reasonable guess would produce:
///
///   THE RUN CONTINUES PAST A FAILURE, and the failed operand contributes
///   NOTHING to the total:
///     wc -l three.txt nope.txt one.txt
///       3 three.txt
///       wc: nope.txt: No such file or directory
///       1 one.txt
///       4 total                                    exit 1
///
///   A DIRECTORY IS NOT A FAILURE TO PRINT. It emits its diagnostic AND a line
///   of zeroes, and contributes zero to the total:
///     wc -l three.txt d      ->  3 three.txt / wc: d: Is a directory / 0 d / 3 total
///
///   THE TOTAL APPEARS WHENEVER THERE IS MORE THAN ONE OPERAND, even when every
///   one of them failed:
///     wc -l no1 no2          ->  two diagnostics, then `0 total`, exit 1
///
/// THE WIDTH comes from the SUM of the operand sizes, not from the counts and
/// not from the widest file:
///     6 + 2   = 8 bytes      ->  width 1     `3 three.txt`
///     0 + 10  = 10 bytes     ->  width 2     ` 0 empty.txt`
///     901+201 = 1102 bytes   ->  width 4     `   1 k1.txt`
/// and an operand whose size cannot be known -- a directory -- falls back to
/// GNU's 7, exactly as stdin does on the single-operand path. A MISSING operand
/// is simply left out of the sum; it does not trigger the fallback.
fn wc_many(plan: &ValidatedWc, stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let mut operands = Vec::with_capacity(plan.files.len());
    let mut remaining_stdin=stdin;
    for file in &plan.files {
        // The shared single-operand reader, used per operand. `read_inputs`
        // concatenates, which is `cat`'s contract and would erase exactly the
        // per-file boundary this output is made of.
        let is_stdin=matches!(file.as_str(), "-" | "/dev/stdin");
        let source=if is_stdin {std::mem::take(&mut remaining_stdin)} else {&[]};
        match read_one_input(Some(file.as_str()), source, context)? {
            InputRead::Bytes(bytes) => {
                let size = bytes.len();
                operands.push(WcOperand {
                    name: file.clone(),
                    counts: Some(wc_counts(plan, &bytes)),
                    size: if is_stdin && !context.io.stdin_is_redirected() {None} else {Some(size)},
                    diagnostic: None,
                });
            }
            InputRead::Failed { name, failure: OperandFailure::IsDirectory } => {
                operands.push(WcOperand {
                    counts: Some(wc_counts(plan, &[])),
                    // A directory HAS no size Flint can count from, and that is
                    // what forces the fallback width rather than the diagnostic
                    // itself -- a missing operand also carries a diagnostic and
                    // does not force it.
                    size: None,
                    diagnostic: Some(format!("wc: {name}: Is a directory")),
                    name,
                });
            }
            InputRead::Failed { name, failure } => {
                let rendered = operand_failure("wc", &name, &failure);
                operands.push(WcOperand {
                    counts: None,
                    size: Some(0),
                    diagnostic: Some(
                        String::from_utf8_lossy(&rendered.stderr).trim_end().to_string(),
                    ),
                    name,
                });
            }
        }
    }

    let width = if operands.iter().any(|operand| operand.size.is_none()) {
        7
    } else {
        operands
            .iter()
            .filter_map(|operand| operand.size)
            .sum::<usize>()
            .to_string()
            .len()
    };

    let selected = wc_counts(plan, &[]).len();
    let mut totals = vec![0usize; selected];
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut failed = false;

    for operand in &operands {
        if let Some(diagnostic) = &operand.diagnostic {
            stderr.push_str(diagnostic);
            stderr.push('\n');
            failed = true;
        }
        let Some(counts) = &operand.counts else { continue };
        for (slot, value) in totals.iter_mut().zip(counts) {
            *slot += value;
        }
        stdout.push_str(&wc_line(counts, width, Some(&operand.name)));
    }
    stdout.push_str(&wc_line(&totals, width, Some("total")));

    let mut result = CommandResult::success(stdout.into_bytes());
    result.stderr = stderr.into_bytes();
    if failed {
        result.status = 1;
    }
    Ok(result)
}

/// The counts this invocation selected, in GNU's fixed column order.
fn wc_counts(plan: &ValidatedWc, input: &[u8]) -> Vec<usize> {
    let text = String::from_utf8_lossy(input);
    let mut counts = Vec::new();
    if plan.lines {
        counts.push(input.iter().filter(|byte| **byte == b'\n').count());
    }
    if plan.words {
        counts.push(text.split_whitespace().count());
    }
    if plan.bytes {
        counts.push(input.len());
    }
    counts
}

/// One output line: the counts padded to `width`, then the name.
fn wc_line(counts: &[usize], width: usize, name: Option<&str>) -> String {
    let mut line = counts
        .iter()
        .map(|count| format!("{count:>width$}"))
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(name) = name {
        line.push(' ');
        line.push_str(name);
    }
    line.push('\n');
    line
}

fn wc(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let plan = validate_wc_argv(args)?;
    // Two operands or more is a DIFFERENT output contract -- per-file lines, a
    // total, a width computed across all of them, and a run that continues past
    // a failure. It gets its own path so the single-operand behaviour, which is
    // certified by `wc-count-flags`, is not touched at all.
    if plan.files.len() > 1 {
        return wc_many(&plan, stdin, context);
    }
    let files: Vec<&str> = plan.files.iter().map(String::as_str).collect();
    // `wc` is the one tool here that still produces STDOUT after the operand
    // fails, and only for a directory:
    //
    //   wc nope    wc: nope: No such file or directory                 (nothing else)
    //   wc d       wc: d: Is a directory   +   `      0       0       0 d`
    //
    // So the diagnostic is carried alongside an empty read rather than returned,
    // and the counting path below runs to produce that zero line.
    let mut diagnostic = None;
    let input = match read_one_input(files.first().copied(), stdin, context)? {
        InputRead::Bytes(bytes) => bytes,
        InputRead::Failed { name, failure: OperandFailure::IsDirectory } => {
            diagnostic = Some(operand_failure("wc", &name, &OperandFailure::IsDirectory));
            Vec::new()
        }
        InputRead::Failed { name, failure } => return Ok(operand_failure("wc", &name, &failure)),
    };
    let text = String::from_utf8_lossy(&input);

    // FLINT-WC-001. Was a single number: the first of -l/-w won, any other flag
    // fell through to a byte count, and the filename was never printed. So
    // `wc -l -c f` silently dropped the byte count, `wc f` reported bytes where
    // GNU reports three counts, and every form with a file operand omitted the
    // name — all at exit 0.
    //
    // Declared contract: GNU coreutils. Counts are emitted in GNU's fixed order
    // (lines, words, bytes) regardless of the order the flags were written in,
    // separated by a single space, followed by the filename when one was given.
    // Which counts are selected is decided once, in `validate_wc_argv`.
    let mut counts: Vec<usize> = Vec::new();
    if plan.lines {
        counts.push(input.iter().filter(|byte| **byte == b'\n').count());
    }
    if plan.words {
        counts.push(text.split_whitespace().count());
    }
    if plan.bytes {
        counts.push(input.len());
    }

    // Field width, established by differential against GNU coreutils rather
    // than assumed — the first version of this repair emitted unpadded fields
    // and the oracle caught it:
    //
    //   wc -l w.txt   ->  `2 w.txt`             one field, never padded
    //   wc w.txt      ->  ` 2  3 14 w.txt`      width = digits of the largest
    //   wc tiny.txt   ->  `1 1 2 tiny.txt`      (all one digit, so invisible)
    //   … | wc        ->  `      2       2  …`  stdin cannot know a maximum,
    //                                           so GNU falls back to width 7
    //   wc d          ->  `      0       0       0 d`  an unreadable operand
    //                                           has no counts to size from, so
    //                                           it falls back the same way
    //
    // The width comes from the SIZE OF THE INPUT, not from the counts being
    // printed. The two coincide whenever bytes is one of the printed fields --
    // bytes IS the size -- which is why this read as correct for as long as
    // every multi-field form printed bytes. It is not:
    //
    //   99-byte file, 1 line, 1 word   wc -lw  ->  ` 1  1 f`   width 2, from 99
    //   999-byte file, 1 line, 1 word  wc -lw  ->  `  1   1 f` width 3, from 999
    //
    // Repairing the cluster selection above is what makes this observable, so
    // the two repairs are one repair: fixing selection alone would have swapped
    // an extra column for wrong padding on the same witness.
    //
    // `input` is the whole operand, so its length is that size. Stdin has no
    // size for a pipe, so use GNU's unknown-size fallback of 7. A regular-file
    // redirect now carries stdin provenance (the FLINT-WC-003 repair).
    let stdin_sourced = files.first().is_none_or(|name| matches!(*name,"-"|"/dev/stdin")) && !context.io.stdin_is_redirected();
    let width = if counts.len() < 2 {
        0
    } else if stdin_sourced || diagnostic.is_some() {
        7
    } else {
        input.len().to_string().len()
    };

    let mut fields: Vec<String> = counts
        .iter()
        .map(|count| format!("{count:>width$}"))
        .collect();
    if let Some(name) = files.first() {
        fields.push((*name).to_string());
    }
    let stdout = format!("{}\n", fields.join(" ")).into_bytes();
    Ok(match diagnostic {
        // The zero-count line goes to stdout, and the diagnostic and non-zero
        // status it was produced alongside are kept.
        Some(failure) => CommandResult { stdout, ..failure },
        None => CommandResult::success(stdout),
    })
}

/// The interpretation `sort` will execute. Clustered short flags are resolved
/// here (`-rn` is reverse + numeric), so no consumer has to re-expand them —
/// the mistake that made three earlier census attempts report `sort -rn` as a
/// refusal when both letters are accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSort {
    pub reverse: bool,
    pub unique: bool,
    pub numeric: bool,
    pub files: Vec<String>,
}

pub fn validate_sort_argv(args: &[String]) -> Result<ValidatedSort, FlintError> {
    reject_unknown_flags("sort", args, &["-r", "--reverse", "-u", "--unique", "-n", "--numeric-sort"])?;
    let files: Vec<String> = operands(args, &[]).into_iter().map(str::to_string).collect();
    if files.len() > 1 {
        return Err(FlintError::unsupported("sort with multiple files", 0));
    }
    let short: String = args
        .iter()
        .filter(|a| a.starts_with('-') && !a.starts_with("--") && a.len() > 1)
        .map(|a| a[1..].to_string())
        .collect();
    let has = |ch: char, long: &str| short.contains(ch) || args.iter().any(|a| a == long);
    Ok(ValidatedSort {
        reverse: has('r', "--reverse"),
        unique: has('u', "--unique"),
        numeric: has('n', "--numeric-sort"),
        files,
    })
}

pub(super) fn byte_records(input: &[u8]) -> impl Iterator<Item = &[u8]> {
    input.split_inclusive(|byte| *byte == b'\n')
        .map(|record| record.strip_suffix(b"\n").unwrap_or(record))
}

// GNU numeric sort compares the leading decimal number, not an i64
// parsed from the entire record. Keep borrowed digit slices so the order
// is exact even for values beyond machine integer or floating precision.
#[derive(Clone, Copy)]
struct DecimalKey<'a> { negative: bool, integer: &'a [u8], fraction: &'a [u8] }
impl<'a> DecimalKey<'a> {
    fn new(mut raw: &'a [u8]) -> Self {
        while raw.first().is_some_and(|b| matches!(b, b' ' | b'\t')) { raw=&raw[1..]; }
        let negative=raw.first()==Some(&b'-');
        if negative {raw=&raw[1..];}
        let digits=raw.iter().take_while(|b| b.is_ascii_digit()).count();
        let mut integer=&raw[..digits];
        while integer.first()==Some(&b'0') { integer=&integer[1..]; }
        let mut fraction=if raw.get(digits)==Some(&b'.') {
            let rest=&raw[digits+1..];
            &rest[..rest.iter().take_while(|b| b.is_ascii_digit()).count()]
        } else { &raw[..0] };
        while fraction.last()==Some(&b'0') { fraction=&fraction[..fraction.len()-1]; }
        Self { negative: negative && (!integer.is_empty() || !fraction.is_empty()), integer, fraction }
    }
    fn cmp(self, other: Self) -> std::cmp::Ordering {
        if self.negative != other.negative {
            return other.negative.cmp(&self.negative);
        }
        let magnitude=self.integer.len().cmp(&other.integer.len())
            .then_with(||self.integer.cmp(other.integer))
            .then_with(||self.fraction.cmp(other.fraction));
        if self.negative {magnitude.reverse()} else {magnitude}
    }
}

fn sort_lines(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let validated = validate_sort_argv(args)?;
    let files: Vec<&str> = validated.files.iter().map(String::as_str).collect();
    let input = match read_one_input(files.first().copied(), stdin, context)? {
        InputRead::Bytes(bytes) => bytes,
        InputRead::Failed { name, failure } => {
            return Ok(operand_failure("sort", &name, &failure))
        }
    };
    let mut lines=byte_records(&input).map(|line|(line,DecimalKey::new(line))).collect::<Vec<_>>();
    lines.sort_by(|(a,ak),(b,bk)| {
        let mut order=if validated.numeric {ak.cmp(*bk)} else {a.cmp(b)};
        if validated.numeric && !validated.unique {order=order.then_with(||a.cmp(b));}
        if validated.reverse {order.reverse()} else {order}
    });
    if validated.unique {
        lines.dedup_by(|(a,ak),(b,bk)| if validated.numeric {ak.cmp(*bk).is_eq()} else {a==b});
    }
    let mut output=Vec::new();
    for (line,_) in lines {output.extend_from_slice(line);output.push(b'\n');}
    Ok(CommandResult::success(output))
}

fn uniq(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    reject_unknown_flags("uniq", args, &["-c", "--count"])?;
    let files = operands(args, &[]);
    if files.len() > 1 {
        return Err(FlintError::unsupported("uniq with output files", 0));
    }
    let input = match read_one_input(files.first().copied(), stdin, context)? {
        InputRead::Bytes(bytes) => bytes,
        InputRead::Failed { name, failure } => {
            return Ok(operand_failure("uniq", &name, &failure))
        }
    };
    let counting = args.iter().any(|arg| arg == "-c" || arg == "--count");
    let mut runs: Vec<(&[u8], usize)> = Vec::new();
    for line in byte_records(&input) {
        match runs.last_mut() {
            Some((prior, count)) if *prior == line => *count += 1,
            _ => runs.push((line, 1)),
        }
    }
    let mut output=Vec::new();
    for (line,count) in runs {
        if counting {output.extend_from_slice(format!("{count:>7} ").as_bytes());}
        output.extend_from_slice(line);
        output.push(b'\n');
    }
    Ok(CommandResult::success(output))
}

/// Translate DOS `findstr` slash-flags to their `grep` equivalents so the
/// aliased `findstr` serves the flagged forms models actually emit (evidence:
/// every observed `findstr` used `/I` and/or `/N`). Only flags with a faithful
/// grep equivalent are mapped:
///   /I → -i (ignore case), /N → -n (line numbers).
/// `/S` (recurse) has no honest map — Flint's grep reads a single file, so
/// silently dropping it would return incomplete results. It is left untranslated
/// so it fails and the model rewrites, rather than lie. Everything else passes
/// through unchanged (a bare `findstr pattern file` is already grep-shaped).
pub fn findstr_to_grep_args(args: &[String]) -> Vec<String> {
    args.iter()
        .map(|arg| match arg.to_ascii_uppercase().as_str() {
            "/I" => "-i".to_string(),
            "/N" => "-n".to_string(),
            _ => arg.clone(),
        })
        .collect()
}

/// Every short flag in `args`, with clusters expanded: `-rn` yields `r` and
/// `n`. Long options are matched separately by name.
pub(super) fn grep_short_flags(args: &[String]) -> String {
    let mut flags = String::new();
    for arg in args {
        if arg.starts_with("--") || !arg.starts_with('-') || arg == "-" {
            continue;
        }
        flags.push_str(&arg[1..]);
    }
    flags
}

const GREP_SUPPORTED_FLAGS: &[&str] = &[
    "-i", "--ignore-case", "-v", "--invert-match", "-n", "--line-number",
    "-c", "--count", "-l", "--files-with-matches", "-h", "--no-filename",
    "-r", "-R", "--recursive", "--exclude-dir", "--include",
    "-E", "--extended-regexp", "-F", "--fixed-strings", "-G", "--basic-regexp",
    "-A", "--after-context", "-B", "--before-context", "-C", "--context",
    "-o", "--only-matching", "-a", "--text",
];

/// Recursive, multi-file `grep`. Search across a tree is the single most
/// requested agent operation there is; a runtime that can only grep one file
/// at a time forces every caller back onto a host-supplied tool.
/// The interpretation `grep` will execute.
///
/// G-CONTEXT. `grep` sat in the flag-guard family, whose contract is that
/// acceptance IS the whole interpretation. That was already thin -- the dialect
/// and prefix flags are structure -- and context options make it false: `-A3`,
/// `-A 3` and `-nA3` are three spellings of one request, and a consumer that
/// cannot see the request cannot agree with dispatch about it. Resolved once,
/// here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedGrep {
    pub before_context: usize,
    pub after_context: usize,
    /// `--include=GLOB`. A candidate is searched only if its BASENAME matches
    /// at least one -- the reference ORs them. Empty means no include filter,
    /// which is not the same as one that matches nothing.
    pub include_patterns: Vec<String>,
    /// `--exclude=GLOB`. Applied AFTER the includes and it wins: the reference
    /// answers nothing at all for
    /// `--include='*.rs' --exclude='*.rs'`.
    pub exclude_patterns: Vec<String>,
    /// `-o` / `--only-matching`. Emits each matching SPAN rather than the line
    /// it was found on, one per output line.
    pub only_matching: bool,
    /// `-a` / `--text`. Suppresses binary detection, so NUL-bearing input is
    /// read as ordinary lines.
    pub binary_as_text: bool,
    /// Whether a context option appeared AT ALL. `-A0` asks for zero lines of
    /// context and still asks for context: the reference groups its output and
    /// separates disjoint groups with `--`. A zero-versus-absent test on the
    /// counts cannot tell those apart.
    pub context_requested: bool,
}

/// Context options in every spelling the reference accepts.
///
/// Observed demand is `-A N` (1080), `-AN` (279), `-B N` (134), `-BN` (103),
/// `-C N` (3), `-CN` (1) and four clustered forms like `-nA3`. The long forms
/// have ZERO observed demand and are accepted anyway because they are the same
/// request and cost one branch.
///
/// Precedence, measured rather than assumed:
///
///   -A2 -A5   after = 5        the last value of a dimension wins
///   -C1 -C3   both  = 3
///   -C2 -A4   before=2 after=4
///   -A4 -C2   before=2 after=4 <- an explicit -A is NOT overridden by a
///                                 later -C, in either order
fn grep_context(args: &[String]) -> Result<ValidatedGrep, FlintError> {
    let (mut before, mut after, mut symmetric) = (None, None, None);
    let number = |text: &str, flag: &str| -> Result<usize, FlintError> {
        text.parse::<usize>().map_err(|_| {
            FlintError::unsupported(format!("grep {flag} with a non-numeric count"), 0)
        })
    };
    let mut index = 0usize;
    while index < args.len() {
        let word = &args[index];
        index += 1;
        // Long forms: `--after-context=N` or `--after-context N`.
        if let Some(rest) = word.strip_prefix("--") {
            let (name, attached) = match rest.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (rest, None),
            };
            let slot = match name {
                "after-context" => &mut after,
                "before-context" => &mut before,
                "context" => &mut symmetric,
                _ => continue,
            };
            let value = match attached {
                Some(v) => v,
                None => {
                    let next = args.get(index).cloned().unwrap_or_default();
                    index += 1;
                    next
                }
            };
            *slot = Some(number(&value, &format!("--{name}"))?);
            continue;
        }
        if !word.starts_with('-') || word.len() < 2 {
            continue;
        }
        // Short forms, including clusters: the context letter is the last
        // letter, and any digits after it are its count.
        let body = &word[1..];
        let Some(at) = body.rfind(['A', 'B', 'C']) else { continue };
        let letter = body.as_bytes()[at] as char;
        let digits = &body[at + 1..];
        let value = if digits.is_empty() {
            let next = args.get(index).cloned().unwrap_or_default();
            index += 1;
            number(&next, &format!("-{letter}"))?
        } else {
            number(digits, &format!("-{letter}"))?
        };
        match letter {
            'A' => after = Some(value),
            'B' => before = Some(value),
            _ => symmetric = Some(value),
        }
    }
    Ok(ValidatedGrep {
        before_context: before.or(symmetric).unwrap_or(0),
        after_context: after.or(symmetric).unwrap_or(0),
        context_requested: before.is_some() || after.is_some() || symmetric.is_some(),
        include_patterns: Vec::new(),
        exclude_patterns: Vec::new(),
        only_matching: false,
        binary_as_text: false,
    })
}

/// Argv with the context options removed, so the flag guard never sees them.
fn grep_without_context(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for word in args {
        if skip {
            skip = false;
            continue;
        }
        if let Some(rest) = word.strip_prefix("--") {
            let name = rest.split('=').next().unwrap_or(rest);
            if matches!(name, "after-context" | "before-context" | "context") {
                skip = !rest.contains('=');
                continue;
            }
            out.push(word.clone());
            continue;
        }
        if word.starts_with('-') && word.len() > 1 {
            let body = &word[1..];
            if let Some(at) = body.rfind(['A', 'B', 'C']) {
                // Letters before the context option are ordinary flags and
                // survive: `-nA3` is `-n` plus three lines of after-context.
                let kept = &body[..at];
                if body[at + 1..].is_empty() {
                    skip = true;
                }
                if !kept.is_empty() {
                    out.push(format!("-{kept}"));
                }
                continue;
            }
        }
        out.push(word.clone());
    }
    out
}

/// `--include=GLOB`, in the spellings the reference accepts.
///
/// Observed demand is `--include=` only -- 910 weighted instances, every
/// pattern a plain basename glob (`*.rs` 337, `*.ts` 219, `*.tsx` 216). The
/// separated `--include GLOB` spelling has zero demand and is accepted anyway
/// because it is the same request.
///
/// `--exclude` IS NOT IMPLEMENTED, and that is a decision rather than an
/// omission. Its interaction with `--include` is not what it looks like:
///
///   --include='*.rs' --exclude='*.rs'   ->  nothing
///   --exclude='*.rs' --include='*.rs'   ->  EVERYTHING, b.ts included
///   --exclude='a.rs' --include='a.rs'   ->  EVERYTHING
///
/// Reversing the order does not reverse the answer, and neither
/// "exclude wins" nor "last one wins" reproduces those three lines. Observed
/// demand for `--exclude` is ZERO, so shipping a guessed precedence would buy
/// nothing and could silently search the wrong files. It stays refused until
/// the rule is pinned. `--include-dir` and `--exclude-from` are refused for the
/// same reason: no demand, no evidence.
///
/// `--exclude-dir` is unaffected -- it was already supported and prunes
/// traversal, which is a different operation.
fn grep_path_filters(args: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut include, exclude) = (Vec::new(), Vec::new());
    let mut index = 0usize;
    while index < args.len() {
        let word = &args[index];
        index += 1;
        let (name, attached) = match word.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (word.as_str(), None),
        };
        let target = match name {
            "--include" => &mut include,
            _ => continue,
        };
        let value = match attached {
            Some(v) => v,
            None => {
                let next = args.get(index).cloned().unwrap_or_default();
                index += 1;
                next
            }
        };
        target.push(value.trim_matches(['\'', '"']).to_string());
    }
    (include, exclude)
}

/// Whether a candidate survives the path filters.
///
/// Matching is on the BASENAME, established against the reference rather than
/// assumed: `--include='*.rs'` selects `src/sub/e.rs`, and a pattern carrying a
/// separator (`src/*.rs`, `*/d.rs`) selects NOTHING -- which basename matching
/// reproduces for free.
///
/// Order is include-then-exclude and exclude wins.
pub(super) fn grep_path_allowed(
    display: &str,
    include: &[String],
    exclude: &[String],
) -> bool {
    let base = display
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(display);
    let matches = |pattern: &String| super::io::glob_segment_matches_with(pattern, base, true);
    if !include.is_empty() && !include.iter().any(matches) {
        return false;
    }
    !exclude.iter().any(matches)
}

/// Argv with the path filters removed, so the flag guard never sees them.
fn grep_without_filters(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for word in args {
        if skip {
            skip = false;
            continue;
        }
        let name = word.split('=').next().unwrap_or(word);
        if name == "--include" {
            skip = !word.contains('=');
            continue;
        }
        out.push(word.clone());
    }
    out
}

/// `-o` in every spelling, including inside a cluster (`-oE`, `-rho`).
///
/// Returns the flag and the argv with it removed, so the guard never sees it
/// and the surviving letters of a cluster keep their meaning: `-oE` is `-E`
/// plus only-matching.
fn grep_only_matching(args: &[String]) -> (bool, Vec<String>) {
    let mut found = false;
    let mut out = Vec::new();
    for word in args {
        if word == "--only-matching" {
            found = true;
            continue;
        }
        if word.starts_with("--") || !word.starts_with('-') || word.len() < 2 {
            out.push(word.clone());
            continue;
        }
        let body = &word[1..];
        if !body.contains('o') {
            out.push(word.clone());
            continue;
        }
        found = true;
        let kept: String = body.chars().filter(|c| *c != 'o').collect();
        if !kept.is_empty() {
            out.push(format!("-{kept}"));
        }
    }
    (found, out)
}

/// Every non-empty match on one line, left to right and non-overlapping.
///
/// The reference emits SPANS, not lines, and emits only NON-EMPTY ones:
///
///   printf 'a1b22c' | grep -o '[0-9]*'   ->  1, 22
///   printf 'abc'    | grep -oE 'x*'      ->  nothing, and exit 0
///
/// So a line can be SELECTED without producing output, which is why selection
/// and emission are counted separately below. `find_iter` already walks
/// non-overlapping matches left to right and steps over a zero-length match
/// rather than looping on it, so the existing compiled pattern is reused as-is
/// -- no second engine, no re-parse.
/// `-a` in every spelling, including inside a cluster (`-an`, `-rao`).
///
/// Returns the flag and the argv with it removed, so the guard never sees it
/// and the surviving letters of a cluster keep their meaning: `-an` is `-n`
/// plus binary-as-text.
fn grep_binary_as_text(args: &[String]) -> (bool, Vec<String>) {
    let mut found = false;
    let mut out = Vec::new();
    for word in args {
        if word == "--text" {
            found = true;
            continue;
        }
        if word.starts_with("--") || !word.starts_with('-') || word.len() < 2 {
            out.push(word.clone());
            continue;
        }
        let body = &word[1..];
        if !body.contains('a') {
            out.push(word.clone());
            continue;
        }
        found = true;
        let kept: String = body.chars().filter(|c| *c != 'a').collect();
        if !kept.is_empty() {
            out.push(format!("-{kept}"));
        }
    }
    (found, out)
}

/// What the reference calls stdin when it has to name it: in `-l` output and
/// in the binary-file message.
const STDIN_DISPLAY: &str = "(standard input)";

pub fn validate_grep_argv(args: &[String]) -> Result<ValidatedGrep, FlintError> {
    let spec = grep_context(args)?;
    let (include_patterns, exclude_patterns) = grep_path_filters(args);
    let (only_matching, _) = grep_only_matching(args);
    let (binary_as_text, _) = grep_binary_as_text(args);
    reject_unknown_flags(
        "grep",
        &grep_binary_as_text(&grep_only_matching(&grep_without_filters(&grep_without_context(args))).1).1,
        GREP_SUPPORTED_FLAGS,
    )?;
    Ok(ValidatedGrep { include_patterns, exclude_patterns, only_matching, binary_as_text, ..spec })
}

pub(super) fn grep_dispatch_args(args: &[String]) -> Vec<String> {
    grep_binary_as_text(
        &grep_only_matching(&grep_without_filters(&grep_without_context(args))).1,
    ).1
}
pub(super) fn grep_is_recursive(args: &[String]) -> bool {
    let short = grep_short_flags(args);
    short.contains('r') || short.contains('R') || args.iter().any(|arg| arg == "--recursive")
}
fn grep(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    // FLINT-FLAG-001: -A/-B/-C used to be collected into `short` and never
    // read, so context lines were silently absent at exit 0. -E/-F/-w/-o were
    // discarded the same way. They are now part of the validated
    // interpretation, decided once and read here.
    let ValidatedGrep {
        before_context,
        after_context,
        context_requested,
        include_patterns,
        exclude_patterns,
        only_matching,
        binary_as_text,
    } = validate_grep_argv(args)?;
    // The context options are removed before anything else reads the argv: a
    // bare `-A` is followed by its COUNT, and a count left in argv would be
    // taken for the pattern.
    let dispatch_args = grep_dispatch_args(args);
    let args = &dispatch_args[..];
    // `-rn` is one argument carrying two flags. Models write it constantly, so
    // clusters are expanded rather than matched whole.
    let short = grep_short_flags(args);
    let flag = |ch: char, long: &str| short.contains(ch) || args.iter().any(|arg| arg == long);
    let insensitive = flag('i', "--ignore-case");
    let invert = flag('v', "--invert-match");
    let numbered = flag('n', "--line-number");
    let counted = flag('c', "--count");
    let names_only = flag('l', "--files-with-matches");
    let no_prefix = flag('h', "--no-filename");
    let recursive = grep_is_recursive(args);
    // GNU semantics: nothing is skipped unless the caller says so. A built-in
    // ignore list would be convenient for repository search and would silently
    // disagree with the reference implementation, which is the one thing the
    // oracle exists to prevent.
    let excluded: Vec<String> = args
        .iter()
        .filter_map(|arg| arg.strip_prefix("--exclude-dir="))
        .map(|value| value.trim_matches(['\'', '"']).to_string())
        .collect();

    let values = operands(args, &[]);
    let Some(pattern_text) = values.first() else {
        return Ok(CommandResult::failure("grep: missing pattern\n"));
    };
    // FLINT-GREP-001. The pattern used to be handed to the Rust engine
    // untranslated, whatever dialect the caller asked for. That is not GNU BRE:
    // in BRE `( ) { } + ?` are ordinary characters and their escaped forms are
    // the operators, and Rust reads both the other way round. `grep 'saveBoard('`
    // — 323 observed segments want a literal paren — became an unclosed group.
    //
    // Declared contract, one dialect per flag:
    //
    //   grep PATTERN       GNU BRE subset, translated by `bre_to_regex_for`
    //   grep -G PATTERN    same, explicitly
    //   grep -E PATTERN    GNU ERE subset, passed through
    //   grep -F PATTERN    fixed string, no regex interpretation
    //
    // Backreferences are refused in every dialect: the engine cannot honour
    // them, and an expression that cannot be honoured must not report success.
    // Observed demand for them is zero, so this costs nothing and closes the
    // boundary.
    let fixed = flag('F', "--fixed-strings");
    let extended = flag('E', "--extended-regexp");
    let source = if fixed {
        pattern_text.to_string()
    } else if extended {
        gnu_regex_to_rust("grep -E", pattern_text, true)?
    } else {
        bre_to_regex_for("grep", pattern_text)?
    };
    let pattern = super::search::compile(&source, fixed, insensitive).map_err(|error| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("grep: invalid regex: {error}"),
        )
    })?;

    // One input plan and one scanner, regardless of descriptor provenance.
    enum Input {
        File(SearchTarget),
        Stdin,
        DirectoryError(String),
        Diagnostic(String),
    }
    let implicit_directory = recursive && values.len() == 1;
    let explicit = &values[1..];
    let follow_links = short.contains('R');
    let counted = counted && !names_only;
    let mut show_names = !no_prefix && explicit.len() > 1;
    let mut targets = Vec::new();
    let mut stderr = Vec::new();
    if implicit_directory {
        show_names = !no_prefix;
        let mut files = Vec::new();
        search::collect_targets(context.io, context.cwd, "", &excluded, follow_links, &mut files, &mut stderr)?;
        targets.extend(files.into_iter().map(Input::File));
    } else if explicit.is_empty() {
        targets.push(Input::Stdin);
    }
    for value in explicit {
        if *value == "-" {
            targets.push(Input::Stdin);
            continue;
        }
        let path = resolve_path(context.cwd, value);
        let metadata = match context.io.metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                targets.push(Input::Diagnostic(grep_operand_diagnostic(value, error)?));
                continue;
            }
        };
        if !metadata.is_dir() {
            if grep_path_allowed(value, &include_patterns, &exclude_patterns) {
                targets.push(Input::File(SearchTarget { path, display: (*value).to_string() }));
            }
            continue;
        }
        if !recursive {
            targets.push(Input::DirectoryError((*value).to_string()));
            continue;
        }
        show_names = !no_prefix;
        let display = value.trim_end_matches(['/', '\\']).to_string();
        let base = display.rsplit(['/', '\\']).next().unwrap_or(&display);
        if excluded.iter().any(|p| super::io::glob_segment_matches_with(p, base, true)) { continue; }
        let mut files = Vec::new();
        let mut diagnostics = Vec::new();
        match search::collect_targets(context.io, &path, &display, &excluded, follow_links, &mut files, &mut diagnostics) {
            Ok(()) => {},
            Err(error) => diagnostics.push(grep_operand_diagnostic(&display, error)?),
        }
        targets.extend(diagnostics.into_iter().map(Input::Diagnostic));
        targets.extend(files.into_iter()
            .filter(|target| grep_path_allowed(&target.display, &include_patterns, &exclude_patterns))
            .map(Input::File));
    }

    let mut stdout = Vec::new();
    let mut groups = ContextGroups::default();
    let mut any_match = false;
    let mut stdin_remaining = stdin;
    let spec = search::ContextSpec {
        before: before_context, after: after_context,
        requested: context_requested && !counted && !names_only,
    };
    let mut grep_sizing = search::GrepReadSizing::new();
    let max_hits = if counted || names_only || spec.requested { Some(0) } else { None };
    // The implicit tree has the same path filtering rules as explicit trees.
    for input in targets {
        context.io.assert_within_deadline_public()?;
        let (display, outcome) = match input {
            Input::Diagnostic(diagnostic) => { stderr.push(diagnostic); continue; }
            Input::DirectoryError(display) => {
                stderr.push(format!("grep: {display}: Is a directory"));
                if counted { grep_emit_line(&mut stdout, show_names.then_some(display.as_str()), None, b':', b"0"); }
                continue;
            }
            Input::Stdin => {
                if !counted && !names_only && context.io.stdin_is_stdout_alias() {
                    stderr.push("grep: input file '(standard input)' is also the output".to_string());
                    continue;
                }
                let target = SearchTarget { path: PathBuf::new(), display: STDIN_DISPLAY.to_string() };
                let bytes = std::mem::take(&mut stdin_remaining);
                let policy = if binary_as_text { search::BinaryPolicy::AsText } else {
                    search::BinaryPolicy::Report { exact_count: counted,
                        input_size: context.io.stdin_is_redirected().then_some(bytes.len() as u64),
                        stdin: true, sizing: &mut grep_sizing }
                };
                let outcome = search::match_open_file(context.io, &target, std::io::Cursor::new(bytes),
                    &pattern, invert, max_hits, 0, 0, 0, spec, policy);
                (target.display, outcome)
            }
            Input::File(target) => {
                if !grep_path_allowed(&target.display, &include_patterns, &exclude_patterns) { continue; }
                let file = match context.io.open_read(&target.path) {
                    Ok(file) => file,
                    Err(error) => {
                        stderr.push(grep_operand_diagnostic(&target.display, error)?);
                        continue;
                    }
                };
                if !counted && !names_only && file.is_stdout_alias() {
                    stderr.push(format!("grep: input file '{}' is also the output", target.display));
                    continue;
                }
                const MAX_GREPPED_RAW_TEXT_FILE_BYTES: u64 = 128 * 1024 * 1024;
                if binary_as_text && file.metadata().len() > MAX_GREPPED_RAW_TEXT_FILE_BYTES {
                    return Err(FlintError::runtime(FlintErrorCode::ExecutionFailed, format!(
                        "grep: {}: -a raw-text input exceeds 128 MiB ({} bytes); extract the archive or search individual files",
                        target.display, file.metadata().len())));
                }
                let policy = if binary_as_text { search::BinaryPolicy::AsText } else {
                    search::BinaryPolicy::Report { exact_count: counted,
                        input_size: Some(file.metadata().len()), stdin: false, sizing: &mut grep_sizing }
                };
                let outcome = search::match_open_file(context.io, &target, file, &pattern, invert,
                    max_hits, 0, 0, 0, spec, policy);
                (target.display, outcome)
            }
        };
        let name = show_names.then_some(display.as_str());
        let count = match &outcome {
            FileOutcome::Binary { count } | FileOutcome::Text { count, .. } => *count,
            FileOutcome::Unreadable(reason) => {
                stderr.push(format!("grep: {display}: {reason}"));
                continue;
            }
            FileOutcome::Interrupted(_) => {
                if let FileOutcome::Interrupted(error) = outcome { return Err(error); }
                unreachable!()
            }
        };
        any_match |= count > 0;
        if names_only {
            if count > 0 { grep_emit_line(&mut stdout, None, None, b':', display.as_bytes()); }
            continue;
        }
        if counted {
            grep_emit_line(&mut stdout, name, None, b':', count.to_string().as_bytes());
            continue;
        }
        match outcome {
            FileOutcome::Binary { .. } => {
                if count > 0 { grep_emit_line(&mut stdout, None, None, b':', format!("Binary file {display} matches").as_bytes()); }
            }
            FileOutcome::Text { hits, context: window, binary_match, .. } => {
                if spec.requested {
                    let mut first_of_file = true;
                    for entry in &window {
                        let gap = (first_of_file && groups.emitted_anything)
                            || groups.last_line.is_some_and(|end| !first_of_file && entry.line > end + 1);
                        if gap { stdout.extend_from_slice(b"--\n"); }
                        first_of_file = false;
                        groups.last_line = Some(entry.line);
                        groups.emitted_anything = true;
                        let number = numbered.then_some(entry.line);
                        let raw = entry.raw.as_deref().unwrap_or(entry.text.as_bytes());
                        if only_matching {
                            // Under -v, a context (unselected) record may
                            // contain a span of the original expression.
                            for span in grep_raw_spans(&pattern, &entry.text, raw) {
                                grep_emit_line(&mut stdout, name, number, if entry.is_match { b':' } else { b'-' }, span);
                            }
                        } else {
                            grep_emit_line(&mut stdout, name, number, if entry.is_match { b':' } else { b'-' }, raw);
                        }
                    }
                } else {
                    for hit in &hits {
                        let raw = hit.raw.as_deref().unwrap_or(hit.text.as_bytes());
                        let number = numbered.then_some(hit.line);
                        if only_matching {
                            if !invert {
                                for span in grep_raw_spans(&pattern, &hit.text, raw) {
                                    grep_emit_line(&mut stdout, name, number, b':', span);
                                }
                            }
                        } else {
                            grep_emit_line(&mut stdout, name, number, b':', raw);
                        }
                    }
                }
                if binary_match {
                    grep_emit_line(&mut stdout, None, None, b':', format!("Binary file {display} matches").as_bytes());
                    if spec.requested { groups.emitted_anything = true; }
                }
            }
            _ => unreachable!(),
        }
    }
    let errored = !stderr.is_empty();
    Ok(CommandResult {
        status: if errored { 2 } else if any_match { 0 } else { 1 },
        native_status: None,
        stdout,
        stderr: if errored { (stderr.join("\n") + "\n").into_bytes() } else { Vec::new() },
        network: None,
    })
}

pub(super) fn grep_operand_diagnostic(value: &str, error: FlintError) -> Result<String, FlintError> {
    let failure = OperandFailure::from_open_error(error)?;
    let result = operand_failure("grep", value, &failure);
    Ok(String::from_utf8_lossy(&result.stderr).trim_end().to_string())
}

fn grep_emit_line(out: &mut Vec<u8>, name: Option<&str>, number: Option<usize>, sep: u8, raw: &[u8]) {
    if let Some(name) = name { out.extend_from_slice(name.as_bytes()); out.push(sep); }
    if let Some(number) = number { out.extend_from_slice(number.to_string().as_bytes()); out.push(sep); }
    out.extend_from_slice(raw);
    out.push(b'\n');
}

/// Regex matching retains its validated Unicode dialect; when a selected line
/// has invalid UTF-8, map emitted spans back to original bytes instead of
/// leaking the presentation replacement character into redirects and pipes.
fn grep_raw_spans<'a>(pattern: &regex::Regex, text: &str, raw: &'a [u8]) -> Vec<&'a [u8]> {
    if text.as_bytes() == raw {
        return pattern.find_iter(text).filter(|m| !m.is_empty()).map(|m| &raw[m.start()..m.end()]).collect();
    }
    let mut boundaries = vec![0usize; text.len()+1];
    let (mut t, mut r) = (0, 0);
    for chunk in raw.utf8_chunks() {
        for offset in 0..=chunk.valid().len() { boundaries[t+offset] = r+offset; }
        t += chunk.valid().len(); r += chunk.valid().len();
        if !chunk.invalid().is_empty() {
            boundaries[t] = r;
            r += chunk.invalid().len();
            t += '\u{fffd}'.len_utf8();
            boundaries[t] = r;
        }
    }
    pattern.find_iter(text).filter(|m| !m.is_empty()).map(|m| &raw[boundaries[m.start()]..boundaries[m.end()]]).collect()
}

#[derive(Default)]
struct ContextGroups {
    last_line: Option<usize>,
    emitted_anything: bool,
}

/// `-i` / `-i.bak` / `--in-place[=SUF]`. Returns the backup suffix when one was
/// asked for. GNU accepts the suffix attached to the flag, never as a separate
/// operand — `sed -i .bak f` edits `f` and treats `.bak` as a second file.
/// What Flint will actually do with a `sed` argv, decided once.
///
/// **The template for the non-executing validation front door.**
///
/// A boolean `validate_argv` would be too weak: three parsers can all agree an
/// invocation is "accepted" while interpreting it differently. `sed -i.bak` is
/// the sharpest case — a validator that accepts it, a dispatcher that reads the
/// suffix, and a census that assigns it to plain `-i` all technically agree,
/// and the census is still wrong.
///
/// So validation returns the *interpretation*, and every consumer reads this
/// one value rather than re-parsing the argv:
///
/// ```text
///   ValidatedSed  ──▶ authorize_builtin_effects   (which paths get Write)
///                 ──▶ the sed builtin             (what to do)
///                 ──▶ the capability census       (which form was requested)
/// ```
///
/// The architecture this belongs to:
///
/// ```text
///   parse + validate + normalize  ->  validated form
///           ↓
///   authorize effects from the validated form
///           ↓
///   execute the validated form
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSed {
    /// `Some(None)` for `-i`, `Some(Some(".bak"))` for `-i.bak`, `None` for no
    /// in-place editing.
    pub in_place: Option<Option<String>>,
    /// `args` with any attached in-place suffix normalised to a bare `-i`, so
    /// the flag guard sees a form it recognises. Whoever consumes this sees the
    /// same normalisation the guard did.
    pub normalized: Vec<String>,
    /// Which supported program shape the expression is.
    ///
    /// Flags are only half of a `sed` invocation's meaning. `sed -n '1,80p'`
    /// passes every flag check and is still refused, because the *program* is
    /// outside the accepted subset — and that refusal used to live only inside
    /// the execution path, so a non-executing validator reported it accepted.
    /// Corpus-wide conformance caught it: 2,616 of 2,621 `sed` shapes read as
    /// accepted when most are range forms Flint does not implement.
    pub program: SedProgram,
}

/// One `s` command, parsed once.
///
/// The pattern and replacement are CARRIED rather than re-derived at execution
/// time. They used to be re-split from the raw operand inside the builtin,
/// which is the second-parser shape this architecture exists to avoid -- and it
/// is why a chained program could not be represented at all: the validator saw
/// one command and the executor re-read the same string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substitution {
    pub pattern: String,
    pub replacement: String,
    pub global: bool,
    pub insensitive: bool,
}

/// One address: a line number, the last line, or a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SedAddress {
    Line(usize),
    /// `$`.
    Last,
    /// `/re/`, in BRE. The DIALECT is not incidental: `(` is a literal in a
    /// basic regular expression, so `/pub(crate) fn/` matches the text
    /// `pub(crate) fn`, and reading it as an extended one turns that into a
    /// group matching `pubcrate fn` -- which silently selects nothing. 18 of
    /// the weighted addresses in the corpus carry a bare `(`.
    Regex(String),
}

/// One `ADDR[,ADDR]ACTION` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SedClause {
    pub start: SedAddress,
    /// `None` is a single-address clause: it selects each record the address
    /// matches, and opens no range.
    pub end: Option<SedAddress>,
    pub action: SedAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SedAction {
    /// `p`, which requires `-n`.
    Print,
    /// `d`.
    Delete,
}

/// One `Np` or `N,Mp` selection clause, 1-based and inclusive, AS WRITTEN.
///
/// The endpoints are not normalised: a reversed clause keeps them, because the
/// reference does something specific with a reversed range that ordering away
/// would erase -- `sed -n '5,2p'` prints line 5 alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSpan {
    pub start: usize,
    pub end: usize,
}

impl LineSpan {
    /// The last line this clause reaches. A reversed clause ends where it
    /// began: the reference starts at `start`, finds the range already closed,
    /// and prints that one line.
    fn last(&self) -> usize {
        if self.end < self.start { self.start } else { self.end }
    }

    fn selects(&self, index: usize) -> bool {
        index >= self.start && index <= self.last()
    }
}

/// The `sed` program shapes Flint implements. Anything else is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SedProgram {
    /// `s<D>pattern<D>replacement<D>[gi]`, for ANY delimiter `D`.
    ///
    /// The delimiter is data, not syntax: the reference takes whatever
    /// character follows `s`, which is why `s|a|b|` and `s#a#b#` are the same
    /// command written to avoid escaping a path.
    Substitute(Substitution),
    /// `s/a/b/;s/c/d/` -- several `s` commands in one program, applied to the
    /// pattern space IN ORDER, each seeing what the previous one produced.
    Substitutions(Vec<Substitution>),
    /// `<N>p` — requires `-n`
    PrintLine(usize),
    /// `<N>,<M>p` — requires `-n`. G1, line-range selection: 2,731 of the
    /// 2,756 weighted occurrences of "select lines N through M" are this one
    /// form, across `sed` and `awk` together.
    ///
    /// `start` and `end` are 1-based and inclusive, exactly as written. They
    /// are NOT normalised here — a reversed range keeps its endpoints, because
    /// the reference does something specific with them that ordering away
    /// would erase (see the execution arm).
    LineRange { start: usize, end: usize },
    /// `N,Mp;N,Mp;...` -- S-MULTIRANGE. Several line-selection clauses in one
    /// program, in PROGRAM ORDER, which is not the same as sorted order and is
    /// not a union. See `render_line_selection` for why both of those matter.
    ///
    /// A single-clause program keeps its existing variant so its proof key and
    /// its certificate are untouched; this is only for programs that carry a
    /// separator.
    LineSelection(Vec<LineSpan>),
    /// `<N>d`
    DeleteLine(usize),
    /// S-RANGESEARCH. Clauses whose addresses may be REGEXES, and which are
    /// therefore stateful: `/start/,/end/p` does not know whether it is inside
    /// its range until the records stream past it.
    ///
    /// The numeric-only forms above keep their own variants, and their proof
    /// keys and certificates with them. This is the shape that arrives when an
    /// address cannot be decided from the line number alone.
    AddressedClauses(Vec<SedClause>),
    /// No expression operand at all; the builtin reports a failure.
    Missing,
}

pub fn validate_sed_argv(args: &[String]) -> Result<ValidatedSed, FlintError> {
    let in_place = sed_in_place(args);
    let normalized: Vec<String> = args
        .iter()
        .map(|arg| {
            if sed_in_place(std::slice::from_ref(arg)).is_some() {
                "-i".to_string()
            } else {
                arg.clone()
            }
        })
        .collect();
    reject_unknown_flags(
        "sed",
        &normalized,
        &["-n", "--quiet", "--silent", "-i", "--in-place"],
    )?;
    let values = operands(&normalized, &[]);
    if values.len() > 2 {
        return Err(FlintError::unsupported("sed with multiple files", 0));
    }
    let program = match values.first() {
        None => SedProgram::Missing,
        Some(expression) => classify_sed_program(expression, &normalized)?,
    };
    Ok(ValidatedSed { in_place, normalized, program })
}

/// The same classification `sed` performs before running, lifted out of the
/// execution path so a non-executing validator reaches the same verdict.
/// Whether `-n` suppresses auto-printing, which every `p` form depends on.
fn quiet(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "-n" || arg == "--quiet" || arg == "--silent")
}

/// The delimiter of an `s` command, if this is one.
///
/// The reference takes the character straight after `s`. A letter, a digit or
/// whitespace is not a delimiter -- `sed` would read those as a malformed
/// command -- and neither is a backslash or the command separator itself.
fn substitution_delimiter(expression: &str) -> Option<char> {
    let rest = expression.strip_prefix('s')?;
    let delimiter = rest.chars().next()?;
    let usable = !delimiter.is_alphanumeric()
        && !delimiter.is_whitespace()
        && delimiter != '\\'
        && delimiter != ';';
    usable.then_some(delimiter)
}

/// Parse ONE `s` command, and return what follows it.
///
/// The remainder is what makes a chain expressible: the flags end at the
/// command separator, not at the end of the string, so `s/a/b/g;s/c/d/` yields
/// the first command plus `s/c/d/` rather than a command with the nonsense
/// flag `;`.
fn parse_substitution(expression: &str) -> Result<(Substitution, String), FlintError> {
    let Some(delimiter) = substitution_delimiter(expression) else {
        return Err(FlintError::unsupported("this sed expression", 0));
    };
    let body = &expression[1 + delimiter.len_utf8()..];
    let mut fields: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                // An ESCAPED delimiter is a literal one. That is the whole
                // reason for choosing an unusual delimiter, so it has to
                // survive: `s|a\|b|X|` searches for the three characters
                // `a|b`, not for `a` or `b`.
                Some(next) if next == delimiter => current.push(delimiter),
                Some(next) => {
                    current.push('\\');
                    current.push(next);
                }
                None => current.push('\\'),
            }
        } else if ch == delimiter {
            fields.push(std::mem::take(&mut current));
            if fields.len() == 2 {
                break;
            }
        } else {
            current.push(ch);
        }
    }
    if fields.len() < 2 {
        return Err(FlintError::unsupported("this sed expression", 0));
    }
    let tail: String = chars.collect();
    let (flag_text, rest) = match tail.find(';') {
        Some(at) => (&tail[..at], tail[at + 1..].to_string()),
        None => (tail.as_str(), String::new()),
    };
    let mut global = false;
    let mut insensitive = false;
    for flag in flag_text.trim().chars() {
        match flag {
            'g' => global = true,
            'i' | 'I' => insensitive = true,
            other => {
                return Err(FlintError::unsupported(format!("sed s/// flag '{other}'"), 0))
            }
        }
    }
    Ok((
        Substitution {
            pattern: fields[0].clone(),
            replacement: fields[1].clone(),
            global,
            insensitive,
        },
        rest,
    ))
}

/// Split a program on the separators BETWEEN clauses, leaving the ones inside
/// a `/regex/` alone.
///
/// `sed '/^export { fitVerdict };$/d'` has a `;` in its ADDRESS, and a naive
/// `split(';')` cuts the regex in half and refuses a program the reference
/// runs. The numeric clauses could split naively because a line number cannot
/// contain a separator; an address can.
fn sed_clauses(expression: &str) -> Vec<String> {
    let chars: Vec<char> = expression.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut index = 0usize;
    let mut in_regex = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' && index + 1 < chars.len() {
            current.push(ch);
            current.push(chars[index + 1]);
            index += 2;
            continue;
        }
        if ch == '/' {
            in_regex = !in_regex;
            current.push(ch);
            index += 1;
            continue;
        }
        if ch == ';' && !in_regex {
            out.push(std::mem::take(&mut current));
            index += 1;
            continue;
        }
        current.push(ch);
        index += 1;
    }
    out.push(current);
    out.into_iter().map(|clause| clause.trim().to_string()).filter(|c| !c.is_empty()).collect()
}

/// One address, if the text starts with one, and what follows it.
///
/// Returns `None` for anything outside this bounded set -- a `+N` relative
/// offset, a `0,/re/` form, an address with a modifier -- rather than guessing.
fn parse_sed_address(text: &str) -> Option<(SedAddress, &str)> {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix('$') {
        return Some((SedAddress::Last, rest));
    }
    if text.starts_with('/') {
        // Scan to the closing delimiter, honouring `\/` as a literal slash.
        let bytes: Vec<char> = text.chars().collect();
        let mut index = 1usize;
        let mut body = String::new();
        while index < bytes.len() {
            if bytes[index] == '\\' && index + 1 < bytes.len() {
                if bytes[index + 1] == '/' {
                    body.push('/');
                } else {
                    body.push('\\');
                    body.push(bytes[index + 1]);
                }
                index += 2;
                continue;
            }
            if bytes[index] == '/' {
                index += 1;
                let consumed: usize = bytes[..index].iter().map(|c| c.len_utf8()).sum();
                return Some((SedAddress::Regex(body), &text[consumed..]));
            }
            body.push(bytes[index]);
            index += 1;
        }
        // An unterminated address is malformed, not an address.
        return None;
    }
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    // Line address 0 is an error outside the `0,/re/` form, which this subset
    // does not implement.
    let line = digits.parse::<usize>().ok().filter(|value| *value > 0)?;
    Some((SedAddress::Line(line), &text[digits.len()..]))
}

/// One `ADDR[,ADDR]ACTION` clause, when at least one address is a regex or `$`.
fn parse_sed_clause(clause: &str) -> Option<SedClause> {
    let (start, rest) = parse_sed_address(clause)?;
    let rest = rest.trim_start();
    let (end, rest) = match rest.strip_prefix(',') {
        Some(after) => {
            let (end, rest) = parse_sed_address(after)?;
            (Some(end), rest)
        }
        None => (None, rest),
    };
    let action = match rest.trim() {
        "p" => SedAction::Print,
        "d" => SedAction::Delete,
        _ => return None,
    };
    Some(SedClause { start, end, action })
}

/// A program whose clauses carry regex or `$` addresses.
///
/// Reached only after the numeric-only forms have declined, so every existing
/// shape keeps its own variant, its proof key and its certificate.
fn classify_sed_addressed(expression: &str, args: &[String]) -> Option<SedProgram> {
    let clauses = sed_clauses(expression);
    if clauses.is_empty() {
        return None;
    }
    let mut parsed = Vec::with_capacity(clauses.len());
    for clause in &clauses {
        parsed.push(parse_sed_clause(clause)?);
    }
    // At least one address must be one this variant exists for; a program of
    // purely numeric clauses belongs to `LineSelection`, which is certified.
    let addressed = parsed.iter().any(|clause| {
        let interesting = |address: &SedAddress| !matches!(address, SedAddress::Line(_));
        interesting(&clause.start) || clause.end.as_ref().is_some_and(interesting)
    });
    if !addressed {
        return None;
    }
    // `p` doubles every selected record without `-n`, exactly as the numeric
    // forms do, and that is the auto-print capability rather than this one.
    if parsed.iter().any(|clause| clause.action == SedAction::Print) && !quiet(args) {
        return None;
    }
    Some(SedProgram::AddressedClauses(parsed))
}

/// One selection clause: `Np` or `N,Mp`, with the reference's whitespace
/// tolerance. `Ok(None)` means "not a selection clause" -- the caller decides
/// whether that is a different supported form or a refusal.
///
/// Whitespace around the comma and before `p` is accepted because the
/// reference accepts it -- `1, 3p`, `1 ,3p` and `1,3 p` all select the same
/// lines -- not because the corpus asked for it.
fn parse_selection_clause(clause: &str) -> Result<Option<LineSpan>, FlintError> {
    let clause = clause.trim();
    let Some(body) = clause.strip_suffix('p') else { return Ok(None) };
    let (start_text, end_text) = match body.split_once(',') {
        Some((left, right)) => (left, right),
        // `Np` is the one-line span, not a separate shape.
        None => (body, body),
    };
    // Rust's integer parser accepts a leading `+`, and sed's `N,+M` means
    // something ELSE -- M lines PAST N, not up to line M. Left unguarded,
    // `2,+6p` silently became `2,6p`: a valid-looking answer to a question
    // that was not asked. Only bare digits are a line address here.
    let digits = |value: &str| {
        let value = value.trim();
        (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse::<usize>().ok())
            .flatten()
    };
    let (Some(start), Some(end)) = (digits(start_text), digits(end_text)) else {
        return Ok(None);
    };
    // Line address 0 is an ERROR in the reference outside the `0,/regex/`
    // form, so it is refused rather than quietly treated as 1. A malformed
    // variant that runs is worse than one that is declined.
    if start == 0 || end == 0 {
        return Err(FlintError::unsupported("sed line address 0", 0));
    }
    Ok(Some(LineSpan { start, end }))
}

fn classify_sed_program(expression: &str, args: &[String]) -> Result<SedProgram, FlintError> {
    // A leading separator is accepted by the reference, so it is stripped
    // before the shape is decided rather than making `;s/a/b/` a different
    // program from `s/a/b/`.
    let leading_trimmed = expression.trim_start().trim_start_matches(';').trim_start();
    if substitution_delimiter(leading_trimmed).is_some() {
        // The whole program is a chain of `s` commands or it is not this shape
        // at all. A program that MIXES selection and substitution is refused:
        // the reference runs the commands in order against each line, so
        // `sed -n '1,2p;s/a/X/'` prints the line BEFORE substituting it, and
        // that interaction is a separate capability rather than a detail.
        let mut remainder = leading_trimmed.to_string();
        let mut commands = Vec::new();
        loop {
            let (command, rest) = parse_substitution(&remainder)?;
            commands.push(command);
            remainder = rest.trim_start().to_string();
            if remainder.is_empty() {
                break;
            }
            // A leading, trailing or doubled separator is accepted by the
            // reference, so an empty command between separators is skipped
            // rather than refused. Measured.
            if remainder.starts_with(';') {
                remainder = remainder[1..].trim_start().to_string();
                if remainder.is_empty() {
                    break;
                }
            }
        }
        return Ok(if commands.len() == 1 {
            SedProgram::Substitute(commands.remove(0))
        } else {
            SedProgram::Substitutions(commands)
        });
    }
    // FLINT-SED-003. `Np` used to parse its own address and never checked for
    // zero, so `sed -n '0p'` printed line 1 -- `saturating_sub(1)` turned the
    // invalid address into a valid index. The reference calls it an error.
    // Both single-clause forms now read the same clause parser the
    // multi-clause path reads, so there is ONE answer to what an address means.
    if !expression.contains(';') {
        if let Some(span) = parse_selection_clause(expression)? {
            if !quiet(args) {
                // Without `-n` the reference auto-prints AND `p` prints, so
                // every selected line appears twice. That is a different
                // capability, and guessing it here would be inventing output.
                return Err(FlintError::unsupported(
                    "sed N,Mp without -n (the reference prints matched lines twice)",
                    0,
                ));
            }
            // The variant still records which SPELLING was used, so the two
            // keep their distinct proof keys and their existing certificates.
            return Ok(if expression.contains(',') {
                SedProgram::LineRange { start: span.start, end: span.end }
            } else {
                SedProgram::PrintLine(span.start)
            });
        }
    }
    if let Some(line) = expression.strip_suffix('d').and_then(|v| v.parse::<usize>().ok()) {
        // Same address rule, same reason: `sed '0d'` is an error in the
        // reference, and deleting nothing while reporting success is the kind
        // of quiet wrong answer this whole exercise exists to remove.
        if line == 0 {
            return Err(FlintError::unsupported("sed line address 0", 0));
        }
        return Ok(SedProgram::DeleteLine(line));
    }
    // S-MULTIRANGE. Reached only when the single-clause forms above did not
    // match, so every existing form keeps its exact interpretation and its
    // proof key. `s/.../.../` is handled at the top of this function and never
    // arrives here, which is what makes splitting on a bare `;` safe: a
    // separator inside a substitution cannot reach this point.
    if expression.contains(';') {
        // Empty clauses are SKIPPED, not errors: the reference accepts a
        // leading, trailing and doubled separator. Measured.
        let clauses = sed_clauses(expression);
        if clauses.len() > 1 || (clauses.len() == 1 && expression.trim() != clauses[0]) {
            let mut spans = Vec::with_capacity(clauses.len());
            let mut numeric = true;
            for clause in &clauses {
                match parse_selection_clause(clause)? {
                    Some(span) => spans.push(span),
                    // Not a numeric clause. FALL THROUGH rather than refusing
                    // here: the addressed parser below reads regex and `$`
                    // addresses, and claiming the program at this point would
                    // hide it. A clause that no parser can read is still
                    // refused, at the end, where that is the honest answer.
                    None => {
                        numeric = false;
                        break;
                    }
                }
            }
            if numeric {
                if spans.is_empty() {
                    return Err(FlintError::unsupported("this sed expression", 0));
                }
                if !quiet(args) {
                // Without `-n` the reference auto-prints AND every `p` prints,
                // so a selected line appears once per clause that selects it
                // PLUS once from auto-print. That is the auto-print
                // capability, not this one, and guessing it here would be
                // inventing output. Observed demand for it is zero: all 108
                // weighted multi-clause invocations pass -n.
                    return Err(FlintError::unsupported(
                        "sed multi-clause selection without -n (the reference also auto-prints)",
                        0,
                    ));
                }
                return Ok(SedProgram::LineSelection(spans));
            }
        }
    }
    // S-RANGESEARCH, last: only what the numeric forms could not read.
    if let Some(addressed) = classify_sed_addressed(expression, args) {
        return Ok(addressed);
    }
    Err(FlintError::unsupported("this sed expression", 0))
}

pub(super) fn sed_in_place_suffix(args: &[String]) -> Option<Option<String>> {
    // Reads the validated interpretation rather than re-deriving it, so the
    // effect declaration and the builtin can never disagree about whether a
    // write is coming.
    validate_sed_argv(args).ok().and_then(|v| v.in_place)
}

fn sed_in_place(args: &[String]) -> Option<Option<String>> {
    for arg in args {
        if arg == "-i" || arg == "--in-place" {
            return Some(None);
        }
        if let Some(suffix) = arg.strip_prefix("--in-place=") {
            return Some(Some(suffix.to_string()));
        }
        if let Some(suffix) = arg.strip_prefix("-i") {
            if !suffix.is_empty() && !suffix.starts_with('-') {
                return Some(Some(suffix.to_string()));
            }
        }
    }
    None
}

/// Where a `sed` run's output goes: stdout, or back into the file under `-i`.
///
/// One funnel for all three supported expressions so a new expression cannot be
/// added that honours `-i` in the substitution path and forgets it elsewhere —
/// which is the shape of the bug this repair exists to fix.
fn sed_emit(
    rendered: Vec<u8>,
    in_place: &Option<Option<String>>,
    values: &[&str],
    original: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let Some(suffix) = in_place else {
        return Ok(CommandResult::success(rendered));
    };
    let target = resolve_path(context.cwd, values[1]);
    if let Some(suffix) = suffix {
        let mut backup = target.clone().into_os_string();
        backup.push(suffix);
        context.io.write(&PathBuf::from(backup), original, false)?;
    }
    context.io.write(&target, &rendered, false)?;
    Ok(CommandResult::success(Vec::new()))
}

// Sed pattern space is LF-delimited. A CR preceding LF is data, not
// part of the delimiter: only an explicit program may remove it.
// This also preserves CR in untouched records and in addressed output.
fn sed_records(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    byte_records(text)
}

fn sed(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    // FLINT-SED-001. `-i` used to be skipped by `operands` and read nowhere
    // else, so `sed -i 's/x/y/' f` computed the substitution, wrote it to
    // *stdout*, left `f` exactly as it was, and exited 0.
    //
    // Dispatch consumes the validated interpretation rather than re-deriving
    // it. The program shape, the in-place suffix and the normalised argv are
    // decided once, in `validate_sed_argv`, and the effect declaration and the
    // capability census read that same value. Re-parsing here is what let a
    // non-executing validator report `sed -n '1,80p'` as accepted while
    // execution refused it.
    let ValidatedSed { in_place, normalized, program } = validate_sed_argv(args)?;
    let values = operands(&normalized, &[]);
    if matches!(program, SedProgram::Missing) {
        return Ok(CommandResult::failure("sed: missing expression
"));
    }
    // In-place editing needs a file to edit. GNU errors here rather than
    // silently reading stdin and discarding the result.
    if in_place.is_some() && values.len() < 2 {
        return Ok(CommandResult::failure("sed: -i requires a file operand
"));
    }
    let input = match read_one_input(values.get(1).copied(), stdin, context)? {
        InputRead::Bytes(bytes) => bytes,
        InputRead::Failed { name, failure } => {
            if in_place.is_some() && matches!(failure, OperandFailure::IsDirectory) {
                let mut result=CommandResult::failure(format!("sed: couldn't edit {name}: not a regular file\n"));
                result.status=4;
                return Ok(result);
            }
            return Ok(operand_failure("sed", &name, &failure))
        }
    };
    let text = input.as_slice();

    let rendered = match program {
        SedProgram::Missing => unreachable!("handled above"),
        SedProgram::Substitute(ref command) => {
            apply_substitutions(&text, std::slice::from_ref(command))?
        }
        SedProgram::Substitutions(ref commands) => apply_substitutions(&text, commands)?,
        // Every selection form renders through one function, so a `p` cannot
        // mean one thing alone and another beside a second clause.
        SedProgram::PrintLine(line_number) => render_line_selection(
            &text,
            &[LineSpan { start: line_number, end: line_number }],
        ),
        SedProgram::LineSelection(ref spans) => render_line_selection(&text, spans),
        SedProgram::LineRange { start, end } => {
            render_line_selection(&text, &[LineSpan { start, end }])
        }
        SedProgram::AddressedClauses(ref clauses) => render_addressed(&text, clauses)?,
        SedProgram::DeleteLine(line_number) => {
            let lines: Vec<&[u8]> = sed_records(&text).collect();
            let kept = lines.iter().enumerate()
                .filter_map(|(index, line)| (index + 1 != line_number).then_some((index + 1, *line)))
                .collect::<Vec<_>>();
            render_emissions(&kept, lines.len(), !text.is_empty() && !text.ends_with(b"\n"))
        }
    };
    sed_emit(rendered, &in_place, &values, &input, context)
}

/// Apply every `s` command to each line, IN ORDER, each seeing what the one
/// before it produced.
///
/// That sequencing is the whole content of a chain and it is observable:
///
///   printf 'alpha' | sed 's/a/1/g;s/1/2/'   ->  2lph1
///
/// The first command replaced every `a`; the second then replaced the FIRST
/// `1` -- of the text the first command had already rewritten. Running the
/// commands against the ORIGINAL line instead would answer `1lph1`.
fn apply_substitutions(text: &[u8], commands: &[Substitution]) -> Result<Vec<u8>, FlintError> {
    let compiled = commands
        .iter()
        .map(|command| {
            let pattern = regex::bytes::RegexBuilder::new(&bre_to_regex(&command.pattern)?)
                .case_insensitive(command.insensitive)
                .build()
                .map_err(|error| {
                    FlintError::runtime(
                        FlintErrorCode::ExecutionFailed,
                        format!("sed: invalid expression: {error}"),
                    )
                })?;
            Ok((pattern, bre_replacement(&command.replacement), command.global))
        })
        .collect::<Result<Vec<_>, FlintError>>()?;
    let mut output=Vec::new();
    for (index,line) in sed_records(text).enumerate() {
        if index>0 {output.push(b'\n');}
        let mut space=line.to_vec();
        for (pattern,replacement,global) in &compiled {
            space=if *global {
                pattern.replace_all(&space,replacement.as_bytes()).into_owned()
            } else {
                pattern.replace(&space,replacement.as_bytes()).into_owned()
            };
        }
        output.extend_from_slice(&space);
    }
    if text.ends_with(b"\n") {output.push(b'\n');}
    Ok(output)
}

/// A clause with its regex compiled, and its RANGE STATE.
///
/// The state is the whole difficulty. `/start/,/end/p` cannot be answered from
/// the record in front of it: whether a line is selected depends on whether an
/// earlier record opened the range and no later one closed it. Approximating
/// this as an independent per-line predicate produces output that looks
/// plausible on a file with one block and is wrong on a file with two.
struct SedMatcher {
    start: SedTest,
    end: Option<SedTest>,
    action: SedAction,
    /// Whether this clause is currently inside its range.
    active: bool,
}

enum SedTest {
    Line(usize),
    Last,
    Regex(regex::bytes::Regex),
}

impl SedTest {
    fn compile(address: &SedAddress) -> Result<Self, FlintError> {
        Ok(match address {
            SedAddress::Line(line) => SedTest::Line(*line),
            SedAddress::Last => SedTest::Last,
            // BRE, through the same translator the substitution path uses.
            // `sed` addresses are basic regular expressions and `grep -E`'s
            // are not; reusing the extended reading here would turn every
            // literal `(` in the corpus into a group.
            SedAddress::Regex(pattern) => SedTest::Regex(
                regex::bytes::Regex::new(&bre_to_regex(pattern)?).map_err(|error| {
                    FlintError::runtime(
                        FlintErrorCode::ExecutionFailed,
                        format!("sed: invalid address: {error}"),
                    )
                })?,
            ),
        })
    }

    fn matches(&self, line: &[u8], number: usize, total: usize) -> bool {
        match self {
            SedTest::Line(target) => number == *target,
            SedTest::Last => number == total,
            SedTest::Regex(pattern) => pattern.is_match(line),
        }
    }
}

/// Run addressed clauses over the input, streaming.
///
/// Each clause carries its OWN range state, so two clauses over the same
/// pattern open and close independently -- and a record both select is emitted
/// twice, which is the same rule the numeric selection clauses follow and is
/// measured, not assumed:
///
///   sed -n '/START/,/END/p;/START/,/END/p'  ->  every line of every block
///                                               printed TWICE
fn render_addressed(text: &[u8], clauses: &[SedClause]) -> Result<Vec<u8>, FlintError> {
    let lines: Vec<&[u8]> = sed_records(text).collect();
    let total = lines.len();
    let final_line_unterminated = !text.is_empty() && !text.ends_with(b"\n");

    let mut matchers: Vec<SedMatcher> = Vec::with_capacity(clauses.len());
    for clause in clauses {
        matchers.push(SedMatcher {
            start: SedTest::compile(&clause.start)?,
            end: clause.end.as_ref().map(SedTest::compile).transpose()?,
            action: clause.action,
            active: false,
        });
    }

    // `d` prints what it does NOT select, so the two actions are one pass with
    // opposite senses rather than two implementations.
    let deleting = matchers.iter().any(|matcher| matcher.action == SedAction::Delete);
    let mut emitted: Vec<(usize, &[u8])> = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        let mut selected_by = 0usize;
        for matcher in matchers.iter_mut() {
            if matcher.active {
                // Inside a range: this record is selected, and the END address
                // is tested against it.
                selected_by += 1;
                if matcher
                    .end
                    .as_ref()
                    .is_some_and(|end| end.matches(line, number, total))
                {
                    matcher.active = false;
                }
                continue;
            }
            if !matcher.start.matches(line, number, total) {
                continue;
            }
            selected_by += 1;
            let Some(end) = matcher.end.as_ref() else {
                // A single address selects this record and opens nothing.
                continue;
            };
            match end {
                // A LINE end already passed makes the range exactly one record
                // long: `sed -n '/START/,5p'` on a START at line 7 prints line
                // 7 alone. Measured -- the same rule a reversed numeric range
                // follows.
                SedTest::Line(target) if *target <= number => {}
                // Otherwise the range opens and the end is tested from the NEXT
                // record onward: `/BOTH/,/BOTH/p` does not close on the record
                // that opened it.
                _ => matcher.active = true,
            }
        }
        let keep = if deleting { selected_by == 0 } else { selected_by > 0 };
        if !keep {
            continue;
        }
        // A deleted-sense pass emits each surviving record once; a printing one
        // emits it once per clause that selected it.
        let copies = if deleting { 1 } else { selected_by };
        for _ in 0..copies {
            emitted.push((number, line));
        }
    }

    Ok(render_emissions(&emitted, total, final_line_unterminated))
}

/// Every `p` a line-selection program emits, in the order the reference emits
/// them.
///
/// THE OUTER LOOP IS THE INPUT, NOT THE PROGRAM. `sed` streams: it reads a
/// line, runs the whole program against it, then reads the next. Two
/// consequences, both measured against the reference and both wrong under the
/// obvious implementation:
///
///   OUTPUT IS IN LINE ORDER, NOT PROGRAM ORDER
///     sed -n '7,8p;2,3p'   ->  L2 L3 L7 L8
///
///   IT IS NOT A UNION. A line is emitted ONCE PER CLAUSE THAT SELECTS IT
///     sed -n '2,5p;4,7p'   ->  L2 L3 L4 L4 L5 L5 L6 L7
///     sed -n '3p;3p'       ->  L3 L3
///
/// So the clauses are neither sorted nor merged, and duplicates are the
/// contract rather than a bug to deduplicate away.
///
/// THE TERMINATOR belongs to the OUTPUT, not to the line. Only the final input
/// line can lack a newline, and the reference drops the terminator on the LAST
/// THING IT WRITES rather than on every copy of that line:
///
///   printf 'a\nb\nc' | sed -n '3p;3p'   ->  c\nc     (3 bytes)
///   printf 'a\nb\nc' | sed -n '1,2p'    ->  a\nb\n   (4 bytes)
///
/// Measured with `od -c`, because `$( )` strips exactly the byte in question.
fn render_line_selection(text: &[u8], spans: &[LineSpan]) -> Vec<u8> {
    let lines: Vec<&[u8]> = sed_records(text).collect();
    let final_line_unterminated = !text.is_empty() && !text.ends_with(b"\n");
    let mut emitted: Vec<(usize, &[u8])> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        for span in spans {
            if span.selects(number) {
                emitted.push((number, line));
            }
        }
    }
    render_emissions(&emitted, lines.len(), final_line_unterminated)
}

/// Write the emissions, dropping the final newline exactly when the reference
/// does.
///
/// The terminator belongs to the OUTPUT, not to the line: only the LAST thing
/// written loses it, and only when that thing came from an input line that had
/// none. `printf 'a\nb\nc' | sed -n '3p;3p'` answers `c\nc`, so the same
/// record keeps its newline on the first copy and loses it on the second.
fn render_emissions(
    emitted: &[(usize, &[u8])],
    total: usize,
    final_line_unterminated: bool,
) -> Vec<u8> {
    let mut output = Vec::new();
    for (position, (number, line)) in emitted.iter().enumerate() {
        output.extend_from_slice(line);
        let last_emission = position + 1 == emitted.len();
        if !(last_emission && *number == total && final_line_unterminated) {
            output.push(b'\n');
        }
    }
    output
}

/// The validated `awk` interpretation Flint will execute: numeric line ranges;
/// stateless per-record patterns and print actions; or stateful rule lists with
/// BEGIN/END phases, scalar variables, arithmetic, comparisons, and printing.
/// Programs outside those parsed shapes are refused rather than approximated.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedAwk {
    pub separator: Option<String>,
    pub files: Vec<String>,
    /// Which supported program shape this is.
    ///
    /// G1. `awk` had no program representation at all: `awk_program_supported`
    /// returned `Ok(())` and the executor then re-parsed the program looking
    /// for a `$` and a `/regex/`. Adding the range form as another execution
    /// branch would have deepened exactly that split, so the shape is decided
    /// once, here, and dispatch reads it.
    pub program: AwkProgram,
}

/// The `awk` program shapes Flint implements.
// `AwkValue::Number` carries an f64, which has no total equality, so the
// program tree is comparable but not `Eq`.
#[derive(Debug, Clone, PartialEq)]
pub enum AwkProgram {
    /// A line-range selection with the default print action. G1:
    ///
    ///   NR>=N && NR<=M      NR==N       NR>N        NR<N
    ///
    /// all reduce to "emit lines `start..=end`", with `end: None` meaning to
    /// end of input. This is the SAME capability `sed -n 'N,Mp'` serves, and
    /// deliberately NOT the same code: `awk` terminates every record with ORS
    /// while `sed` preserves an unterminated final line, and forcing one
    /// implementation on both would have to special-case that difference back
    /// apart. The capability is shared at the user's level, not at this one.
    LineRange { start: usize, end: Option<usize> },
    /// A stateless per-record program: a boolean PATTERN and a print ACTION,
    /// both parsed.
    ///
    /// This is the batch boundary. Everything here can be answered by looking
    /// at ONE record -- nothing survives to the next one -- which is what
    /// separates it from `{t+=$2} END {print t}`, where a variable and a second
    /// execution phase are the whole point. That is a different execution
    /// model, not a bigger pattern language, and it is a separate capability.
    Select { pattern: AwkPattern, action: AwkAction },
    /// A program that CARRIES STATE across records: a list of rules, scalar
    /// variables that survive between them, and a phase that runs after the
    /// input ends.
    ///
    /// The unifying primitive is the RULE LIST. `END` is not a special case
    /// bolted on -- it is a rule whose pattern fires once, after the last
    /// record, and `{...} END {...}` is two rules. `Select` is the same thing
    /// with exactly one rule and no variables, kept separate so its proof key
    /// and its certificate are untouched.
    Rules(Vec<AwkRule>),
    /// No program operand at all.
    Missing,
}

/// One `pattern { action }` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct AwkRule {
    pub pattern: AwkRulePattern,
    /// An empty list is the default action: print the record.
    pub statements: Vec<AwkStatement>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AwkRulePattern {
    Begin,
    End,
    /// Every record, or the ones a Batch A pattern selects.
    Record(AwkPattern),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AwkStatement {
    /// `print` or `print $0`.
    PrintRecord,
    /// `print a, b` -- one expression per comma group, joined by OFS.
    Print(Vec<AwkExpr>),
    /// `v = e`, and the compound forms `v += e` and friends.
    Assign { name: String, op: Option<AwkArith>, value: AwkExpr },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwkArith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

/// A value-producing expression.
///
/// CONCATENATION BINDS LOOSER THAN ARITHMETIC, which is the rule an
/// implementation gets wrong, because juxtaposition has no operator to give it
/// away:
///
///   print "x" 1+2                ->  x3
///   print "   net: " a-d         ->     net: 48
///
/// So each operand of a concatenation is a whole additive expression, and
/// `Concat` sits ABOVE `Binary` rather than beside it.
#[derive(Debug, Clone, PartialEq)]
pub enum AwkExpr {
    /// A field, a built-in, a literal -- the same leaves the stateless batch
    /// already reads.
    Value(AwkValue),
    /// A scalar variable. Unset is BOTH the empty string and zero, and which
    /// one it is depends on how it is used.
    Variable(String),
    Binary { left: Box<AwkExpr>, op: AwkArith, right: Box<AwkExpr> },
    Concat(Vec<AwkExpr>),
    Negate(Box<AwkExpr>),
}

/// One thing a pattern or a print item can name.
///
/// `Text` is a QUOTED string and `Field` is not, and the difference decides how
/// a comparison is made: the reference compares two numeric-looking unquoted
/// values numerically and everything else as strings, so `$1 == 10` and
/// `$1 == "10"` are different questions.
#[derive(Debug, Clone, PartialEq)]
pub enum AwkValue {
    /// `$0` is the whole record; `$1` and up are fields.
    Field(usize),
    /// `$NF`, the last field.
    LastField,
    RecordNumber,
    FileRecordNumber,
    FieldCount,
    /// `length`, bare: the length of the record.
    RecordLength,
    FileName,
    Number(f64),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwkCompare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AwkPattern {
    /// No pattern: every record is selected.
    Always,
    Match { pattern: String, negated: bool },
    Compare { left: AwkValue, op: AwkCompare, right: AwkValue },
    And(Box<AwkPattern>, Box<AwkPattern>),
    Or(Box<AwkPattern>, Box<AwkPattern>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AwkAction {
    /// `print`, `print $0`, or no action at all.
    PrintRecord,
    /// `print` with an item list. The OUTER list is the comma-separated groups,
    /// joined by OFS; the INNER list is juxtaposition, joined by nothing:
    ///
    ///   print $1, $2      ->  alpha 12
    ///   print $1 $2       ->  alpha12
    ///   print NR": "$0    ->  1: alpha 12 x
    ///
    /// Two separate rules that look like one until they disagree, so they are
    /// two levels rather than one flag.
    Print(Vec<Vec<AwkValue>>),
}

/// Split a program into its PATTERN and its ACTION.
///
/// The action is the trailing `{...}`, and finding it means scanning rather
/// than searching: a `{` can sit inside a `/regex/` or a "string", and
/// `program.find('{')` cuts `/^[ \t]+{/` in half. Returns `None` when the
/// braces do not balance, which is a malformed program rather than a pattern.
fn awk_split_action(program: &str) -> Option<(&str, Option<&str>)> {
    let bytes: Vec<char> = program.chars().collect();
    let mut index = 0usize;
    let mut byte = 0usize;
    while index < bytes.len() {
        let ch = bytes[index];
        match ch {
            '\\' => {
                index += 2;
                byte += bytes.get(index - 2).map_or(0, |c| c.len_utf8())
                    + bytes.get(index - 1).map_or(0, |c| c.len_utf8());
                continue;
            }
            '/' | '"' => {
                // Skip the literal whole.
                let open = ch;
                let start = index;
                index += 1;
                byte += open.len_utf8();
                while index < bytes.len() {
                    if bytes[index] == '\\' {
                        byte += bytes[index].len_utf8()
                            + bytes.get(index + 1).map_or(0, |c| c.len_utf8());
                        index += 2;
                        continue;
                    }
                    byte += bytes[index].len_utf8();
                    index += 1;
                    if bytes[index - 1] == open {
                        break;
                    }
                }
                if index >= bytes.len() && bytes.get(start) == Some(&open) && index == bytes.len() {
                    // An unterminated literal: let the caller refuse it.
                }
                continue;
            }
            '{' => {
                let pattern = &program[..byte];
                let rest = &program[byte..];
                let closed = rest.strip_prefix('{')?.strip_suffix('}')?;
                if closed.contains('}') {
                    // More than one block, or a `}` inside: not this subset.
                    return None;
                }
                return Some((pattern.trim(), Some(closed.trim())));
            }
            _ => {
                byte += ch.len_utf8();
                index += 1;
            }
        }
    }
    Some((program.trim(), None))
}

/// One operand: a field, a built-in variable, a number, or a quoted string.
fn awk_value(token: &str) -> Option<AwkValue> {
    let token = token.trim();
    if let Some(rest) = token.strip_prefix('$') {
        let rest = rest.trim();
        if rest == "NF" {
            return Some(AwkValue::LastField);
        }
        return rest.parse::<usize>().ok().map(AwkValue::Field);
    }
    if let Some(body) = token.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        // Only the escapes the reference gives meaning to inside a string.
        return Some(AwkValue::Text(
            body.replace("\\t", "\t").replace("\\n", "\n").replace("\\\"", "\""),
        ));
    }
    match token {
        "NR" => return Some(AwkValue::RecordNumber),
        "FNR" => return Some(AwkValue::FileRecordNumber),
        "NF" => return Some(AwkValue::FieldCount),
        "length" => return Some(AwkValue::RecordLength),
        "FILENAME" => return Some(AwkValue::FileName),
        _ => {}
    }
    token.parse::<f64>().ok().map(AwkValue::Number)
}

/// Where each top-level occurrence of `needle` sits, in a PATTERN: outside
/// every regex and string literal. Used to split on `||`, `&&` and `,` without
/// cutting a literal that contains one.
fn awk_top_level(text: &str, needle: &str) -> Vec<usize> {
    awk_scan(text, needle, true)
}

/// The same, in an EXPRESSION, where `/` is DIVISION rather than the start of a
/// regex.
///
/// One scanner cannot be right in both places: reading `a/3` with regex rules
/// swallows `/3` as a literal, so the division disappears and `print a/3` is
/// refused as unparseable. Which meaning `/` has is a property of the position,
/// so the position tells the scanner.
fn awk_top_level_expr(text: &str, needle: &str) -> Vec<usize> {
    awk_scan(text, needle, false)
}

fn awk_scan(text: &str, needle: &str, regex_literals: bool) -> Vec<usize> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    let mut byte = 0usize;
    let mut depth = 0i32;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            byte += ch.len_utf8() + chars.get(index + 1).map_or(0, |c| c.len_utf8());
            index += 2;
            continue;
        }
        if ch == '"' || (ch == '/' && regex_literals) {
            let open = ch;
            byte += ch.len_utf8();
            index += 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    byte += chars[index].len_utf8()
                        + chars.get(index + 1).map_or(0, |c| c.len_utf8());
                    index += 2;
                    continue;
                }
                let here = chars[index];
                byte += here.len_utf8();
                index += 1;
                if here == open {
                    break;
                }
            }
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        }
        if depth == 0 && text[byte..].starts_with(needle) {
            out.push(byte);
            byte += needle.len();
            index += needle.chars().count();
            continue;
        }
        byte += ch.len_utf8();
        index += 1;
    }
    out
}

/// `or := and ( "||" and )*`
fn awk_pattern(text: &str) -> Option<AwkPattern> {
    let text = text.trim();
    if text.is_empty() {
        return Some(AwkPattern::Always);
    }
    // A wholly parenthesised pattern: unwrap and retry, but only when the
    // opening paren closes at the very end -- `(a) && (b)` must not lose its
    // operator.
    if text.starts_with('(') && text.ends_with(')') && awk_top_level(&text[1..text.len() - 1], "(").is_empty()
    {
        if let Some(inner) = awk_pattern(&text[1..text.len() - 1]) {
            return Some(inner);
        }
    }
    if let Some(at) = awk_top_level(text, "||").first() {
        let left = awk_pattern(&text[..*at])?;
        let right = awk_pattern(&text[at + 2..])?;
        return Some(AwkPattern::Or(Box::new(left), Box::new(right)));
    }
    if let Some(at) = awk_top_level(text, "&&").first() {
        let left = awk_pattern(&text[..*at])?;
        let right = awk_pattern(&text[at + 2..])?;
        return Some(AwkPattern::And(Box::new(left), Box::new(right)));
    }
    awk_primary(text)
}

fn awk_primary(text: &str) -> Option<AwkPattern> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('!') {
        let rest = rest.trim();
        // Only `!/regex/` is in this subset. Negating a comparison has no
        // observed demand and its truthiness rules are a different question.
        let body = rest.strip_prefix('/')?.strip_suffix('/')?;
        return Some(AwkPattern::Match { pattern: body.to_string(), negated: true });
    }
    if text.starts_with('(') && text.ends_with(')') {
        return awk_pattern(&text[1..text.len() - 1]);
    }
    if let Some(body) = text.strip_prefix('/').and_then(|v| v.strip_suffix('/')) {
        // A `/a/,/b/` RANGE is stateful -- it stays open across records -- so
        // it is not this subset and must not be read as one regex containing a
        // comma.
        if awk_top_level(text, ",").is_empty() {
            return Some(AwkPattern::Match { pattern: body.to_string(), negated: false });
        }
        return None;
    }
    for (token, op) in [
        ("==", AwkCompare::Eq),
        ("!=", AwkCompare::Ne),
        ("<=", AwkCompare::Le),
        (">=", AwkCompare::Ge),
        ("<", AwkCompare::Lt),
        (">", AwkCompare::Gt),
    ] {
        if let Some(at) = awk_top_level(text, token).first() {
            let left = awk_value(&text[..*at])?;
            let right = awk_value(&text[at + token.len()..])?;
            return Some(AwkPattern::Compare { left, op, right });
        }
    }
    None
}

/// `print` with an item list, or nothing.
fn awk_action(action: Option<&str>) -> Option<AwkAction> {
    let Some(action) = action else { return Some(AwkAction::PrintRecord) };
    let action = action.trim();
    if action == "print" || action == "print $0" {
        return Some(AwkAction::PrintRecord);
    }
    let arguments = action
        .strip_prefix("print")
        .filter(|rest| rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace()))?
        .trim();
    if arguments.is_empty() {
        return Some(AwkAction::PrintRecord);
    }
    let mut groups = Vec::new();
    let commas = awk_top_level(arguments, ",");
    let mut start = 0usize;
    let mut pieces: Vec<&str> = Vec::new();
    for at in &commas {
        pieces.push(&arguments[start..*at]);
        start = at + 1;
    }
    pieces.push(&arguments[start..]);
    for piece in pieces {
        let items = awk_concat_items(piece)?;
        if items.is_empty() {
            return None;
        }
        groups.push(items);
    }
    Some(AwkAction::Print(groups))
}

/// One comma group: adjacent items concatenate, so they are lexed rather than
/// split on a separator that is not there.
fn awk_concat_items(text: &str) -> Option<Vec<AwkValue>> {
    let chars: Vec<char> = text.chars().collect();
    let mut items = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        if ch == '"' {
            let start = index;
            index += 1;
            while index < chars.len() && chars[index] != '"' {
                if chars[index] == '\\' {
                    index += 1;
                }
                index += 1;
            }
            if index >= chars.len() {
                return None;
            }
            index += 1;
            items.push(awk_value(&chars[start..index].iter().collect::<String>())?);
            continue;
        }
        let start = index;
        if ch == '$' {
            index += 1;
        }
        while index < chars.len()
            && (chars[index].is_alphanumeric() || chars[index] == '_' || chars[index] == '.')
        {
            index += 1;
        }
        if index == start {
            return None;
        }
        items.push(awk_value(&chars[start..index].iter().collect::<String>())?);
    }
    Some(items)
}

/// The whole stateless program: pattern, action, or both.
fn awk_select(program: &str) -> Option<AwkProgram> {
    let (pattern_text, action_text) = awk_split_action(program)?;
    let pattern = awk_pattern(pattern_text)?;
    let action = awk_action(action_text)?;
    Some(AwkProgram::Select { pattern, action })
}

/// Split a program into its top-level `pattern { action }` rules.
///
/// The braces are counted rather than searched for, and a `{` inside a regex
/// or a string does not open a block -- `/^[ \t]+{/` would otherwise split a
/// program in half.
fn awk_rule_texts(program: &str) -> Option<Vec<(String, Option<String>)>> {
    let chars: Vec<char> = program.chars().collect();
    let mut rules = Vec::new();
    let mut pattern = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '/' || ch == '"' {
            let open = ch;
            pattern.push(ch);
            index += 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    pattern.push(chars[index]);
                    if let Some(next) = chars.get(index + 1) {
                        pattern.push(*next);
                    }
                    index += 2;
                    continue;
                }
                let here = chars[index];
                pattern.push(here);
                index += 1;
                if here == open {
                    break;
                }
            }
            continue;
        }
        if ch == '{' {
            let mut depth = 0i32;
            let mut action = String::new();
            while index < chars.len() {
                let here = chars[index];
                // Only STRINGS are skipped here, not regexes. Inside an action
                // `/` is DIVISION, and treating it as a delimiter made
                // `{print 6/3}` swallow `/3}` and never balance its braces. A
                // regex in an action position belongs to `gsub` and friends,
                // which this subset refuses anyway.
                if here == '"' {
                    let open = here;
                    action.push(here);
                    index += 1;
                    while index < chars.len() {
                        if chars[index] == '\\' {
                            action.push(chars[index]);
                            if let Some(next) = chars.get(index + 1) {
                                action.push(*next);
                            }
                            index += 2;
                            continue;
                        }
                        let inner = chars[index];
                        action.push(inner);
                        index += 1;
                        if inner == open {
                            break;
                        }
                    }
                    continue;
                }
                if here == '{' {
                    depth += 1;
                } else if here == '}' {
                    depth -= 1;
                }
                action.push(here);
                index += 1;
                if depth == 0 {
                    break;
                }
            }
            if depth != 0 {
                return None;
            }
            let body = action.strip_prefix('{')?.strip_suffix('}')?.trim().to_string();
            rules.push((std::mem::take(&mut pattern).trim().to_string(), Some(body)));
            continue;
        }
        // A `;` between rules separates them, and so does nothing at all.
        if ch == ';' && pattern.trim().is_empty() {
            index += 1;
            continue;
        }
        pattern.push(ch);
        index += 1;
    }
    let trailing = pattern.trim().to_string();
    if !trailing.is_empty() {
        // A pattern with no action: the default print.
        rules.push((trailing, None));
    }
    (!rules.is_empty()).then_some(rules)
}

/// One statement of an action.
fn awk_statement(text: &str) -> Option<AwkStatement> {
    let text = text.trim();
    if text == "print" || text == "print $0" {
        return Some(AwkStatement::PrintRecord);
    }
    // `print` needs a word boundary after it: `strip_prefix("print")` also
    // matches `printf`, and a printf format string then parsed as `print` of a
    // variable `f` concatenated with a format string -- accepted, and silently
    // answering a different question. printf has its own format language and
    // is not this capability.
    if let Some(arguments) = text
        .strip_prefix("print")
        .filter(|rest| rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace()))
    {
        let arguments = arguments.trim();
        if arguments.is_empty() {
            return Some(AwkStatement::PrintRecord);
        }
        // A `>` here is an output REDIRECT, not a comparison, and this subset
        // does not write files.
        if awk_top_level_expr(arguments, ">").iter().any(|_| true) {
            return None;
        }
        let commas = awk_top_level_expr(arguments, ",");
        let mut groups = Vec::new();
        let mut start = 0usize;
        for at in &commas {
            groups.push(awk_expr(&arguments[start..*at])?);
            start = at + 1;
        }
        groups.push(awk_expr(&arguments[start..])?);
        return Some(AwkStatement::Print(groups));
    }
    // `v++` and `v--` are `v += 1` and `v -= 1`.
    for (suffix, op) in [("++", AwkArith::Add), ("--", AwkArith::Sub)] {
        if let Some(name) = text.strip_suffix(suffix) {
            let name = name.trim();
            if awk_is_name(name) {
                return Some(AwkStatement::Assign {
                    name: name.to_string(),
                    op: Some(op),
                    value: AwkExpr::Value(AwkValue::Number(1.0)),
                });
            }
        }
    }
    for (token, op) in [
        ("+=", Some(AwkArith::Add)),
        ("-=", Some(AwkArith::Sub)),
        ("*=", Some(AwkArith::Mul)),
        ("/=", Some(AwkArith::Div)),
        ("%=", Some(AwkArith::Mod)),
    ] {
        if let Some(at) = awk_top_level_expr(text, token).first() {
            let name = text[..*at].trim();
            if awk_is_name(name) {
                return Some(AwkStatement::Assign {
                    name: name.to_string(),
                    op,
                    value: awk_expr(&text[at + token.len()..])?,
                });
            }
            return None;
        }
    }
    if let Some(at) = awk_top_level_expr(text, "=").first() {
        // Not `==`, `<=`, `>=` or `!=`: those are comparisons, and a
        // comparison is a pattern rather than a statement.
        let before = text[..*at].trim();
        let after = &text[at + 1..];
        if !after.starts_with('=') && !before.ends_with(['!', '<', '>', '=']) && awk_is_name(before)
        {
            return Some(AwkStatement::Assign {
                name: before.to_string(),
                op: None,
                value: awk_expr(after)?,
            });
        }
    }
    None
}

/// A bare identifier: a variable name, and not a built-in that means something
/// else.
fn awk_is_name(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && text.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !matches!(text, "NR" | "NF" | "FNR" | "FILENAME" | "length" | "print" | "END" | "BEGIN")
}

/// `concat := additive additive*` -- juxtaposition, which has no operator.
fn awk_expr(text: &str) -> Option<AwkExpr> {
    let pieces = awk_concat_split(text)?;
    if pieces.is_empty() {
        return None;
    }
    if pieces.len() == 1 {
        return awk_additive(&pieces[0]);
    }
    let mut parts = Vec::with_capacity(pieces.len());
    for piece in &pieces {
        parts.push(awk_additive(piece)?);
    }
    Some(AwkExpr::Concat(parts))
}

/// Where each concatenation operand begins.
///
/// An operand ends when the next token can only START a new one: a string
/// literal, or a name/number/field that is not preceded by an operator. `a-d`
/// is ONE operand and `"x" 1` is two, and the difference is exactly whether an
/// operator sat between them.
fn awk_concat_split(text: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = text.trim().chars().collect();
    let mut pieces: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut index = 0usize;
    // True when the previous significant token was a VALUE, so a value
    // arriving now begins a new concatenation operand.
    let mut after_value = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        if ch == '"' {
            if after_value && !current.trim().is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            current.push(ch);
            index += 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    current.push(chars[index]);
                    if let Some(next) = chars.get(index + 1) {
                        current.push(*next);
                    }
                    index += 2;
                    continue;
                }
                let here = chars[index];
                current.push(here);
                index += 1;
                if here == '"' {
                    break;
                }
            }
            after_value = true;
            continue;
        }
        if matches!(ch, '+' | '-' | '*' | '/' | '%') {
            current.push(ch);
            index += 1;
            after_value = false;
            continue;
        }
        if ch == '(' {
            let mut depth = 0i32;
            if after_value && !current.trim().is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            while index < chars.len() {
                let here = chars[index];
                if here == '(' {
                    depth += 1;
                } else if here == ')' {
                    depth -= 1;
                }
                current.push(here);
                index += 1;
                if depth == 0 {
                    break;
                }
            }
            if depth != 0 {
                return None;
            }
            after_value = true;
            continue;
        }
        if ch == '$' || ch.is_alphanumeric() || ch == '_' || ch == '.' {
            if after_value && !current.trim().is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            if ch == '$' {
                current.push(ch);
                index += 1;
            }
            while index < chars.len()
                && (chars[index].is_alphanumeric() || chars[index] == '_' || chars[index] == '.')
            {
                current.push(chars[index]);
                index += 1;
            }
            after_value = true;
            continue;
        }
        return None;
    }
    if !current.trim().is_empty() {
        pieces.push(current);
    }
    Some(pieces)
}

/// `additive := multiplicative (('+'|'-') multiplicative)*`
fn awk_additive(text: &str) -> Option<AwkExpr> {
    let text = text.trim();
    // Scan from the RIGHT so the tree associates to the left.
    let mut candidates: Vec<(usize, AwkArith)> = Vec::new();
    for (token, op) in [("+", AwkArith::Add), ("-", AwkArith::Sub)] {
        for at in awk_top_level_expr(text, token) {
            // A leading sign is unary, not a binary operator.
            if at > 0 {
                candidates.push((at, op));
            }
        }
    }
    if let Some((at, op)) = candidates.iter().max_by_key(|(at, _)| *at).copied() {
        let left = awk_additive(&text[..at])?;
        let right = awk_multiplicative(&text[at + 1..])?;
        return Some(AwkExpr::Binary { left: Box::new(left), op, right: Box::new(right) });
    }
    awk_multiplicative(text)
}

fn awk_multiplicative(text: &str) -> Option<AwkExpr> {
    let text = text.trim();
    let mut candidates: Vec<(usize, AwkArith)> = Vec::new();
    for (token, op) in [("*", AwkArith::Mul), ("/", AwkArith::Div), ("%", AwkArith::Mod)] {
        for at in awk_top_level_expr(text, token) {
            if at > 0 {
                candidates.push((at, op));
            }
        }
    }
    if let Some((at, op)) = candidates.iter().max_by_key(|(at, _)| *at).copied() {
        let left = awk_multiplicative(&text[..at])?;
        let right = awk_unary(&text[at + 1..])?;
        return Some(AwkExpr::Binary { left: Box::new(left), op, right: Box::new(right) });
    }
    awk_unary(text)
}

fn awk_unary(text: &str) -> Option<AwkExpr> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('-') {
        return Some(AwkExpr::Negate(Box::new(awk_unary(rest)?)));
    }
    if let Some(rest) = text.strip_prefix('+') {
        return awk_unary(rest);
    }
    if text.starts_with('(') && text.ends_with(')') {
        return awk_expr(&text[1..text.len() - 1]);
    }
    if awk_is_name(text) {
        return Some(AwkExpr::Variable(text.to_string()));
    }
    awk_value(text).map(AwkExpr::Value)
}

/// The whole stateful program.
fn awk_rules(program: &str) -> Option<AwkProgram> {
    let texts = awk_rule_texts(program)?;
    let mut rules = Vec::with_capacity(texts.len());
    for (pattern_text, action_text) in &texts {
        let pattern = match pattern_text.trim() {
            "BEGIN" => AwkRulePattern::Begin,
            "END" => AwkRulePattern::End,
            other => AwkRulePattern::Record(awk_pattern(other)?),
        };
        let statements = match action_text {
            None => Vec::new(),
            Some(body) if body.trim().is_empty() => {
                // `END{}` is a rule that does nothing, not a missing action.
                vec![]
            }
            Some(body) => {
                let mut out = Vec::new();
                let mut start = 0usize;
                for at in awk_top_level_expr(body, ";") {
                    out.push(awk_statement(&body[start..at])?);
                    start = at + 1;
                }
                let tail = &body[start..];
                if !tail.trim().is_empty() {
                    out.push(awk_statement(tail)?);
                }
                out
            }
        };
        // An empty action with an explicit `{}` prints NOTHING, while an
        // absent action prints the record. Both arrive here as an empty
        // statement list, so the distinction is recorded now.
        let statements = if action_text.is_none() && statements.is_empty() {
            vec![AwkStatement::PrintRecord]
        } else {
            statements
        };
        rules.push(AwkRule { pattern, statements });
    }
    Some(AwkProgram::Rules(rules))
}

/// `NR`-comparison programs that reduce to a line range.
///
/// Only the exact pure forms observed are accepted. Anything carrying a
/// `/regex/` guard, a field action, an `END` block, a variable or a second
/// statement is a different capability and stays refused.
fn awk_line_range(program: &str) -> Option<AwkProgram> {
    let body = program.trim();
    // An explicit default-print action is the same program as none at all.
    let body = match body.find('{') {
        Some(at) => {
            let action = body[at..].trim();
            if action != "{print}" && action != "{print $0}" && action != "{ print }"
                && action != "{ print $0 }"
            {
                return None;
            }
            body[..at].trim()
        }
        None => body,
    };
    let number = |text: &str| text.trim().parse::<usize>().ok();

    if let Some((left, right)) = body.split_once("&&") {
        let (start, end) = (nr_bound(left, number)?, nr_bound(right, number)?);
        return match (start, end) {
            (NrBound::AtLeast(n), NrBound::AtMost(m)) => {
                Some(AwkProgram::LineRange { start: n, end: Some(m) })
            }
            (NrBound::AtMost(m), NrBound::AtLeast(n)) => {
                Some(AwkProgram::LineRange { start: n, end: Some(m) })
            }
            _ => None,
        };
    }
    match nr_bound(body, number)? {
        NrBound::Exactly(n) => Some(AwkProgram::LineRange { start: n, end: Some(n) }),
        // `NR>N` runs to end of input; `NR<N` starts at the first line. Both
        // are the same primitive with one side unbounded.
        NrBound::AtLeast(n) => Some(AwkProgram::LineRange { start: n, end: None }),
        NrBound::AtMost(m) => Some(AwkProgram::LineRange { start: 1, end: Some(m) }),
    }
}

enum NrBound {
    AtLeast(usize),
    AtMost(usize),
    Exactly(usize),
}

/// One `NR <op> <number>` comparison, normalised to an inclusive bound.
fn nr_bound(text: &str, number: fn(&str) -> Option<usize>) -> Option<NrBound> {
    let body = text.trim().trim_start_matches('(').trim_end_matches(')').trim();
    let rest = body.strip_prefix("NR")?;
    let rest = rest.trim_start();
    if let Some(v) = rest.strip_prefix(">=") {
        return Some(NrBound::AtLeast(number(v)?));
    }
    if let Some(v) = rest.strip_prefix("<=") {
        return Some(NrBound::AtMost(number(v)?));
    }
    if let Some(v) = rest.strip_prefix("==") {
        return Some(NrBound::Exactly(number(v)?));
    }
    if let Some(v) = rest.strip_prefix('>') {
        // Strict: the first selected line is the one after it.
        return Some(NrBound::AtLeast(number(v)?.checked_add(1)?));
    }
    if let Some(v) = rest.strip_prefix('<') {
        // Strict: `NR<1` selects nothing, so an inclusive upper bound of 0.
        return Some(NrBound::AtMost(number(v)?.saturating_sub(1)));
    }
    None
}

pub fn validate_awk_argv(args: &[String]) -> Result<ValidatedAwk, FlintError> {
    let values = operands(args, &["-F"]);
    let Some(program) = values.first() else {
        return Ok(ValidatedAwk {
            separator: None,
            files: Vec::new(),
            program: AwkProgram::Missing,
        });
    };
    let program_shape = match awk_line_range(program) {
        Some(range) => range,
        // FLINT-AWK-005. `awk_program_supported` used to say yes to programs
        // the executor then refused (`{print}`) and to programs the executor
        // then ran WRONGLY (`{print $1, $2}`), because acceptance and
        // execution were two different readings of the same text. There is now
        // one: if it parses, that parse is what runs.
        // Stateless first, so every Batch A program keeps its exact shape,
        // its proof key and its certificate. Only what that cannot read falls
        // through to the stateful model.
        None => match awk_select(program).or_else(|| awk_rules(program)) {
            Some(select) => select,
            None => {
                return Err(FlintError::unsupported(
                    format!(
                        "awk program '{program}'; supported: numeric line ranges; per-record \
                         patterns and print actions; or stateful rule lists with BEGIN/END, \
                         scalar assignment, arithmetic, comparisons, concatenation, and printing"
                    ),
                    0,
                ))
            }
        },
    };
    if values.len() > 2 {
        return Err(FlintError::unsupported("awk with multiple files", 0));
    }
    let separator = args
        .windows(2)
        .find(|pair| pair[0] == "-F")
        .map(|pair| pair[1].clone());
    Ok(ValidatedAwk {
        separator,
        program: program_shape,
        files: values.into_iter().skip(1).map(str::to_string).collect(),
    })
}


fn awk(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let values = operands(args, &["-F"]);
    let Some(_program) = values.first() else {
        return Ok(CommandResult::failure("awk: missing program\n"));
    };
    if values.len() > 2 {
        return Err(FlintError::unsupported("awk with multiple files", 0));
    }
    // FLINT-AWK-001: this implementation finds the first `$N` in the program and
    // prints that field. Handed `{s+=$1} END{print s}` it printed field 1 of
    // every line and exited 0 -- a different operation entirely, reported as
    // success. The shape is decided by the validator, and dispatch reads it.
    let shape = validate_awk_argv(args)?.program;
    let input = match read_one_input(values.get(1).copied(), stdin, context)? {
        InputRead::Bytes(bytes) => bytes,
        InputRead::Failed { name, failure } => {
            return Ok(operand_failure("awk", &name, &failure))
        }
    };
    let text = String::from_utf8_lossy(&input);
    if let AwkProgram::LineRange { start, end } = shape {
        // Unlike `sed`, `awk` terminates EVERY emitted record with ORS, even
        // when the input's last line had no newline of its own:
        //
        //   printf 'a\nb\nc' | awk 'NR>=1 && NR<=3'  ->  a\nb\nc\n   (6 bytes)
        //   printf 'a\nb\nc' | sed -n '1,3p'         ->  a\nb\nc     (5 bytes)
        //
        // Measured with `od -c`, because `$( )` strips the difference away.
        let mut output = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            if number < start || end.is_some_and(|last| number > last) {
                continue;
            }
            output.extend_from_slice(line.as_bytes());
            output.push(b'\n');
        }
        return Ok(CommandResult::success(output));
    }
    let separator = args
        .windows(2)
        .find_map(|pair| (pair[0] == "-F").then_some(pair[1].as_str()))
        .or_else(|| args.iter().find_map(|arg| arg.strip_prefix("-F").filter(|value| !value.is_empty())));
    if let AwkProgram::Rules(ref rules) = shape {
        return awk_run_rules(rules, &text, separator, values.get(1).copied().unwrap_or("-"));
    }
    let AwkProgram::Select { pattern, action } = shape else {
        return Err(FlintError::unsupported("this awk program", 0));
    };
    let compiled = awk_compile(&pattern)?;
    // The reference names stdin `-` in FILENAME rather than leaving it empty.
    // Measured; zero observed demand, but an unexercised path that answers
    // wrongly is exactly what the rest of this batch was cleaning up.
    let name = values.get(1).copied().unwrap_or("-");
    let mut output = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let record = AwkRecord {
            line,
            fields: match separator {
                Some(separator) => line.split(separator).collect(),
                None => line.split_whitespace().collect(),
            },
            number: index + 1,
            name,
        };
        if !awk_matches(&compiled, &record) {
            continue;
        }
        match &action {
            AwkAction::PrintRecord => output.extend_from_slice(line.as_bytes()),
            AwkAction::Print(groups) => {
                let rendered: Vec<String> = groups
                    .iter()
                    .map(|group| {
                        group.iter().map(|item| awk_render(item, &record)).collect::<String>()
                    })
                    .collect();
                // The comma groups join with OFS, which is a space; the items
                // inside a group joined with nothing when they were rendered.
                output.extend_from_slice(rendered.join(" ").as_bytes());
            }
        }
        // Unlike `sed`, `awk` terminates EVERY emitted record, including one
        // built from an input line that had no newline of its own.
        output.push(b'\n');
    }
    Ok(CommandResult::success(output))
}

/// A scalar variable's value.
///
/// An UNSET variable is both `""` and `0`, and which one it is depends on how
/// it is read -- `print t` on an unset `t` prints nothing while `print t+0`
/// prints `0`. That is one value with two readings, not two values, so it is
/// one variant rather than a default of either type.
#[derive(Clone, Debug)]
enum AwkDatum {
    Unset,
    Number(f64),
    Text(String),
}

impl AwkDatum {
    fn number(&self) -> f64 {
        match self {
            AwkDatum::Unset => 0.0,
            AwkDatum::Number(value) => *value,
            // A string that does not read as a number contributes ZERO rather
            // than failing: `s+=$2` over a column with a non-numeric row is a
            // sum, not an error.
            AwkDatum::Text(text) => awk_leading_number(text),
        }
    }

    fn text(&self) -> String {
        match self {
            AwkDatum::Unset => String::new(),
            AwkDatum::Number(value) => awk_format(*value),
            AwkDatum::Text(text) => text.clone(),
        }
    }
}

/// The numeric value of a string, which is 0 when it has none.
fn awk_leading_number(text: &str) -> f64 {
    text.trim().parse::<f64>().unwrap_or(0.0)
}

/// Run a rule list over the input: BEGIN, then every record, then END.
fn awk_run_rules(
    rules: &[AwkRule],
    text: &str,
    separator: Option<&str>,
    name: &str,
) -> Result<CommandResult, FlintError> {
    // Regexes compile once for the whole run rather than once per record.
    let mut matchers: Vec<Option<AwkMatcher>> = Vec::with_capacity(rules.len());
    for rule in rules {
        matchers.push(match &rule.pattern {
            AwkRulePattern::Record(pattern) => Some(awk_compile(pattern)?),
            _ => None,
        });
    }

    let mut variables: BTreeMap<String, AwkDatum> = BTreeMap::new();
    let mut output = Vec::new();
    let lines: Vec<&str> = text.lines().collect();

    let run = |record: &AwkRecord<'_>,
                   which: fn(&AwkRulePattern) -> bool,
                   variables: &mut BTreeMap<String, AwkDatum>,
                   output: &mut Vec<u8>| {
        for (index, rule) in rules.iter().enumerate() {
            if !which(&rule.pattern) {
                continue;
            }
            if let Some(matcher) = &matchers[index] {
                if !awk_matches(matcher, record) {
                    continue;
                }
            }
            for statement in &rule.statements {
                awk_apply(statement, record, variables, output);
            }
        }
    };

    // The record `BEGIN` and `END` see. `END` keeps the LAST record's fields
    // and NR, which is measured: `END {print $0}` prints the final line.
    let empty: Vec<&str> = Vec::new();
    let begin_record = AwkRecord { line: "", fields: empty.clone(), number: 0, name };
    run(&begin_record, |p| matches!(p, AwkRulePattern::Begin), &mut variables, &mut output);

    let mut last = AwkRecord { line: "", fields: empty, number: 0, name };
    for (index, line) in lines.iter().enumerate() {
        let record = AwkRecord {
            line,
            fields: match separator {
                Some(separator) => line.split(separator).collect(),
                None => line.split_whitespace().collect(),
            },
            number: index + 1,
            name,
        };
        run(&record, |p| matches!(p, AwkRulePattern::Record(_)), &mut variables, &mut output);
        last = record;
    }

    run(&last, |p| matches!(p, AwkRulePattern::End), &mut variables, &mut output);
    Ok(CommandResult::success(output))
}

fn awk_apply(
    statement: &AwkStatement,
    record: &AwkRecord<'_>,
    variables: &mut BTreeMap<String, AwkDatum>,
    output: &mut Vec<u8>,
) {
    match statement {
        AwkStatement::PrintRecord => {
            output.extend_from_slice(record.line.as_bytes());
            output.push(b'\n');
        }
        AwkStatement::Print(groups) => {
            let rendered: Vec<String> = groups
                .iter()
                .map(|expr| awk_eval(expr, record, variables).text())
                .collect();
            output.extend_from_slice(rendered.join(" ").as_bytes());
            output.push(b'\n');
        }
        AwkStatement::Assign { name, op, value } => {
            let value = awk_eval(value, record, variables);
            let next = match op {
                None => value,
                Some(op) => {
                    let current = variables.get(name).cloned().unwrap_or(AwkDatum::Unset);
                    AwkDatum::Number(awk_arith(current.number(), *op, value.number()))
                }
            };
            variables.insert(name.clone(), next);
        }
    }
}

fn awk_arith(left: f64, op: AwkArith, right: f64) -> f64 {
    match op {
        AwkArith::Add => left + right,
        AwkArith::Sub => left - right,
        AwkArith::Mul => left * right,
        AwkArith::Div => {
            if right == 0.0 {
                0.0
            } else {
                left / right
            }
        }
        AwkArith::Mod => {
            if right == 0.0 {
                0.0
            } else {
                left % right
            }
        }
    }
}

fn awk_eval(
    expr: &AwkExpr,
    record: &AwkRecord<'_>,
    variables: &BTreeMap<String, AwkDatum>,
) -> AwkDatum {
    match expr {
        AwkExpr::Value(value) => match value {
            // The numeric built-ins are NUMBERS, so `print NR` and `print NR+0`
            // agree, and a field is TEXT until something asks it for a number.
            AwkValue::RecordNumber | AwkValue::FileRecordNumber => {
                AwkDatum::Number(record.number as f64)
            }
            AwkValue::FieldCount => AwkDatum::Number(record.fields.len() as f64),
            AwkValue::RecordLength => AwkDatum::Number(record.line.chars().count() as f64),
            AwkValue::Number(number) => AwkDatum::Number(*number),
            other => AwkDatum::Text(awk_text(other, record)),
        },
        AwkExpr::Variable(name) => variables.get(name).cloned().unwrap_or(AwkDatum::Unset),
        AwkExpr::Binary { left, op, right } => AwkDatum::Number(awk_arith(
            awk_eval(left, record, variables).number(),
            *op,
            awk_eval(right, record, variables).number(),
        )),
        AwkExpr::Negate(inner) => {
            AwkDatum::Number(-awk_eval(inner, record, variables).number())
        }
        AwkExpr::Concat(parts) => AwkDatum::Text(
            parts
                .iter()
                .map(|part| awk_eval(part, record, variables).text())
                .collect::<String>(),
        ),
    }
}

/// One input record, with its fields already split.
struct AwkRecord<'a> {
    line: &'a str,
    fields: Vec<&'a str>,
    number: usize,
    name: &'a str,
}

/// A pattern with its regexes compiled once rather than per record.
enum AwkMatcher {
    Always,
    Match { pattern: regex::Regex, negated: bool },
    Compare { left: AwkValue, op: AwkCompare, right: AwkValue },
    And(Box<AwkMatcher>, Box<AwkMatcher>),
    Or(Box<AwkMatcher>, Box<AwkMatcher>),
}

fn awk_compile(pattern: &AwkPattern) -> Result<AwkMatcher, FlintError> {
    Ok(match pattern {
        AwkPattern::Always => AwkMatcher::Always,
        // FLINT-AWK-002. The guard used to be `line.contains(pattern)`, a
        // SUBSTRING test, so `/^beta/` looked for the four characters `^beta`
        // and selected nothing while reporting success. It is a regex, and
        // `awk` reads EREs, not the BRE dialect `sed` and `grep` translate.
        AwkPattern::Match { pattern, negated } => AwkMatcher::Match {
            pattern: super::search::compile(pattern, false, false).map_err(|error| {
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    format!("awk: invalid regex: {error}"),
                )
            })?,
            negated: *negated,
        },
        AwkPattern::Compare { left, op, right } => {
            AwkMatcher::Compare { left: left.clone(), op: *op, right: right.clone() }
        }
        AwkPattern::And(left, right) => AwkMatcher::And(
            Box::new(awk_compile(left)?),
            Box::new(awk_compile(right)?),
        ),
        AwkPattern::Or(left, right) => AwkMatcher::Or(
            Box::new(awk_compile(left)?),
            Box::new(awk_compile(right)?),
        ),
    })
}

fn awk_matches(matcher: &AwkMatcher, record: &AwkRecord<'_>) -> bool {
    match matcher {
        AwkMatcher::Always => true,
        AwkMatcher::Match { pattern, negated } => pattern.is_match(record.line) != *negated,
        AwkMatcher::Compare { left, op, right } => awk_compare(left, *op, right, record),
        AwkMatcher::And(left, right) => {
            awk_matches(left, record) && awk_matches(right, record)
        }
        AwkMatcher::Or(left, right) => awk_matches(left, record) || awk_matches(right, record),
    }
}

/// What a value is worth against one record, and whether that is a NUMBER.
///
/// The distinction is the comparison rule, not decoration. An unquoted value
/// that looks numeric compares numerically; a quoted one never does. So on
/// `10 abc` / `foo bar`:
///
///   $1 < 100     selects 10       -- both numeric
///   $1 > 9       selects foo      -- "foo" is not numeric, so "foo" > "9"
///   $1 == "10"   is a STRING test
///
/// Measured. Sorting this out by always comparing as strings would answer
/// `100 < 9` with "true", and always numerically would drop every non-numeric
/// record silently.
fn awk_number(value: &AwkValue, record: &AwkRecord<'_>) -> Option<f64> {
    match value {
        AwkValue::Number(n) => Some(*n),
        AwkValue::RecordNumber | AwkValue::FileRecordNumber => Some(record.number as f64),
        AwkValue::FieldCount => Some(record.fields.len() as f64),
        AwkValue::RecordLength => Some(record.line.chars().count() as f64),
        // A quoted string is never numeric, however it looks.
        AwkValue::Text(_) | AwkValue::FileName => None,
        // A field is a "strnum": numeric only if it reads as a number.
        AwkValue::Field(_) | AwkValue::LastField => {
            awk_text(value, record).trim().parse::<f64>().ok()
        }
    }
}

fn awk_text(value: &AwkValue, record: &AwkRecord<'_>) -> String {
    match value {
        AwkValue::Field(0) => record.line.to_string(),
        AwkValue::Field(index) => {
            record.fields.get(index - 1).copied().unwrap_or("").to_string()
        }
        AwkValue::LastField => record.fields.last().copied().unwrap_or("").to_string(),
        AwkValue::RecordNumber | AwkValue::FileRecordNumber => record.number.to_string(),
        AwkValue::FieldCount => record.fields.len().to_string(),
        AwkValue::RecordLength => record.line.chars().count().to_string(),
        AwkValue::FileName => record.name.to_string(),
        AwkValue::Text(text) => text.clone(),
        AwkValue::Number(n) => awk_format(*n),
    }
}

fn awk_render(value: &AwkValue, record: &AwkRecord<'_>) -> String {
    awk_text(value, record)
}

/// A whole number prints without a decimal point; anything else takes the
/// reference's default output format.
fn awk_format(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

fn awk_compare(
    left: &AwkValue,
    op: AwkCompare,
    right: &AwkValue,
    record: &AwkRecord<'_>,
) -> bool {
    match (awk_number(left, record), awk_number(right, record)) {
        (Some(a), Some(b)) => match op {
            AwkCompare::Eq => a == b,
            AwkCompare::Ne => a != b,
            AwkCompare::Lt => a < b,
            AwkCompare::Le => a <= b,
            AwkCompare::Gt => a > b,
            AwkCompare::Ge => a >= b,
        },
        _ => {
            let (a, b) = (awk_text(left, record), awk_text(right, record));
            match op {
                AwkCompare::Eq => a == b,
                AwkCompare::Ne => a != b,
                AwkCompare::Lt => a < b,
                AwkCompare::Le => a <= b,
                AwkCompare::Gt => a > b,
                AwkCompare::Ge => a >= b,
            }
        }
    }
}

/// `test` / `[` — the implemented subset, with everything else refused.
///
/// FLINT-TEST-001. The catch-all used to be `_ => false`, so every unimplemented
/// form returned exit 1 as though the condition were simply untrue:
/// `-z`, `-n`, `-s`, `-r`, `-w`, `-x`, `!`, and the numeric comparisons
/// (`-eq`, `-lt`, ...) all silently said "no".
///
/// That is the worst shape a false success can take. `test` writes nothing to
/// stdout, so there is no output to look wrong — the only observable is the exit
/// status, and the exit status is exactly what an agent branches on. A wrong
/// `false` sends `&&` chains and `if` blocks down the other path with nothing to
/// notice, and `test -z "$x"` reporting "not empty" for an empty string is a
/// wrong answer, not a missing feature.
///
/// A refusal here is loud and recoverable; a wrong branch is neither.
pub(crate) fn parse_test_invocation(name: &str, args: &[String]) -> Result<TestPlan, FlintError> {
    let args = if name == "[" {
        if args.last().is_none_or(|word| word != "]") {
            return Err(FlintError::unsupported("[: missing closing ]", 0));
        }
        &args[..args.len()-1]
    } else { args };
    parse_test_args(args)
}

pub(crate) fn parse_test_args(args: &[String]) -> Result<TestPlan, FlintError> {
    let args = args.iter().collect::<Vec<_>>();
    match args.as_slice() {
        [] => Ok(TestPlan::NoArgs),
        [operator, path] if matches!(operator.as_str(), "-e" | "-f" | "-d" | "-s") => {
            Ok(TestPlan::File {
                operator: operator.to_string(),
                path: path.to_string(),
            })
        }
        [left, operator, right] if matches!(operator.as_str(), "=" | "==" | "!=") => {
            Ok(TestPlan::String {
                left: left.to_string(),
                operator: operator.to_string(),
                right: right.to_string(),
            })
        }
        [left, operator, right]
            if matches!(operator.as_str(), "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") =>
        {
            Ok(TestPlan::Numeric {
                left: left
                    .parse()
                    .map_err(|_| FlintError::parse("invalid integer", 0))?,
                operator: operator.to_string(),
                right: right
                    .parse()
                    .map_err(|_| FlintError::parse("invalid integer", 0))?,
            })
        }
        [value] => Ok(TestPlan::Single(value.to_string())),
        _ => {
            let rendered = args.iter().map(|arg| arg.as_str()).collect::<Vec<_>>().join(" ");
            Err(FlintError::unsupported(
                format!("test/[ expression: {rendered}"),
                0,
            )
            .with_steer(
                super::error::Steer::new("unsupported_construct")
                    .use_instead(
                        "test -e/-f/-d/-s FILE, test STRING, test X =/==/!= Y, or test INTEGER -eq/-ne/-lt/-le/-gt/-ge INTEGER",
                    )
                    .example("test -s build.rs && echo nonempty")
                    .note(
                        "unimplemented test expressions are refused rather than \
                         answered false; an unsupported condition must not look \
                         like a condition that was checked and failed",
                    ),
            ))
        }
    }
}

fn test(plan: &TestPlan, context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let success = match plan {
        TestPlan::NoArgs => false,
        TestPlan::Single(value) => !value.is_empty(),
        TestPlan::File { operator, path } => {
            if path.is_empty() { return Ok(CommandResult::failure("")); }
            let path = resolve_path(context.cwd, path);
            match context.io.metadata_for_stat(&path) {
                Ok(metadata) => match operator.as_str() {
                    "-e" => true,
                    "-f" => metadata.is_file(),
                    "-d" => metadata.is_dir(),
                    "-s" => metadata.len() > 0,
                    _ => false,
                },
                Err(error) if matches!(error.io_failure, Some(IoFailure::NotFound | IoFailure::NotADirectory)) => false,
                Err(error) => return Err(error),
            }
        }
        TestPlan::String { left, operator, right } => match operator.as_str() {
            "=" | "==" => left == right,
            "!=" => left != right,
            _ => false,
        },
        TestPlan::Numeric { left, operator, right } => match operator.as_str() {
            "-eq" => left == right,
            "-ne" => left != right,
            "-lt" => left < right,
            "-le" => left <= right,
            "-gt" => left > right,
            "-ge" => left >= right,
            _ => false,
        },
    };
    Ok(if success {
        CommandResult::success(Vec::new())
    } else {
        CommandResult::failure("")
    })
}

pub(super) fn operands<'a>(args: &'a [String], options_with_values: &[&str]) -> Vec<&'a str> {
    let mut output = Vec::new();
    let mut index = 0usize;
    let mut options = true;
    while index < args.len() {
        let value = args[index].as_str();
        if options && value == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && options_with_values.contains(&value) {
            index += 2;
            continue;
        }
        if options && value.starts_with('-') && value != "-" {
            index += 1;
            continue;
        }
        output.push(value);
        index += 1;
    }
    output
}

pub fn external_failure(error: impl Into<String>) -> FlintError {
    FlintError::runtime(FlintErrorCode::ExecutionFailed, error)
}

// ---------------------------------------------------------------------------
// sed s/// — POSIX BRE (FLINT-SED-001)
// ---------------------------------------------------------------------------
//
// This branch used to be `str::replace`: literal substitution that accepted a
// regular expression, matched nothing, and returned exit 0 with the file
// unchanged. An anchored expression like `s/^name = x$/y/` reported success
// having done nothing, which is indistinguishable from "the pattern was not
// there" and cost a real session a wrong diagnosis.
//
// The fix is real expression support, but it has to be POSIX BRE, not Rust
// regex. In BRE `(`, `)`, `{`, `}`, `+`, `?` and `|` are LITERAL characters and
// their escaped forms are the operators — exactly backwards from Rust. Swapping
// engines naively would silently disagree with the reference implementation on
// a pattern like `a+`, which is the same class of defect wearing a new hat.


/// Translate a POSIX basic regular expression into Rust regex syntax.
fn bre_to_regex(pattern: &str) -> Result<String, FlintError> {
    bre_to_regex_for("sed", pattern)
}

/// A backreference is the hard boundary: Rust's engine has none by design, so
/// an expression asking for one cannot be honoured in any dialect. Refuse it
/// rather than let the engine reinterpret or reject it with its own wording.
///
/// `bre_to_regex_for` already does this while translating; ERE and fixed-string
/// patterns are not translated, so they need the check separately.
fn reject_backreferences(command: &str, pattern: &str) -> Result<(), FlintError> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0usize;
    while index + 1 < chars.len() {
        if chars[index] == '\\' {
            if chars[index + 1].is_ascii_digit() && chars[index + 1] != '0' {
                return Err(FlintError::unsupported(
                    format!(
                        "{command} backreference \\{} (no backreference support)",
                        chars[index + 1]
                    ),
                    0,
                ));
            }
            index += 2;
            continue;
        }
        index += 1;
    }
    Ok(())
}

fn bre_to_regex_for(command: &str, pattern: &str) -> Result<String, FlintError> {
    gnu_regex_to_rust(command, pattern, false)
}

fn gnu_regex_to_rust(command: &str, pattern: &str, extended: bool) -> Result<String, FlintError> {
    reject_backreferences(command, pattern)?;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len()+8);
    let mut i=0;
    let mut depth=0usize;
    let mut branch_start=true;
    // GNU BRE treats a leading repetition operator as a literal, including
    // immediately after a leading ^, a group opener or an alternation.
    // This is separate from whether ^ is syntactically an anchor.
    let mut can_repeat=false;
    let mut bre_interval=false;
    let sed = command == "sed";
    while i<chars.len() {
        let ch=chars[i];i+=1;
        if ch=='[' {
            out.push(ch);
            if chars.get(i)==Some(&'^') {out.push('^');i+=1;}
            if chars.get(i)==Some(&']') {out.push_str(r"\]");i+=1;}
            while i<chars.len() {
                let c=chars[i];i+=1;
                if c=='[' && chars.get(i).is_some_and(|x|matches!(x,':'|'.'|'=')) {
                    let delimiter=chars[i];out.push(c);out.push(delimiter);i+=1;
                    while i<chars.len(){
                        let k=chars[i];out.push(k);i+=1;
                        if k==delimiter&&chars.get(i)==Some(&']'){out.push(']');i+=1;break;}
                    }
                    continue;
                }
                // GNU grep does not treat backslash as a class escape:
                // [\d] denotes the two literal characters backslash and d.
                // GNU sed preprocesses escape sequences separately.
                if c=='\\' && !sed {out.push_str(r"\\");}
                else {out.push(c);}
                if c==']'{break;}
            }
            branch_start=false;
            can_repeat=true;
            continue;
        }
        if ch=='\\' {
            let Some(&next)=chars.get(i) else {
                // Keep previous behavior for a terminal backslash.
                out.push_str(r"\\");break;
            };
            i+=1;
            match next {
                // GNU buffer and word-edge assertions.
                '\x60'=>{out.push_str(r"\A");branch_start=false;}
                '\''=>{out.push_str(r"\z");branch_start=false;}
                '<'=>{out.push_str(r"\b{start}");branch_start=false;}
                '>'=>{out.push_str(r"\b{end}");branch_start=false;}
                '('|')'|'|' if !extended=>{
                    out.push(next);
                    if next=='(' {depth+=1;}else if next==')'{depth=depth.saturating_sub(1);}
                    branch_start=matches!(next,'('|'|');
                    can_repeat=next==')';
                    continue;
                }
                '+'|'?' if !extended=>{
                    if !can_repeat {out.push('\\');}
                    out.push(next);branch_start=false;
                }
                '{' if !extended=>{
                    // A BRE interval needs a preceding atom. A leading
                    // escaped brace is literal, just like a leading \+.
                    bre_interval=can_repeat;
                    if !bre_interval {out.push('\\');}
                    out.push('{');branch_start=false;
                }
                '}' if !extended=>{
                    if !bre_interval {out.push('\\');}
                    out.push('}');bre_interval=false;branch_start=false;
                }
                // GNU grep has only these letter escapes. Do not leak Rust
                // syntax (\d, \r, \p, \A, etc.) into its BRE/ERE dialect.
                // Sed has its own recognized control/numeric escapes.
                x if x.is_alphanumeric()
                    && !matches!(x,'w'|'W'|'s'|'S'|'b'|'B')
                    && !(sed && (matches!(x,'a'|'f'|'n'|'r'|'t'|'v'|'x') ||
                        (matches!(x,'d'|'o') && chars.get(i).is_some_and(|c|c.is_ascii_digit())))) =>
                    {out.push_str(&regex::escape(&x.to_string()));branch_start=false;}
                // GNU accepts an escaped non-operator as a literal. In
                // particular Rust rejects backslash + non-ASCII punctuation.
                x if !x.is_ascii()=>{out.push_str(&regex::escape(&x.to_string()));branch_start=false;}
                x=>{out.push('\\');out.push(x);branch_start=false;}
            }
            can_repeat=true;
            continue;
        }
        if !extended {
            let leading_anchor=ch=='^' && branch_start;
            match ch {
                '*' if !can_repeat=>out.push_str(r"\*"),
                '^' if !branch_start=>out.push_str(r"\^"),
                '$' if i<chars.len() && !(chars.get(i)==Some(&'\\')&&matches!(chars.get(i+1),Some(')'|'|')))=>out.push_str(r"\$"),
                '('|')'|'{'|'}'|'+'|'?'|'|'=>{out.push('\\');out.push(ch);}
                _=>out.push(ch),
            }
            branch_start=false;
            can_repeat=!leading_anchor;
        }else{
            match ch {
                '('=>{depth+=1;out.push(ch);branch_start=true;}
                ')' if depth==0=>{out.push_str(r"\)");branch_start=false;}
                ')'=>{depth-=1;out.push(ch);branch_start=false;}
                '|'=>{out.push(ch);branch_start=true;}
                _=>{out.push(ch);branch_start=false;}
            }
        }
    }
    Ok(out)
}

/// Translate a BRE replacement: `&` is the whole match, escaped digits are
/// groups, and a literal `$` must be doubled so Rust does not read it as a
/// capture reference.
fn bre_replacement(replacement: &str) -> String {
    let mut out = String::with_capacity(replacement.len() + 4);
    let mut chars = replacement.chars();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            out.push_str("${0}");
        } else if ch == '$' {
            out.push_str("$$");
        } else if ch == '\\' {
            match chars.next() {
                Some(digit @ '1'..='9') => {
                    out.push_str("${");
                    out.push(digit);
                    out.push('}');
                }
                Some('&') => out.push('&'),
                Some('$') => out.push_str("$$"),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(next) => out.push(next),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod awk_guidance_tests {
    use super::{validate_awk_argv, validate_grep_argv};

    #[test]
    fn grep_rejection_guidance_lists_processed_option_families() {
        let error = validate_grep_argv(&["--color".to_string(), "pattern".to_string()])
            .expect_err("--color remains outside Flint's grep subset");

        for supported in ["--context", "--include", "--only-matching", "--text"] {
            assert!(error.message.contains(supported), "missing {supported}: {}", error.message);
        }
    }

    #[test]
    fn unsupported_program_guidance_includes_stateful_awk_capabilities() {
        let error = validate_awk_argv(&["BEGIN { printf \"%s\", $1 }".to_string()])
            .expect_err("printf remains outside Flint's awk subset");

        assert!(error.message.contains("stateful rule lists with BEGIN/END"));
        assert!(error.message.contains("scalar assignment"));
        assert!(error.message.contains("arithmetic"));
        assert!(!error.message.contains("supported: a per-record pattern"));
    }
}

#[cfg(test)]
mod basename_tests {
    use super::basename;

    fn call(args: &[&str]) -> String {
        basename(&args.iter().map(|a| (*a).to_string()).collect::<Vec<_>>())
    }

    /// The suffix operand was discarded outright, so this returned
    /// `three.txt`. No oracle fixture exercised `basename`, which is how a
    /// builtin came to ignore half its arguments without anything noticing.
    #[test]
    fn the_suffix_operand_is_stripped() {
        assert_eq!(call(&["/one/two/three.txt", ".txt"]), "three\n");
        assert_eq!(call(&["three.tar.gz", ".gz"]), "three.tar\n");
    }

    /// coreutils leaves the name alone rather than returning nothing.
    #[test]
    fn a_suffix_equal_to_the_whole_name_is_left_alone() {
        assert_eq!(call(&[".txt", ".txt"]), ".txt\n");
        assert_eq!(call(&["/a/.txt", ".txt"]), ".txt\n");
    }

    #[test]
    fn a_suffix_that_does_not_match_changes_nothing() {
        assert_eq!(call(&["/one/two/three.txt", ".md"]), "three.txt\n");
    }

    #[test]
    fn the_one_operand_form_is_unchanged() {
        assert_eq!(call(&["/one/two/three.txt"]), "three.txt\n");
        assert_eq!(call(&["plain"]), "plain\n");
        assert_eq!(call(&[]), "\n");
    }
}
