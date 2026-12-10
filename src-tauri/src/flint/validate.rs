//! The non-executing semantic front door for builtin argv.
//!
//! # Why this exists
//!
//! Four consumers need to know what a command means: the flag guard, effect
//! declaration, dispatch, and the capability census. If each parses the raw
//! argv itself, they drift — and the drift is invisible, because all four can
//! agree an invocation is "accepted" while disagreeing about what it *is*:
//!
//! ```text
//!   validator:  accepts -i.bak
//!   dispatcher: reads the .bak suffix
//!   census:     files it as plain -i
//!                                     -> all three "agree". The census is wrong.
//! ```
//!
//! So validation returns the *interpretation*, not a boolean, and every
//! consumer reads that one value:
//!
//! ```text
//!   parse once -> validate once -> normalize once
//!        |
//!        +-- effect declaration consumes it
//!        +-- dispatch consumes it
//!        +-- census / conformance tooling observes the same interpretation
//! ```
//!
//! # What this proves, and what it does not
//!
//! This layer establishes what Flint **accepts, refuses, normalizes, and how it
//! interprets argv structure**. It does **not** prove semantic correctness.
//! Flint agreeing with its own parser is not Flint proving its own behaviour —
//! that remains the differential oracle's job, and conflating the two would be
//! the implementation grading its own homework.
//!
//! # Validation sources
//!
//! There is no single pattern that defines acceptance. Five mechanisms:
//!
//! | Tool | Where acceptance is decided |
//! |------|------------------------------|
//! | `sort` `wc` `ls` `cat` `head` `tail` `grep` `uniq` `du` `tee` | `reject_unknown_flags` |
//! | `sed` | the same, over a normalized copy (`-i.bak` -> `-i`) |
//! | `find` | its predicate matcher |
//! | `xargs` | a custom option parser plus a child-command boundary |
//! | `timeout` | a duration parser plus a child-command boundary |
//! | `awk` | a program-shape parser |
//! | `tar` | a flag-cluster parser with mode exclusivity |
//! | `printf` | conversion-verb scanning |

use super::{
    archive::{self, TarPlan, UnzipPlan, ZipPlan},
    builtins::{
        self, CpPlan, TestPlan, ValidatedAwk, ValidatedGrep, ValidatedPrintf, ValidatedSed,
        ValidatedSort, ValidatedWc,
    },
    coreutils::{self, ValidatedCut, ValidatedFind},
    error::FlintError,
    executor::{ValidatedTimeout, ValidatedXargs},
};

/// What Flint will do with an argv, decided once.
pub enum ValidatedInvocation {
    Cp(CpPlan),
    // Acceptance-only census variants; production dispatch owns the parsed plans.
    Diff,
    Test(TestPlan),
    Sed(ValidatedSed),
    Sort(ValidatedSort),
    /// `grep` carries the context request: `-A3`, `-A 3` and `-nA3` are three
    /// spellings of one thing, and a consumer that cannot see it cannot agree
    /// with dispatch about what was asked for.
    Grep(ValidatedGrep),
    /// `wc` carries structured options after all: which counts were selected.
    /// It sat in `FlagGuarded` on the premise that acceptance was the whole
    /// interpretation, which was false -- and the census, needing that
    /// interpretation, grew a second parser of its own (FLINT-WC-002).
    Wc(ValidatedWc),
    Cut(ValidatedCut),
    Tr,
    Find(ValidatedFind),
    Xargs(ValidatedXargs),
    /// `None` when a required operand is missing; the builtin reports that as a
    /// failure rather than an error, and the census must not read it as a
    /// refusal of the *form*.
    Timeout(Option<ValidatedTimeout>),
    Tar(TarPlan),
    Zip(ZipPlan),
    Unzip(UnzipPlan),
    Printf(ValidatedPrintf),
    Awk(ValidatedAwk),
    /// Accepted by dispatch's own `ls` parser; no consumer needs the plan.
    Ls,
    /// The `reject_unknown_flags` family: acceptance is the whole
    /// interpretation, since these builtins carry no structured options beyond
    /// their flag set.
    FlagGuarded,
    /// Flint accepts any flags for this builtin: it has no guard at all, and
    /// reads only the options it happens to implement.
    ///
    /// **Acceptance here is not evidence of support.** This is FLINT-FLAG-001
    /// territory — `rm --preserve-root` is "accepted" and the flag is silently
    /// discarded. The census records these separately so they cannot be
    /// counted as proven merely because nothing refused them.
    Unguarded,
    /// Flint has no validation path for this name that runs without executing.
    /// A real result — the census records it as UNKNOWN and excludes it from
    /// capability totals rather than guessing.
    NoValidator,
}

#[cfg(code_dweller_internal_flint_oracle)]
impl ValidatedInvocation {
    /// Where the child command's argv begins, for tools that wrap one.
    pub fn child_argv(&self) -> Option<&[String]> {
        match self {
            Self::Xargs(x) => Some(&x.command_argv),
            Self::Timeout(Some(t)) => Some(&t.child_argv),
            _ => None,
        }
    }
}

/// Validate an argv without executing it.
///
/// `Ok(NoValidator)` means "Flint has no non-executing path for this name",
/// which is different from "Flint accepts it". Callers must not collapse them.
pub fn validate_builtin_argv(
    name: &str,
    args: &[String],
) -> Result<ValidatedInvocation, FlintError> {
    Ok(match name {
        "sed" => ValidatedInvocation::Sed(builtins::validate_sed_argv(args)?),
        "sort" => ValidatedInvocation::Sort(builtins::validate_sort_argv(args)?),
        "cut" => ValidatedInvocation::Cut(coreutils::parse_cut(args)?),
        "tr" => { coreutils::parse_tr(args)?; ValidatedInvocation::Tr },
        "find" => ValidatedInvocation::Find(coreutils::parse_find(args)?),
        "xargs" => ValidatedInvocation::Xargs(super::executor::parse_xargs(args)?),
        "timeout" => ValidatedInvocation::Timeout(super::executor::parse_timeout(args)?),
        "tar" => ValidatedInvocation::Tar(archive::parse_tar(args)?),
        "zip" => ValidatedInvocation::Zip(archive::parse_zip(args)?),
        "unzip" => ValidatedInvocation::Unzip(archive::parse_unzip(args)?),
        "printf" => ValidatedInvocation::Printf(builtins::validate_printf_argv(args)?),
        "dirname" => { builtins::dirname_operands(args)?; ValidatedInvocation::Unguarded },
        "df" => { coreutils::df_args(args)?; ValidatedInvocation::FlagGuarded },
        "ps" => { coreutils::validate_ps_args(args)?; ValidatedInvocation::FlagGuarded },
        "awk" => ValidatedInvocation::Awk(builtins::validate_awk_argv(args)?),
        // Flag-guarded builtins: run the same guard dispatch runs.
        //
        // The operand-count refusal has to run here too. `wc`, `head`, `tail`
        // and `uniq` all decline more than one file operand, and that check
        // lived only inside their execution paths — so this layer answered
        // ACCEPTED for a form dispatch would refuse, and the census counted it
        // as accepted-but-unproven instead of honestly refused.
        //
        // That is the same shape as the `sed` defect Protection 4 was built to
        // catch: a refusal invisible to every non-executing consumer. Finding
        // it a second time is the argument for this layer existing at all.
        // `wc` is flag-guarded too, but its guard is not the whole story: the
        // selected count set is structure every consumer needs.
        "wc" => ValidatedInvocation::Wc(builtins::validate_wc_argv(args)?),
        // `grep`'s guard is not the whole story either: the context request is
        // structure every consumer needs.
        "grep" => ValidatedInvocation::Grep(builtins::validate_grep_argv(args)?),
        // `ls` carries structured options too, and it had the drift `wc` had:
        // the builtin read `-l` while `validate_flag_guarded_argv` still only
        // knew `-a`/`-A`, so the census believed the long listing was refused
        // while dispatch was already serving it. One parse, one answer.
        "ls" => {
            builtins::validate_ls_argv(args)?;
            ValidatedInvocation::Ls
        }
        "mkdir" => {
            builtins::parse_mkdir_args(args)?;
            ValidatedInvocation::FlagGuarded
        }
        "rm" => {
            builtins::parse_rm_args(args)?;
            ValidatedInvocation::FlagGuarded
        }
        "touch" => {
            builtins::parse_touch_args(args)?;
            ValidatedInvocation::FlagGuarded
        }
        "cp" | "copy" => ValidatedInvocation::Cp(builtins::parse_copy_args(name, args)?),
        "diff" => { coreutils::parse_diff_args(args)?; ValidatedInvocation::Diff },
        "test" | "[" => ValidatedInvocation::Test(builtins::parse_test_invocation(name, args)?),
        "cat" | "head" | "tail" | "uniq" | "du" | "tee" | "mv" => {
            builtins::validate_flag_guarded_argv(name, args)?;
            builtins::reject_extra_operands(name, args)?;
            ValidatedInvocation::FlagGuarded
        }
        // C33: the checksums DO guard their flags (`hash_sum` calls
        // `reject_unknown_flags`), so recording them as `Unguarded` made this
        // census report ACCEPTED for the exact argv dispatch refuses.
        "md5sum" | "sha256sum" => {
            builtins::validate_flag_guarded_argv(name, args)?;
            ValidatedInvocation::FlagGuarded
        }
        // Builtins with no flag guard. Flint genuinely accepts whatever it is
        // given and reads only what it implements, so ACCEPTED is the honest
        // classification — but it is recorded as unguarded, because acceptance
        // proves nothing about support.
        "echo" | "comm"
        | "paste" | "nl" | "seq" | "sleep" | "date" | "basename" | "pwd"
        | "realpath" | "readlink" | "stat" | "rev" | "which" | "type"
        | "kill" | "exit" | "true" | "false" | ":"
        | "fetch" | "curl" | "wget" | "env" | "export" | "unset" | "cd"
        | "move" | "ren" | "rename" | "del" | "erase" | "md" | "dir"
        | "findstr" => ValidatedInvocation::Unguarded,
        _ => ValidatedInvocation::NoValidator,
    })
}
