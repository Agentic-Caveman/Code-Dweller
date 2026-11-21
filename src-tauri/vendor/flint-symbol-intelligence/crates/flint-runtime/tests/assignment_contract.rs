//! End-to-end contracts for assignment-derived variables and assignment-only
//! commands, transferred from the proven embedded-Flint contract (the
//! `shell-assignment-derived` certificate matrix plus the status matrix).
//!
//! The embedded model: words expand FIRST with the pre-assignment
//! environment; leading `NAME=value` words are then stripped and applied
//! PERSISTENTLY (embedded: "mutates the environment exactly as `export`
//! does" — `X=1 cmd` and a bare `X=1` land on the same path, there is no
//! temporary command-prefix scope). An assignment-only command reports the
//! status of the last substitution that produced its value.

use flint_core::ErrorCode;
use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::time::Duration;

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
    let execution = ExecutionRequest {
        script: script.into(),
        cwd: workspace.path().into(),
        state_root: state.path().into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits {
            timeout: Duration::from_secs(10),
            ..ExecutionLimits::default()
        },
        correlation: BTreeMap::new(),
    };
    host.runtime().execute(execution).await.unwrap()
}

fn stdout(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stdout.retained).into_owned()
}

// --- The embedded assignment-derived certificate matrix. ---

#[tokio::test]
async fn assignment_derived_values_expand_in_later_commands() {
    for (script, expected) in [
        ("X=hello; echo \"$X\"", "hello\n"),
        ("X=hello; echo $X", "hello\n"),
        ("X='a b'; echo \"$X\"", "a b\n"),
        ("X=; echo \"[$X]\"", "[]\n"),
        ("X=5; echo \"$X$X\"", "55\n"),
        ("X=a; Y=b; echo \"$X-$Y\"", "a-b\n"),
        ("X=abc; echo \"${X}\"", "abc\n"),
        ("X=abc; echo \"pre${X}post\"", "preabcpost\n"),
        ("X=1; X=2; echo \"$X\"", "2\n"),
        ("X='*'; echo \"$X\"", "*\n"),
        ("X=hi; printf '%s\\n' \"$X\"", "hi\n"),
    ] {
        let result = run(script).await;
        assert_eq!(
            result.outcome,
            ExecutionOutcome::Completed,
            "script {script}"
        );
        assert_eq!(stdout(&result), expected, "script {script}");
    }
}

// --- Assignment-command status semantics. ---

#[tokio::test]
async fn assignment_without_substitution_succeeds_even_after_a_failure() {
    // The assignment command has its own status: it did its (trivial) work.
    let result = run("false; X=value; echo $?").await;
    assert_eq!(stdout(&result), "0\n");
    let result = run("X=plain; echo $?").await;
    assert_eq!(stdout(&result), "0\n");
}

#[tokio::test]
async fn assignment_receives_the_substitution_status() {
    let result = run("X=$(true); echo $?").await;
    assert_eq!(stdout(&result), "0\n");
    let result = run("X=$(false); echo $?").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "1\n");
    // The captured value is still spliced: empty stdout from `false`.
    let result = run("X=$(false); echo \"[$X]\"").await;
    assert_eq!(stdout(&result), "[]\n");
    let result = run("X=$(printf hello); echo \"$X\"").await;
    assert_eq!(stdout(&result), "hello\n");
}

#[tokio::test]
async fn last_substitution_status_wins() {
    let result = run("X=$(false)$(true); echo $?").await;
    assert_eq!(stdout(&result), "0\n");
    let result = run("X=$(true)$(false); echo $?").await;
    assert_eq!(stdout(&result), "1\n");
}

#[tokio::test]
async fn substitution_status_is_read_before_the_assignment_applies() {
    // `status=$?` reads the PREVIOUS command's status during expansion; the
    // assignment command itself then succeeds, so the trailing `$?` is 0.
    let result = run("false; status=$?; printf '%s\\n' \"$status\"").await;
    assert_eq!(stdout(&result), "1\n");
    let result = run("false; status=$?; echo \"$?\"").await;
    assert_eq!(stdout(&result), "0\n");
}

// --- Scope: persistence, expansion order, nesting. ---

#[tokio::test]
async fn assignments_persist_across_commands_and_pipelines() {
    let result = run("X=persisted && echo \"$X\"; echo \"$X\"").await;
    assert_eq!(stdout(&result), "persisted\npersisted\n");
}

#[tokio::test]
async fn words_expand_before_assignments_apply() {
    // `Y=$X` expands with the PRE-assignment environment, exactly as
    // embedded expands all words before stripping assignment prefixes.
    let result = run("X=1 Y=$X; echo \"[$Y]\"").await;
    assert_eq!(stdout(&result), "[]\n");
}

#[tokio::test]
async fn no_temporary_command_prefix_scope() {
    // Embedded has no bash-style temporary prefix scope: `X=inner echo "$X"`
    // expands "$X" BEFORE the assignment applies (outer value), and the
    // assignment still persists afterwards (inner value).
    let result = run("X=outer; X=inner echo \"$X\"; echo \"$X\"").await;
    assert_eq!(stdout(&result), "outer\ninner\n");
}

#[tokio::test]
async fn nested_substitution_assignments_do_not_leak_outward() {
    let result = run("X=outer; echo \"$(X=inner; echo \"$X\")\"; echo \"$X\"").await;
    assert_eq!(stdout(&result), "inner\nouter\n");
    // And the nested body sees the outer shell's variables.
    let result = run("X=outer; echo \"$(echo \"$X\")\"").await;
    assert_eq!(stdout(&result), "outer\n");
}

// --- Refusals: invalid names are not assignments. ---

#[tokio::test]
async fn invalid_assignment_names_are_not_assignments() {
    // `1X=2` is not an assignment word: it dispatches as a command name and
    // the capability broker refuses it, exactly as embedded resolves it.
    let result = run("1X=2; echo $?").await;
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    let error = result.runtime_error.as_ref().expect("structured refusal");
    // The broker refuses the would-be command; either capability refusal
    // class is a structured denial, never a silent no-op.
    // C30: a head that cannot name a capability (`1X=2` carries `=`) is
    // denied outright; every class here is a structured denial, never a
    // silent no-op.
    assert!(matches!(
        error.code,
        ErrorCode::CapabilityRequired
            | ErrorCode::CapabilityUnknown
            | ErrorCode::CapabilityDenied
    ));
    assert_eq!(stdout(&result), "");
}

#[tokio::test]
async fn request_environment_seeds_the_shell_variables() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let mut execution = ExecutionRequest {
        script: "echo \"$SEEDED\"".into(),
        cwd: workspace.path().into(),
        state_root: state.path().into(),
        environment: BTreeMap::from([(String::from("SEEDED"), String::from("from-request"))]),
        limits: ExecutionLimits {
            timeout: Duration::from_secs(10),
            ..ExecutionLimits::default()
        },
        correlation: BTreeMap::new(),
    };
    let _ = &mut execution;
    let result = host.runtime().execute(execution).await.unwrap();
    assert_eq!(stdout(&result), "from-request\n");
}
