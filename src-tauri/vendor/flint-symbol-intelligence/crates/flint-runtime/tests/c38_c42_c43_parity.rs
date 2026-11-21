//! Literal C38/C42/C43 CD executed cases (52 rows).
//!
//! Pinned reference: `the_cave/convergence_reference/c38_c42_c43/`
//! `CD_C38_C42_C43_EXECUTION_RECEIPT.md` (10,049 B,
//! sha256 62ec56fed1d9c41c230ee15fb1ff901573d3fc2cbff74ecc4459dc16c3f7dd05),
//! produced on CD HEAD 3813d5a9 with builtins.rs d01e1272 and executor.rs
//! 33dffec7 (test-module probe insert, reverted pristine). All 52 rows
//! OBSERVED under the WS-0 `run_standalone` harness: 35 exact + 7 pattern
//! matches, 6/6 declared write-effects verified, 6 explained deltas, 3
//! error-class confirmations. Machine-readable:
//! `observed_c38_c42_c43_results.json` (53,335 B, sha256 7da9b273...).
//!
//! Host-shape note (CD delta A): the `env` rows' observed stdout includes the
//! WS-0 host seeds (FLINT_ENV_FILTERED=1, TEMP, TMP, USERPROFILE with CD's
//! temp paths). The tested semantics — sorted printing, assignment merge,
//! last-assignment-wins, and no shell-env mutation — are asserted
//! structurally here; byte-equality against CD's temp paths would pin one
//! machine's paths, not the contract.
//!
//! Harness note: default unit tests verify the 300-second clamp with a
//! controllable clock. The real-time ref-c43-06 test is explicitly opt-in.
//! The default 30-second request timeout is kept for every other row.
use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// What one row produced.
#[derive(Debug)]
struct Run {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    error: Option<(ErrorCode, String)>,
}

/// Execute one script in a fresh workspace with the given environment
/// additions and pre-written fixtures. Returns the workspace root so
/// post-run effect assertions can read it, exactly as the CD probe did.
async fn run_row(
    script: &str,
    env: &[(&str, &str)],
    fixtures: &[(&str, &[u8])],
    timeout_secs: u64,
) -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for (path, body) in fixtures {
        let full = root.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, body).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: root.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let limits = ExecutionLimits {
        timeout: Duration::from_secs(timeout_secs),
        ..ExecutionLimits::default()
    };
    let mut environment = BTreeMap::new();
    for (key, value) in env {
        environment.insert(key.to_string(), value.to_string());
    }
    let result = host
        .runtime()
        .execute(ExecutionRequest {
            script: script.to_string(),
            cwd: root.path().into(),
            state_root: state.path().into(),
            environment,
            limits,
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

fn expect_ok(row: &str, run: &Run, status: i32, stdout: &str, stderr: &str) {
    assert!(
        run.error.is_none() && run.status == Some(status)
            && run.stdout == stdout && run.stderr == stderr,
        "{row}: wanted status={status} stdout={stdout:?} stderr={stderr:?}; got {run:?}"
    );
}

fn expect_error(row: &str, run: &Run, code: ErrorCode, message: &str) {
    assert!(
        run.status.is_none() && run.stdout.is_empty() && run.stderr.is_empty()
            && run.error.as_ref().is_some_and(|(c, m)| *c == code && m == message),
        "{row}: wanted {code:?} {message:?}; got {run:?}"
    );
}

fn expect_pattern(row: &str, run: &Run, pattern: &str) {
    let regex = regex::Regex::new(pattern).unwrap();
    assert!(
        run.error.is_none() && regex.is_match(&run.stdout),
        "{row}: wanted /{pattern}/; got stdout={:?} stderr={:?} run={run:?}",
        run.stdout, run.stderr
    );
}

/// The sorted KEY=VALUE contract shared by every `env` print row.
fn expect_env_dump(row: &str, stdout: &str, must_contain: &[&str], must_not_contain: &[&str]) {
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(!lines.is_empty(), "{row}: empty env dump");
    for pair in lines.windows(2) {
        assert!(pair[0] < pair[1], "{row}: env dump not sorted: {lines:?}");
    }
    for key in must_contain {
        assert!(
            lines.iter().any(|line| line.starts_with(&format!("{key}="))),
            "{row}: missing {key} in {lines:?}"
        );
    }
    for key in must_not_contain {
        assert!(
            !lines.iter().any(|line| line.starts_with(&format!("{key}="))),
            "{row}: unexpected {key} in {lines:?}"
        );
    }
}

const LS_LONG_ROW: &str = r"^-rw-\?{6} \? \? \? 1 [A-Z][a-z][a-z] [ 0-9][0-9] [0-9][0-9]:[0-9][0-9] alpha\.txt\n$";

#[tokio::test]
async fn c38_ls_rows_match_the_observed_reference() {
    // ref-c38-01: byte-order sort, plus the touch effects the probe verified.
    let (root, run) = run_row("touch delta.txt Alpha.txt gamma.txt Beta.txt; ls", &[], &[], 30).await;
    expect_ok("ref-c38-01", &run, 0, "Alpha.txt\nBeta.txt\ndelta.txt\ngamma.txt\n", "");
    for name in ["delta.txt", "Alpha.txt", "gamma.txt", "Beta.txt"] {
        assert!(root.path().join(name).exists(), "ref-c38-01 effect {name}");
    }

    // ref-c38-02: long single-file row (dynamic date -> pattern).
    let (_, run) = run_row("ls -l alpha.txt", &[], &[("alpha.txt", b"A")], 30).await;
    expect_pattern("ref-c38-02", &run, LS_LONG_ROW);

    // ref-c38-03: full-iso with nanosecond precision and numeric offset.
    let (_, run) = run_row(
        "ls -l --time-style=full-iso d",
        &[],
        &[("d/f.bin", b"\x01\x02\x03")],
        30,
    ).await;
    expect_pattern(
        "ref-c38-03",
        &run,
        r"^-rw-\?{6} \? \? \? 3 [0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{9} [+-][0-9]{4} f\.bin\n$",
    );

    // ref-c38-04: custom strftime.
    let (_, run) = run_row("ls -l --time-style=+%Y alpha.txt", &[], &[("alpha.txt", b"A")], 30).await;
    expect_pattern("ref-c38-04", &run, r"^-rw-\?{6} \? \? \? 1 [0-9]{4} alpha\.txt\n$");

    // ref-c38-05: locale keyword refused with the observed message.
    let (_, run) = run_row("ls --time-style=locale", &[], &[], 30).await;
    expect_error(
        "ref-c38-05",
        &run,
        ErrorCode::UnsupportedConstruct,
        "Flint does not support ls --time-style=locale; supported: full-iso or +FORMAT; rewrite using the supported batch-shell subset",
    );

    // ref-c38-06: unknown flag refused with the observed supported list.
    let (_, run) = run_row("ls -R", &[], &[], 30).await;
    expect_error(
        "ref-c38-06",
        &run,
        ErrorCode::UnsupportedConstruct,
        "Flint does not support ls flag -R (supported: -a --all -A --almost-all -l --long -d --directory -t -1); rewrite using the supported batch-shell subset",
    );

    // ref-c38-07: missing operand is a status-2 result.
    let (_, run) = run_row("ls no-such-file.txt", &[], &[], 30).await;
    expect_ok(
        "ref-c38-07",
        &run,
        2,
        "",
        "ls: cannot access 'no-such-file.txt': No such file or directory\n",
    );

    // ref-c38-08: -a includes . and ..
    let (_, run) = run_row("ls -a .", &[], &[(".hidden", b"h"), ("alpha.txt", b"a")], 30).await;
    expect_ok("ref-c38-08", &run, 0, ".\n..\n.hidden\nalpha.txt\n", "");

    // ref-c38-09: -A excludes them.
    let (_, run) = run_row("ls -A .", &[], &[(".hidden", b"h"), ("alpha.txt", b"a")], 30).await;
    expect_ok("ref-c38-09", &run, 0, ".hidden\nalpha.txt\n", "");

    // ref-c38-10: -t newest-first, plus the touch effects.
    let (root, run) = run_row(
        "touch old.txt; sleep 0.05; touch new.txt; ls -t",
        &[],
        &[],
        30,
    ).await;
    expect_ok("ref-c38-10", &run, 0, "new.txt\nold.txt\n", "");
    for name in ["old.txt", "new.txt"] {
        assert!(root.path().join(name).exists(), "ref-c38-10 effect {name}");
    }

    // ref-c38-11: multi-operand sections.
    let (_, run) = run_row(
        "ls top.txt sub",
        &[],
        &[("top.txt", b"1\n"), ("sub/f.txt", b"f\n")],
        30,
    ).await;
    expect_ok("ref-c38-11", &run, 0, "top.txt\n\nsub:\nf.txt\n", "");

    // ref-c38-12: directory self.
    let (_, run) = run_row("ls -d sub", &[], &[("sub/f.txt", b"f\n")], 30).await;
    expect_ok("ref-c38-12", &run, 0, "sub\n", "");

    // ref-c38-13: long directory-self row, size zero.
    let (_, run) = run_row("ls -ld sub", &[], &[("sub/f.txt", b"f\n")], 30).await;
    expect_pattern(
        "ref-c38-13",
        &run,
        r"^drwx\?{6} \? \? \? 0 [A-Z][a-z][a-z] [ 0-9][0-9] [0-9][0-9]:[0-9][0-9] sub\n$",
    );

    // ref-c38-14: executable-by-extension, case-insensitive (11 bytes).
    let (_, run) = run_row("ls -l tool.CMD", &[], &[("tool.CMD", b"@echo off\r\n")], 30).await;
    expect_pattern(
        "ref-c38-14",
        &run,
        r"^-rwx\?{6} \? \? \? 11 [A-Z][a-z][a-z] [ 0-9][0-9] [0-9][0-9]:[0-9][0-9] tool\.CMD\n$",
    );
}

#[tokio::test]
async fn c42_which_type_env_rows_match_the_observed_reference() {
    // ref-c42-01..06: which semantics, including the status quirk.
    let (_, run) = run_row("which echo", &[], &[], 30).await;
    expect_ok("ref-c42-01", &run, 0, "", "which: echo is a Flint builtin, not a file\n");
    let (_, run) = run_row("which", &[], &[], 30).await;
    expect_ok("ref-c42-02", &run, 1, "", "");
    let (_, run) = run_row("which frobnicate", &[], &[], 30).await;
    expect_ok("ref-c42-03", &run, 1, "", "");
    let (_, run) = run_row("which echo frobnicate", &[], &[], 30).await;
    expect_ok("ref-c42-04", &run, 0, "", "which: echo is a Flint builtin, not a file\n");
    let (_, run) = run_row("which -a echo", &[], &[], 30).await;
    expect_ok("ref-c42-05", &run, 0, "", "which: echo is a Flint builtin, not a file\n");
    let (_, run) = run_row("which git", &[], &[], 30).await;
    expect_ok("ref-c42-06", &run, 1, "", "");

    // ref-c42-07..09: type reports on stdout.
    let (_, run) = run_row("type echo", &[], &[], 30).await;
    expect_ok("ref-c42-07", &run, 0, "echo is a Flint builtin\n", "");
    let (_, run) = run_row("type frobnicate", &[], &[], 30).await;
    expect_ok("ref-c42-08", &run, 1, "frobnicate: not found\n", "");
    let (_, run) = run_row("type echo frobnicate", &[], &[], 30).await;
    expect_ok("ref-c42-09", &run, 1, "echo is a Flint builtin\nfrobnicate: not found\n", "");

    // ref-c42-10: bare env prints the environment sorted. The host-seed set
    // is host shape (CD delta A); the sorted contract and the seeded values
    // are the tested semantics.
    let (_, run) = run_row("env", &[("B_VAR", "2"), ("A_VAR", "1")], &[], 30).await;
    expect_ok("ref-c42-10", &run, 0, &run.stdout, "");
    expect_env_dump("ref-c42-10", &run.stdout, &["A_VAR", "B_VAR", "FLINT_ENV_FILTERED"], &[]);

    // ref-c42-11: assignments merge into the printed dump, sorted.
    let (_, run) = run_row("env Z=3 A=1", &[("B_VAR", "2")], &[], 30).await;
    expect_ok("ref-c42-11", &run, 0, &run.stdout, "");
    expect_env_dump("ref-c42-11", &run.stdout, &["A", "B_VAR", "Z"], &[]);

    // ref-c42-12: env Q=1 prints Q=1 but does NOT mutate the shell env — the
    // following printf expands $Q to empty and prints a blank line.
    let (_, run) = run_row("env Q=1; printf '%s\\n' $Q", &[], &[], 30).await;
    expect_ok("ref-c42-12", &run, 0, &run.stdout, "");
    assert!(
        run.stdout.ends_with("\n\n"),
        "ref-c42-12: expected the dump followed by one blank line, got {:?}",
        run.stdout
    );
    let dump = &run.stdout[..run.stdout.len() - 1];
    expect_env_dump("ref-c42-12", dump, &["Q", "FLINT_ENV_FILTERED"], &[]);

    // ref-c42-13: last assignment wins.
    let (_, run) = run_row("env K=1 K=2", &[], &[], 30).await;
    expect_ok("ref-c42-13", &run, 0, &run.stdout, "");
    expect_env_dump("ref-c42-13", &run.stdout, &["K"], &[]);
    assert!(
        run.stdout.contains("K=2\n") && !run.stdout.contains("K=1\n"),
        "ref-c42-13: last assignment must win, got {:?}",
        run.stdout
    );

    // ref-c42-14: the policy notice, byte-exact against the observed text.
    let (_, run) = run_row("env --policy", &[], &[], 30).await;
    expect_ok("ref-c42-14", &run, 0, ENV_POLICY_NOTICE, "");

    // ref-c42-15: a flag word as the child command refuses as observed.
    let (_, run) = run_row("env -u FOO echo hi", &[("FOO", "1")], &[], 30).await;
    expect_error(
        "ref-c42-15",
        &run,
        ErrorCode::CapabilityDenied,
        "invalid capability name for Flint projection: \"-u\"",
    );

    // ref-c42-16: the overlay reaches the builtin child.
    let (_, run) = run_row("env FOO=bar echo hi", &[], &[], 30).await;
    expect_ok("ref-c42-16", &run, 0, "hi\n", "");
}

/// The `env --policy` notice, byte-identical to the executed CD reference
/// (receipt ref-c42-14, observed 2026-10-15).
const ENV_POLICY_NOTICE: &str = r#"Flint runs commands in a sanitized environment: the host environment is
cleared and repopulated from a fixed allowlist. A variable absent here may
still be defined on the host. This is a filter, not a missing tool.

Allowed through to child processes:
  SystemRoot
  WINDIR
  TEMP
  TMP
  USERPROFILE
  HOME
  APPDATA
  LOCALAPPDATA
  LANG
  LC_ALL
  TERM
  ProgramFiles
  ProgramFiles(x86)
  ProgramW6432
  ProgramData
  CommonProgramFiles
  CommonProgramFiles(x86)
  CommonProgramW6432
  SystemDrive
  COMSPEC
  PATHEXT
  PROCESSOR_ARCHITECTURE
  NUMBER_OF_PROCESSORS
  CARGO_HOME
  RUSTUP_HOME
  VSINSTALLDIR
  VCINSTALLDIR
  VCToolsInstallDir
  WindowsSdkDir
  WindowsSDKVersion
  WindowsSdkVerBinPath
  LIB
  INCLUDE
  LIBPATH
  LIBCLANG_PATH
  CC
  CXX
  AR
  CMAKE
  CMAKE_GENERATOR
  CMAKE_TOOLCHAIN_FILE
  CMAKE_BUILD_PARALLEL_LEVEL
  SHERPA_ONNX_ARCHIVE_DIR
  SHERPA_ONNX_LIB_DIR

PATH contains Flint command aliases, healthy approved program directories,
and Windows system directories for native child-tool discovery. Flint
command heads still require their own manifest grants. The host PATH is
not inherited; native descendants retain the root process restrictions.
FLINT_ENV_FILTERED=1 marks any environment Flint has filtered.
"#;

#[tokio::test]
async fn c43_sleep_date_seq_rows_match_the_observed_reference() {
    // ref-c43-01/02: bounded sleeps, plain and s-suffixed.
    let (_, run) = run_row("sleep 0.05", &[], &[], 30).await;
    expect_ok("ref-c43-01", &run, 0, "", "");
    let (_, run) = run_row("sleep 0.05s", &[], &[], 30).await;
    expect_ok("ref-c43-02", &run, 0, "", "");

    // ref-c43-03: missing operand is a status-1 result.
    let (_, run) = run_row("sleep", &[], &[], 30).await;
    expect_ok("ref-c43-03", &run, 1, "", "sleep: missing operand\n");

    // ref-c43-04: invalid interval refuses as ExecutionFailed.
    let (_, run) = run_row("sleep abc", &[], &[], 30).await;
    expect_error("ref-c43-04", &run, ErrorCode::ExecutionFailed, "sleep: invalid time interval: abc");

    // ref-c43-05: negative clamps to zero.
    let (_, run) = run_row("sleep -5", &[], &[], 30).await;
    expect_ok("ref-c43-05", &run, 0, "", "");

    // ref-c43-07: timeout cancels sleep with status 124 — and quickly.
    let start = Instant::now();
    let (_, run) = run_row("timeout 1 sleep 30", &[], &[], 30).await;
    expect_ok("ref-c43-07", &run, 124, "", "");
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "ref-c43-07: cancellation did not happen promptly: {:?}",
        start.elapsed()
    );

    // ref-c43-08: nested timeout narrows (the 1s layer fires inside the 5s).
    let start = Instant::now();
    let (_, run) = run_row("timeout 5 timeout 1 sleep 30", &[], &[], 30).await;
    expect_ok("ref-c43-08", &run, 124, "", "");
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "ref-c43-08: nested narrowing did not happen promptly: {:?}",
        start.elapsed()
    );

    // ref-c43-09: default local rendering (dynamic timestamp -> pattern,
    // with the observed colon-bearing offset that the CD matrix regex
    // could not match — delta C).
    let (_, run) = run_row("date", &[], &[], 30).await;
    expect_pattern(
        "ref-c43-09",
        &run,
        r"^[A-Z][a-z][a-z] [A-Z][a-z][a-z] [ 0-9][0-9] [0-9]{2}:[0-9]{2}:[0-9]{2} [+-][0-9]{2}:[0-9]{2} [0-9]{4}\n$",
    );

    // ref-c43-10: UTC with a custom format.
    let (_, run) = run_row("date -u +%Y-%m-%dT%H:%M:%SZ", &[], &[], 30).await;
    expect_pattern(
        "ref-c43-10",
        &run,
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z\n$",
    );

    // ref-c43-11: %N nanoseconds.
    let (_, run) = run_row("date -u +%N", &[], &[], 30).await;
    expect_pattern("ref-c43-11", &run, r"^[0-9]{9}\n$");

    // ref-c43-12/13: refusals with the observed messages.
    let (_, run) = run_row("date +%Q", &[], &[], 30).await;
    expect_error("ref-c43-12", &run, ErrorCode::UnsupportedConstruct, "date does not support %Q");
    let (_, run) = run_row("date --json", &[], &[], 30).await;
    expect_error(
        "ref-c43-13",
        &run,
        ErrorCode::UnsupportedConstruct,
        "date supports -u and +FORMAT; got --json",
    );

    // ref-c43-14..17: the seq forms.
    let (_, run) = run_row("seq 3", &[], &[], 30).await;
    expect_ok("ref-c43-14", &run, 0, "1\n2\n3\n", "");
    let (_, run) = run_row("seq 2 5", &[], &[], 30).await;
    expect_ok("ref-c43-15", &run, 0, "2\n3\n4\n5\n", "");
    let (_, run) = run_row("seq 0 0.5 1", &[], &[], 30).await;
    expect_ok("ref-c43-16", &run, 0, "0\n0.5\n1\n", "");
    let (_, run) = run_row("seq 5 -1 1", &[], &[], 30).await;
    expect_ok("ref-c43-17", &run, 0, "5\n4\n3\n2\n1\n", "");

    // ref-c43-18/19: zero increment and too many operands are shell results.
    let (_, run) = run_row("seq 1 0 5", &[], &[], 30).await;
    expect_ok("ref-c43-18", &run, 1, "", "seq: increment must not be zero\n");
    let (_, run) = run_row("seq 1 2 3 4", &[], &[], 30).await;
    expect_ok("ref-c43-19", &run, 1, "", "seq: expected 1-3 numeric operands\n");

    // ref-c43-20: invalid operand refuses as ExecutionFailed.
    let (_, run) = run_row("seq a", &[], &[], 30).await;
    expect_error("ref-c43-20", &run, ErrorCode::ExecutionFailed, "seq: invalid numeric operand");

    // ref-c43-21: the recorded SCRIPT is authoritative (delta D — the CD
    // matrix's expected value belonged to a different script).
    use std::fmt::Write;
    let mut expected = String::new();
    for value in 0..=210 { writeln!(expected, "{value}").unwrap(); }
    let (_, run) = run_row("seq 0 210", &[], &[], 30).await;
    expect_ok("ref-c43-21", &run, 0, &expected, "");

    // ref-c43-22: the million-line cap refuses as ExecutionFailed.
    let (_, run) = run_row("seq 1 1000001", &[], &[], 30).await;
    expect_error(
        "ref-c43-22",
        &run,
        ErrorCode::ExecutionFailed,
        "seq output exceeds the 1,000,000-line builtin cap",
    );
}

/// ref-c43-06, executed for real: the 300-second upper bound clamps a
/// 3600-second request and the sleep actually runs. CD observed 305.89s
/// wall for this row; the request timeout here is raised past the clamp for
/// the same reason CD's harness raised it. This is the one deliberately
/// slow test in the suite.
#[tokio::test]
#[ignore = "manual real-time timing check (~300 seconds); default tests use a controllable clock"]
async fn ref_c43_06_sleep_clamp_300_executed_for_real() {
    let start = Instant::now();
    let (_, run) = run_row("sleep 3600", &[], &[], 400).await;
    let elapsed = start.elapsed();
    expect_ok("ref-c43-06", &run, 0, "", "");
    assert!(
        elapsed >= Duration::from_secs(295),
        "ref-c43-06: the clamp did not bound the sleep ({elapsed:?}) — a 3600s request must run ~300s"
    );
    assert!(
        elapsed < Duration::from_secs(330),
        "ref-c43-06: the clamp did not engage ({elapsed:?}) — a 3600s request must not run 3600s"
    );
}
