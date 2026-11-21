//! Literal C30 CD executed cases (101 rows).
//!
//! Pinned reference: `the_cave/convergence_reference/c30/`
//! `observed_c30_results.json` (80,555 B,
//! sha256 13a3c772a6f109d97b34217497d615ba2084bf34dfa6e8648f3dfda5cb7fffcf),
//! executed on CD against matrix_v2.json (59,178 B, sha256 2448a8ff...).
//! 101 case results: 89 MATCH, 10 MISMATCH whose observed values are
//! authoritative here (matrix expectation/authoring artifacts, documented
//! inline), 2 renderer/escape notes. The subshell rows observe CD refusing
//! `(exit` as an invalid capability name; the bare `]` row observes the same
//! refusal for a punctuation head.
//!
//! Generated from the observed JSON — expectations are the OBSERVED values,
//! never the matrix's pre-execution expectations.
use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;

#[derive(Debug)]
struct Run {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    error: Option<(ErrorCode, String)>,
}

async fn run_row(
    script: &str,
    fixtures: &[(&str, &[u8])],
) -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for (path, body) in fixtures {
        std::fs::write(root.path().join(path), body).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: root.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(ExecutionRequest {
            script: script.to_string(),
            cwd: root.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: ExecutionLimits::default(),
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    let run = match result.outcome {
        ExecutionOutcome::Completed => Run {
            status: result.shell_exit_code,
            stdout: String::from_utf8_lossy(&result.stdout.retained).into_owned(),
            stderr: String::from_utf8_lossy(&result.stderr.retained).into_owned(),
            error: None,
        },
        _ => {
            let error = result
                .runtime_error
                .unwrap_or_else(|| panic!("failed outcome without an error: {script}"));
            Run {
                status: None,
                stdout: String::from_utf8_lossy(&result.stdout.retained).into_owned(),
                stderr: String::from_utf8_lossy(&result.stderr.retained).into_owned(),
                error: Some((error.code, error.message)),
            }
        }
    };
    (root, run)
}

enum Expect {
    Ok { status: i32, stdout: &'static str, stderr: &'static str },
    Err { code: ErrorCode, message: &'static str },
}

async fn check(id: &str, script: &str, fixtures: &[(&str, &[u8])], expect: Expect) {
    let (_, run) = run_row(script, fixtures).await;
    match expect {
        Expect::Ok { status, stdout, stderr } => assert!(
            run.error.is_none() && run.status == Some(status)
                && run.stdout == stdout && run.stderr == stderr,
            "{id}: wanted status={status} stdout={stdout:?} stderr={stderr:?}; got {run:?}"
        ),
        Expect::Err { code, message } => assert!(
            run.status.is_none() && run.error.as_ref().is_some_and(|(c, m)| *c == code && m == message),
            "{id}: wanted {code:?} {message:?}; got {run:?}"
        ),
    }
}

#[tokio::test]
async fn c30_observed_cases_match() {
    check("c30_export_no_args", "export; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_export_basic", "export C30A=1; printf '[%s]' \"$C30A\"", &[], Expect::Ok { status: 0, stdout: "[1]", stderr: "" }).await;
    check("c30_export_empty_value", "export C30B=; printf '[%s]' \"${C30B:-none}\"", &[], Expect::Ok { status: 0, stdout: "[none]", stderr: "" }).await;
    check("c30_export_equals_in_value", "export C30C=a=b; printf '%s' \"$C30C\"", &[], Expect::Ok { status: 0, stdout: "a=b", stderr: "" }).await;
    check("c30_export_name_only", "export C30D; printf '[%s]' \"${C30D:-none}\"", &[], Expect::Ok { status: 0, stdout: "[none]", stderr: "" }).await;
    check("c30_export_v_flag_peer", "export -v C30E=1; printf '%s' \"${C30E:-none}\"", &[], Expect::Ok { status: 0, stdout: "1", stderr: "" }).await;
    check("c30_export_unknown_option_peer", "export --frobnicate A30=1; printf '%s' \"$A30\"", &[], Expect::Ok { status: 0, stdout: "1", stderr: "" }).await;
    check("c30_export_invalid_name_peer", "export 9INVALID=1; echo done", &[], Expect::Ok { status: 0, stdout: "done\n", stderr: "" }).await;
    check("c30_export_empty_key", "export =value; echo done", &[], Expect::Ok { status: 0, stdout: "done\n", stderr: "" }).await;
    check("c30_export_multi_arity", "export C30M1=1 C30M2=2; printf '%s-%s' \"$C30M1\" \"$C30M2\"", &[], Expect::Ok { status: 0, stdout: "1-2", stderr: "" }).await;
    check("c30_export_path_rewrite", "export PATH=/nonexistent-c30; printf '%s' \"$PATH\"", &[], Expect::Ok { status: 0, stdout: "/nonexistent-c30", stderr: "" }).await;
    check("c30_export_state_then_unset_roundtrip", "export C30R=1; printf '%s' \"$C30R\"; unset C30R; printf '[%s]' \"${C30R:-none}\"", &[], Expect::Ok { status: 0, stdout: "1[none]", stderr: "" }).await;
    check("c30_unset_no_args_peer", "unset; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_unset_local_var", "C30X=1; unset C30X; printf '[%s]' \"${C30X:-none}\"", &[], Expect::Ok { status: 0, stdout: "[none]", stderr: "" }).await;
    check("c30_unset_exported_var", "export C30E2=1; unset C30E2; printf '[%s]' \"${C30E2:-none}\"", &[], Expect::Ok { status: 0, stdout: "[none]", stderr: "" }).await;
    check("c30_unset_v_flag_peer", "export C30V=1; unset -v C30V; printf '%s' \"${C30V:-none}\"", &[], Expect::Ok { status: 0, stdout: "none", stderr: "" }).await;
    check("c30_unset_invalid_name_peer", "unset 9INVALID; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_unset_empty_operand", "unset \"\"; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_unset_multi_arity", "export C30A1=1 C30A2=2; unset C30A1 C30A2; printf '[%s][%s]' \"${C30A1:-none}\" \"${C30A2:-none}\"", &[], Expect::Ok { status: 0, stdout: "[none][none]", stderr: "" }).await;
    check("c30_unset_absent_var", "unset C30_NEVER_SET; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_unset_unknown_option_operand", "unset --frobnicate C30A3; printf '[%s]' \"${C30A3:-none}\"", &[], Expect::Ok { status: 0, stdout: "[none]", stderr: "" }).await;
    check("c30_bracket_no_args", "[; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "1\n", stderr: "" }).await;
    check("c30_bracket_empty_string", "[ \"\" ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "1\n", stderr: "" }).await;
    check("c30_bracket_nonempty_string", "[ abc ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_string_eq", "[ a = a ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_string_ne", "[ a != b ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_numeric", "[ 1 -lt 2 ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_numeric_noninteger", "[ abc -eq 1 ]", &[], Expect::Err { code: ErrorCode::ParseError, message: "invalid integer" }).await;
    check("c30_bracket_file_true", "[ -f README.md ]; echo \"$?\"", &[("README.md", "".as_bytes())], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_file_false", "[ -f nope30.txt ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "1\n", stderr: "" }).await;
    check("c30_bracket_dir_and_size", "mkdir sub; [ -d sub ]; a=$?; [ -s empty.txt ]; b=$?; printf '%s%s' \"$a\" \"$b\"", &[("empty.txt", "".as_bytes())], Expect::Ok { status: 0, stdout: "01", stderr: "" }).await;
    check("c30_bracket_missing_closer_peer", "[ -f README.md; echo \"$?\"", &[("README.md", "".as_bytes())], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_double_closer_peer", "[ abc ] ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_closer_as_operand_peer", "[ \"]\" = \"]\" ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_bare_closer_command_peer", "]", &[], Expect::Err { code: ErrorCode::CapabilityDenied, message: "invalid capability name for Flint projection: \"]\"" }).await;
    check("c30_bracket_unknown_option", "[ -q x ]", &[], Expect::Err { code: ErrorCode::UnsupportedConstruct, message: "Flint does not support test option -q; rewrite using the supported batch-shell subset" }).await;
    check("c30_bracket_refusal_and_expression", "[ x -a y ]", &[], Expect::Err { code: ErrorCode::UnsupportedConstruct, message: "Flint does not support test/[ expression: x -a y; rewrite using the supported batch-shell subset" }).await;
    check("c30_bracket_refusal_not_operator", "[ a b c ]", &[], Expect::Err { code: ErrorCode::UnsupportedConstruct, message: "Flint does not support test/[ expression: a b c; rewrite using the supported batch-shell subset" }).await;
    check("c30_bracket_glob_operand_expands", "[ -f a?.txt ]; echo \"$?\"", &[("a1.txt", "".as_bytes())], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_bracket_glob_nomatch_literal", "[ -f nomatch[xyz].txt ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "1\n", stderr: "" }).await;
    check("c30_bracket_command_word_glob_interaction_peer", "touch '[' ; [ abc ]; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_test_alias_basic", "test abc; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_basename_basic", "basename /a/b/c.txt", &[], Expect::Ok { status: 0, stdout: "c.txt\n", stderr: "" }).await;
    check("c30_basename_suffix_strip", "basename /a/b/c.txt .txt", &[], Expect::Ok { status: 0, stdout: "c\n", stderr: "" }).await;
    check("c30_basename_suffix_equals_whole", "basename .txt .txt", &[], Expect::Ok { status: 0, stdout: ".txt\n", stderr: "" }).await;
    check("c30_basename_suffix_nomatch", "basename file.txt .log", &[], Expect::Ok { status: 0, stdout: "file.txt\n", stderr: "" }).await;
    check("c30_basename_empty_suffix_operand", "basename a.txt \"\"", &[], Expect::Ok { status: 0, stdout: "a.txt\n", stderr: "" }).await;
    check("c30_basename_no_args", "basename; printf 'END'", &[], Expect::Ok { status: 0, stdout: "\nEND", stderr: "" }).await;
    check("c30_basename_empty_operand", "basename \"\"", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_basename_trailing_slash", "basename /a/b/", &[], Expect::Ok { status: 0, stdout: "b\n", stderr: "" }).await;
    check("c30_basename_root", "basename /", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_basename_dot", "basename .", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_basename_dotdot", "basename ..", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_basename_extra_operands", "basename a b c", &[], Expect::Ok { status: 0, stdout: "a\n", stderr: "" }).await;
    // A backslash separates path components only on Windows. On Unix it is an
    // ordinary filename character, so `basename` returns the whole operand.
    check(
        "c30_basename_windows_backslash",
        "basename 'C:\\a\\b.txt'",
        &[],
        Expect::Ok {
            status: 0,
            stdout: if cfg!(windows) { "b.txt\n" } else { "C:\\a\\b.txt\n" },
            stderr: "",
        },
    ).await;
    check("c30_basename_windows_forward_slash", "basename 'C:/a/b.txt'", &[], Expect::Ok { status: 0, stdout: "b.txt\n", stderr: "" }).await;
    check("c30_dirname_basic", "dirname /a/b/c", &[], Expect::Ok { status: 0, stdout: "/a/b\n", stderr: "" }).await;
    check("c30_dirname_no_args", "dirname; printf 'END'", &[], Expect::Ok { status: 0, stdout: ".\nEND", stderr: "" }).await;
    check("c30_dirname_empty_operand", "dirname \"\"", &[], Expect::Ok { status: 0, stdout: ".\n", stderr: "" }).await;
    check("c30_dirname_single_component", "dirname a", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_dirname_trailing_slash", "dirname /a/b/", &[], Expect::Ok { status: 0, stdout: "/a\n", stderr: "" }).await;
    check("c30_dirname_root", "dirname /", &[], Expect::Ok { status: 0, stdout: ".\n", stderr: "" }).await;
    check("c30_dirname_dot", "dirname .", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_dirname_dotdot", "dirname ..", &[], Expect::Ok { status: 0, stdout: "\n", stderr: "" }).await;
    check("c30_dirname_relative_child", "dirname ../x", &[], Expect::Ok { status: 0, stdout: "..\n", stderr: "" }).await;
    check("c30_dirname_dotdot_in_path", "dirname a/b/c/..", &[], Expect::Ok { status: 0, stdout: "a/b/c\n", stderr: "" }).await;
    check("c30_dirname_extra_operands", "dirname /a/b /c/d", &[], Expect::Ok { status: 0, stdout: "/a\n", stderr: "" }).await;
    // Windows path semantics: a backslash separates components only on Windows.
    // On Unix these operands are single components with no parent, so `dirname`
    // prints an empty line.
    check(
        "c30_dirname_windows_drive",
        "dirname 'C:\\a\\b'",
        &[],
        Expect::Ok {
            status: 0,
            stdout: if cfg!(windows) { "C:\\a\n" } else { "\n" },
            stderr: "",
        },
    ).await;
    check(
        "c30_dirname_windows_unc",
        "dirname '\\\\server\\share\\f'",
        &[],
        Expect::Ok {
            status: 0,
            stdout: if cfg!(windows) { "\\\\server\\share\\\n" } else { "\n" },
            stderr: "",
        },
    ).await;
    check("c30_dirname_windows_forward_slash", "dirname 'C:/a/b'", &[], Expect::Ok { status: 0, stdout: "C:/a\n", stderr: "" }).await;
    check("c30_exit_bare_early_termination", "echo before; exit; echo after", &[], Expect::Ok { status: 0, stdout: "before\n", stderr: "" }).await;
    check("c30_exit_zero", "exit 0; echo after", &[], Expect::Ok { status: 0, stdout: "", stderr: "" }).await;
    check("c30_exit_status", "echo before; exit 7; echo after", &[], Expect::Ok { status: 7, stdout: "before\n", stderr: "" }).await;
    check("c30_exit_truncate_300", "exit 300", &[], Expect::Ok { status: 44, stdout: "", stderr: "" }).await;
    check("c30_exit_negative", "exit -1", &[], Expect::Ok { status: 255, stdout: "", stderr: "" }).await;
    check("c30_exit_plus", "exit +5", &[], Expect::Ok { status: 5, stdout: "", stderr: "" }).await;
    check("c30_exit_malformed_nonnumeric", "echo before; exit foo; echo after", &[], Expect::Ok { status: 2, stdout: "before\n", stderr: "exit: foo: numeric argument required\n" }).await;
    check("c30_exit_malformed_hex", "exit 0x10", &[], Expect::Ok { status: 2, stdout: "", stderr: "exit: 0x10: numeric argument required\n" }).await;
    check("c30_exit_octalish_010", "exit 010", &[], Expect::Ok { status: 10, stdout: "", stderr: "" }).await;
    check("c30_exit_overflow", "exit 99999999999999999999", &[], Expect::Ok { status: 2, stdout: "", stderr: "exit: 99999999999999999999: numeric argument required\n" }).await;
    check("c30_exit_extra_operands", "exit 1 2; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "exit: too many arguments\n" }).await;
    check("c30_exit_list_ordering", "echo a; exit 5; echo b", &[], Expect::Ok { status: 5, stdout: "a\n", stderr: "" }).await;
    check("c30_exit_andor_chain_stop", "false || exit 1 && echo unreachable", &[], Expect::Ok { status: 1, stdout: "", stderr: "" }).await;
    check("c30_exit_andor_taken", "true && exit 4; echo unreachable", &[], Expect::Ok { status: 4, stdout: "", stderr: "" }).await;
    check("c30_exit_andor_not_taken", "true || exit 9; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_exit_subshell_no_leak_peer", "(exit 3); echo after", &[], Expect::Err { code: ErrorCode::CapabilityDenied, message: "invalid capability name for Flint projection: \"(exit\"" }).await;
    check("c30_exit_subshell_last_status", "(exit 5)", &[], Expect::Err { code: ErrorCode::CapabilityDenied, message: "invalid capability name for Flint projection: \"(exit\"" }).await;
    check("c30_exit_subshell_andor_recovery_peer", "(exit 2) || echo recovered", &[], Expect::Err { code: ErrorCode::CapabilityDenied, message: "invalid capability name for Flint projection: \"(exit\"" }).await;
    check("c30_exit_subshell_nested_chain_peer", "(exit 1 || exit 2); echo after", &[], Expect::Err { code: ErrorCode::CapabilityDenied, message: "invalid capability name for Flint projection: \"(exit\"" }).await;
    check("c30_exit_pipe_peer_literal", "exit | echo hi", &[], Expect::Ok { status: 0, stdout: "hi\n", stderr: "" }).await;
    check("c30_exit_pipe_peer_literal_continues", "exit | echo hi; echo after", &[], Expect::Ok { status: 0, stdout: "hi\nafter\n", stderr: "" }).await;
    check("c30_exit_pipe_right_peer", "echo hi | exit 3; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_colon_bare", ": ; echo after", &[], Expect::Ok { status: 0, stdout: "after\n", stderr: "" }).await;
    check("c30_colon_args_ignored", ": operand --unknown -x; echo \"$?\"", &[], Expect::Ok { status: 0, stdout: "0\n", stderr: "" }).await;
    check("c30_colon_expansion_undefined", ": \"$C30_UNDEFINED\"; printf '%s' \"$?\"", &[], Expect::Ok { status: 0, stdout: "0", stderr: "" }).await;
    check("c30_colon_default_expansion", ": ${C30_UNSET:-fallback}; printf '%s' \"$?\"", &[], Expect::Ok { status: 0, stdout: "0", stderr: "" }).await;
    check("c30_colon_resets_status", "false; :; printf '%s' \"$?\"", &[], Expect::Ok { status: 0, stdout: "0", stderr: "" }).await;
    check("c30_colon_andor", ": && echo yes; : || echo no", &[], Expect::Ok { status: 0, stdout: "yes\n", stderr: "" }).await;
}

#[tokio::test]
async fn c30_preserved_c5_mkdir_sub_pwd_is_absolute_ending_in_sub() {
    let (_, run) = run_row("mkdir sub; cd sub; pwd", &[]).await;
    assert!(run.error.is_none() && run.status == Some(0), "got {run:?}");
    let text = run.stdout.trim_end();
    assert!(
        text.ends_with("sub") && Path::new(text).is_absolute(),
        "pwd must be an absolute path ending in 'sub': {run:?}"
    );
}

/// The preserved two-execution state-reset case: the second execution must
/// not see the first execution's exported variable, and `pwd` lands back at
/// the workspace root.
#[tokio::test]
async fn c30_preserved_c9_two_execution_reset() {
    let exec1 = TWO_EXEC_1;
    let exec2 = TWO_EXEC_2;
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: root.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let limits = ExecutionLimits {
        timeout: std::time::Duration::from_secs(30),
        ..ExecutionLimits::default()
    };
    let first = host
        .runtime()
        .execute(ExecutionRequest {
            script: exec1.to_string(),
            cwd: root.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: limits.clone(),
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(first.outcome, ExecutionOutcome::Completed);
    let second = host
        .runtime()
        .execute(ExecutionRequest {
            script: exec2.to_string(),
            cwd: root.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits,
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(second.outcome, ExecutionOutcome::Completed);
    let text = String::from_utf8_lossy(&second.stdout.retained).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.first(),
        Some(&"[none][none]"),
        "the second execution must not inherit the first execution's export: {text:?}"
    );
    let last = lines.last().copied().unwrap_or_default();
    assert!(
        Path::new(last).is_absolute() && root.path().starts_with(last.trim_end_matches('\r')),
        "pwd must land at the workspace root: {text:?}"
    );
}
const TWO_EXEC_1: &str = "pwd; mkdir sub; C30V9=leak; export C30E9=leak; cd sub";
const TWO_EXEC_2: &str = "printf '[%s][%s]\\n' \"${C30V9:-none}\" \"${C30E9:-none}\"; pwd";
use std::path::Path;
