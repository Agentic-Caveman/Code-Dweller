//! C23 / D-09: assignment, environment, and PWD semantics converged with
//! embedded Flint.
//!
//! The observable contract is five dimensions (plan row C23): ordering,
//! persistence, PWD, auth, isolation. Ordering/persistence/status live in
//! `assignment_contract.rs` (transferred from the embedded status matrix);
//! this file owns the C23 surfaces that were missing on this side:
//!
//! - FLINT-ENV-001: the `${FLINT_ENV_FILTERED}` marker and the stderr notice
//!   that names a withheld-but-host-defined variable, both byte-identical to
//!   the embedded implementation.
//! - PWD: a successful `cd` publishes the directory into the shell's PWD
//!   (and only `cd` does; assignments never move the real directory).
//! - Isolation: shell variables, PWD, and cwd never survive into the next
//!   execution against the same state root, while the marker is re-seeded.
//!
//! Auth (an assignment prefix never changes the dispatched command's
//! authorization) is pinned on both refusal shapes in `assignment_contract.rs`.

use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;

async fn run(script: &str) -> flint_runtime::ExecutionResult {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    host.runtime()
        .execute(ExecutionRequest {
            script: script.into(),
            cwd: workspace.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: ExecutionLimits {
                timeout: std::time::Duration::from_secs(10),
                ..ExecutionLimits::default()
            },
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap()
}

fn stdout(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stdout.retained).into_owned()
}

fn stderr(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stderr.retained).into_owned()
}

fn lines(result: &flint_runtime::ExecutionResult) -> Vec<String> {
    stdout(result).lines().map(str::to_string).collect()
}

// --- FLINT-ENV-001: the marker. ---

#[tokio::test]
async fn filter_marker_answers_for_the_shell() {
    let result = run("printf '%s\\n' \"$FLINT_ENV_FILTERED\"").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "1\n");
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn request_environment_overrides_the_filter_marker() {
    // The marker is seeded before the request's additions, so an explicit
    // request value wins -- exactly as embedded's additions override the seed.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(ExecutionRequest {
            script: "printf '%s\\n' \"$FLINT_ENV_FILTERED\"".into(),
            cwd: workspace.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::from([(
                String::from("FLINT_ENV_FILTERED"),
                String::from("explicit"),
            )]),
            limits: ExecutionLimits {
                timeout: std::time::Duration::from_secs(10),
                ..ExecutionLimits::default()
            },
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(stdout(&result), "explicit\n");
}

// --- FLINT-ENV-001: the withholding notice. ---

#[tokio::test]
async fn a_filtered_variable_says_it_was_filtered_rather_than_reading_as_absent() {
    // Mirrors the embedded pin: the value stays withheld (the notice must not
    // widen the filter), but the emptiness becomes attributable.
    let name = "FLINT_ENV_NOTICE_PROBE";
    std::env::set_var(name, "present-on-host");

    let result = run(&format!("printf '[%s]\\n' \"${{{name}:-}}\"")).await;
    std::env::remove_var(name);
    assert_eq!(stdout(&result), "[]\n", "the value must stay withheld");
    assert!(
        stderr(&result).contains(name)
            && stderr(&result).contains("filter, not a missing tool"),
        "expected a filtering notice, got: {:?}",
        stderr(&result)
    );

    // A variable the host genuinely lacks stays silent: the notice must mean
    // something when it appears.
    let quiet = run("printf '[%s]\\n' \"${DEFINITELY_NOT_ON_THIS_HOST_XYZ:-}\"").await;
    assert_eq!(stdout(&quiet), "[]\n");
    assert_eq!(stderr(&quiet), "");
}

#[tokio::test]
async fn filtering_notices_are_deduplicated_and_top_level_only() {
    let name = "FLINT_ENV_NOTICE_MULTI_PROBE";
    std::env::set_var(name, "present-on-host");

    // Two references in the script, one notice: the scan is per script, not
    // per expansion.
    let twice = run(&format!(
        "printf '[%s]\\n' \"${{{name}:-}}\"; printf '[%s]\\n' \"${{{name}:-}}\""
    ))
    .await;
    assert_eq!(
        stderr(&twice).matches("filter, not a missing tool").count(),
        1,
        "expected exactly one notice, got: {:?}",
        stderr(&twice)
    );

    // A nested substitution never adds notices of its own: exactly one
    // notice, appended at the top level after the script completes.
    let nested = run(&format!("echo \"$(printf '[%s]\\n' \"${{{name}:-}}\")\"")).await;
    assert_eq!(stdout(&nested).trim(), "[]");
    assert_eq!(
        stderr(&nested).matches("filter, not a missing tool").count(),
        1,
        "expected exactly one notice, got: {:?}",
        stderr(&nested)
    );

    // A refusal carries its own structured error and is never padded with a
    // filter notice.
    let refused = run(&format!("FROBNICATE-3000.EXE \"${{{name}:-}}\"")).await;
    assert_eq!(refused.outcome, ExecutionOutcome::Denied);
    assert!(
        !stderr(&refused).contains("filter, not a missing tool"),
        "a refusal must not carry a filter notice: {:?}",
        stderr(&refused)
    );
    std::env::remove_var(name);
}

// --- PWD: only `cd` moves it. ---

#[tokio::test]
async fn cd_publishes_the_new_directory_into_pwd() {
    // `$PWD` and `pwd` must agree after `cd`, on any platform: both print the
    // same resolved directory. Before C23 this side left PWD unset and the
    // two lines diverged.
    let result = run("mkdir sub; cd sub; echo \"$PWD\"; pwd").await;
    let rows = lines(&result);
    assert_eq!(rows.len(), 2, "stdout: {:?}", stdout(&result));
    assert!(!rows[0].is_empty(), "PWD must be set after cd");
    assert_eq!(rows[0], rows[1], "$PWD and pwd must print the same directory");
    assert!(
        rows[0].ends_with("sub"),
        "PWD must be the new directory, got {:?}",
        rows[0]
    );
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn failed_cd_leaves_pwd_untouched() {
    // A cd that cannot happen is an operand-failure result: the script
    // continues, and the directory (its PWD publication included) stays put.
    let result = run("mkdir sub; cd sub; cd nosuch; echo \"$PWD\"; pwd").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0), "the trailing echo succeeds");
    let rows = lines(&result);
    assert_eq!(rows.len(), 2, "stdout: {:?}", stdout(&result));
    assert_eq!(rows[0], rows[1], "failed cd must leave PWD where it was");
    assert!(rows[0].ends_with("sub"), "still inside sub, got {:?}", rows[0]);
    assert!(stderr(&result).contains("cd: nosuch"), "stderr: {:?}", stderr(&result));
    assert!(!stderr(&result).contains("filter, not a missing tool"));
}

#[tokio::test]
async fn cd_dot_reseeds_an_unset_pwd() {
    // `cd .` succeeds even when nothing changes, and success is what publishes
    // PWD -- so an unset PWD comes back, matching embedded. Because PWD is in
    // the final environment, the raw scan finds nothing withheld either.
    let result = run("unset PWD; cd .; echo \"$PWD\"; pwd").await;
    let rows = lines(&result);
    assert_eq!(rows.len(), 2, "stdout: {:?}", stdout(&result));
    assert!(!rows[0].is_empty(), "cd . must re-seed PWD");
    assert_eq!(rows[0], rows[1], "$PWD and pwd must agree after the re-seed");
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn assignments_never_move_pwd() {
    // PWD is an ordinary variable for assignment/export: writing it changes
    // what `$PWD` prints and nothing about the real directory.
    let result = run("PWD=/tmp; export PWD=/tmp; echo \"$PWD\"; pwd").await;
    let rows = lines(&result);
    assert_eq!(rows.len(), 2, "stdout: {:?}", stdout(&result));
    assert_eq!(rows[0], "/tmp", "the assignment must be visible");
    assert_ne!(rows[1], "/tmp", "pwd must still print the real directory");
    assert!(!rows[1].is_empty());
    assert_eq!(stderr(&result), "");
}

// --- Isolation: nothing survives the request. ---

#[tokio::test]
async fn shell_state_never_leaks_between_executions() {
    // Same host, same state root, two executions: variables and the cd must
    // not carry over, while the filter marker is re-seeded every time.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    async fn exec(
        host: &LocalHost,
        workspace: &std::path::Path,
        state: &std::path::Path,
        script: &str,
    ) -> flint_runtime::ExecutionResult {
        host.runtime()
            .execute(ExecutionRequest {
                script: script.into(),
                cwd: workspace.into(),
                state_root: state.into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits {
                    timeout: std::time::Duration::from_secs(10),
                    ..ExecutionLimits::default()
                },
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap()
    }

    let first = exec(
        &host,
        workspace.path(),
        state.path(),
        "pwd; mkdir sub; C23X=leak1; export C23E2=leak2; cd sub",
    )
    .await;
    assert_eq!(first.outcome, ExecutionOutcome::Completed);
    let root = lines(&first)[0].clone();

    let second = exec(
        &host,
        workspace.path(),
        state.path(),
        "printf '[%s][%s]\\n' \"${C23X:-none}\" \"${C23E2:-none}\"; printf '%s\\n' \"$FLINT_ENV_FILTERED\"; pwd",
    )
    .await;
    let rows = lines(&second);
    assert_eq!(rows.len(), 3, "stdout: {:?}", stdout(&second));
    assert_eq!(rows[0], "[none][none]", "variables must not survive: {:?}", rows);
    assert_eq!(rows[1], "1", "the marker is re-seeded every execution");
    assert_eq!(rows[2], root, "cwd must not survive either");
    assert_eq!(stderr(&second), "");
}

