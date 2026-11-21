//! C27 / D-13, D-14: pwd/cd operands, options, errors, statuses, and the
//! default target, converged with embedded Flint (direction `CD -> ST`).
//!
//! The reference answers are pinned by `c27_reference_pwd_cd_operand_matrix`
//! on the Code Dweller side; this file pins Standalone's adoption of the same
//! matrix. Three probe-observable differences remain recorded rather than
//! converged, each with its owning batch:
//!
//! - `cd ~` with no shell HOME fails here because this side seeds no ambient
//!   USERPROFILE (the C23 D-30 host-construction decision); the tilde RULE
//!   (HOME-driven) is pinned below and agrees.
//! - `cd ..` / `cd /` are denied structurally by LocalHost's required
//!   workspace_root, while embedded's Cwd effect is granted by the embedding
//!   host -- an F-01-family host configuration difference (the confinement
//!   boundary itself is pinned below).
//! - Permission-classified resolve failures are covered by the reference-side
//!   FLINT-CD-003 test; this file pins the observable message shapes.

use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;

async fn run(script: &str) -> flint_runtime::ExecutionResult {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open_contained(LocalHostOptions {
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

// --- D-13: pwd reads no operands and no options. ---

#[tokio::test]
async fn pwd_reads_no_operands_and_no_options() {
    // Every spelling prints the directory and succeeds: `pwd extra`,
    // `pwd -L`, `pwd --`, even `pwd -`. Before C27 this side refused each of
    // them, which was its invention, not the reference's.
    let result = run(
        "mkdir sub; cd sub; pwd; pwd extra; pwd a b; pwd -L; pwd -P; pwd --; pwd -; pwd -x; pwd -L extra",
    )
    .await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0), "stderr: {:?}", stderr(&result));
    let rendered = stdout(&result);
    let lines = rendered.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 9, "stdout: {:?}", rendered);
    assert!(!lines[0].is_empty());
    for line in &lines {
        assert_eq!(*line, lines[0], "every pwd spelling prints the same directory");
    }
    assert_eq!(stderr(&result), "");
}

// --- D-14: first operand only; no option scan; no multi-operand refusal. ---

#[tokio::test]
async fn cd_takes_the_first_operand_and_ignores_the_rest() {
    // `cd a b` enters `a`; `cd -x sub2` and `cd --` try to enter `-x` and
    // `--` as written. None of these are option or arity refusals.
    for (script, named) in [
        ("cd a b", "a"),
        ("cd -x sub2", "-x"),
        ("cd -L sub2", "-L"),
        ("cd --", "--"),
        ("cd nope", "nope"),
        ("cd ./sub2", "./sub2"),
    ] {
        let result = run(script).await;
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{script}");
        assert_eq!(
            result.shell_exit_code,
            Some(1),
            "an operand failure is a result, not an abort: {script}"
        );
        assert_eq!(
            stderr(&result),
            format!("cd: {named}: No such file or directory\n"),
            "{script}"
        );
    }

    // The first operand still wins when it exists.
    let ok = run("mkdir a; cd a b; pwd").await;
    assert_eq!(result_status(&ok), Some(0));
    assert!(
        stdout(&ok).trim_end().ends_with('a'),
        "stdout: {:?}",
        stdout(&ok)
    );
    assert_eq!(stderr(&ok), "");
}


// --- D-14: the default target is HOME, then `.`. ---

#[tokio::test]
async fn cd_defaults_to_home_then_the_current_directory() {
    // No HOME: bare `cd` stays put (resolution of `.`).
    let stays = run("unset HOME; mkdir sub; cd sub; cd; pwd").await;
    assert!(
        stdout(&stays).trim_end().ends_with("sub"),
        "stdout: {:?}",
        stdout(&stays)
    );
    assert_eq!(stderr(&stays), "");

    // HOME set: bare `cd` follows it -- HOME is consulted as the shell sees
    // it, before the `.` fallback, exactly as embedded reads `env.get(HOME)`.
    let followed = run("export HOME=\"$(pwd)\"; mkdir sub; cd sub; cd; pwd").await;
    assert!(
        !stdout(&followed).trim_end().ends_with("sub"),
        "bare cd must follow HOME, got {:?}",
        stdout(&followed)
    );
    assert_eq!(stderr(&followed), "");

    // HOME pointing at nothing: the failure names HOME's VALUE as written and
    // the directory stays put.
    let missing = run("export HOME=\"$(pwd)/sub\"; cd; printf '%s\\n' \"$?\"; pwd").await;
    let rows = stdout(&missing);
    assert_eq!(rows.lines().next(), Some("1"), "stdout: {:?}", rows);
    assert!(
        stderr(&missing).contains("/sub: No such file or directory"),
        "stderr: {:?}",
        stderr(&missing)
    );
}

// --- D-14: the empty operand is a null directory, refused before any fs touch. ---

#[tokio::test]
async fn empty_operand_is_a_null_directory() {
    // Not read as the current directory, and the message names no operand --
    // there is not one to name.
    let result = run("cd \"\"").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(1));
    assert_eq!(stderr(&result), "cd: null directory\n");
}

// --- Sentinel and /dev/ targets are denials, not missing directories. ---

#[tokio::test]
async fn sentinel_and_dev_targets_are_undeclared_read_denials() {
    // The reference never authorizes a literal `-` or a /dev/ spelling as a
    // path (its authorization closure skips exactly those), so execution finds
    // no grant and the refusal is a denial carrying the undeclared-Read
    // message -- never "No such file or directory".
    let dash = run("cd -").await;
    assert_eq!(dash.outcome, ExecutionOutcome::Denied, "stderr: {:?}", stderr(&dash));
    let error = dash.runtime_error.as_ref().expect("structured refusal");
    assert_eq!(error.code, flint_core::ErrorCode::IoDenied);
    assert!(
        error.message.contains("FlintIo rejected an undeclared Read effect on"),
        "message: {:?}",
        error.message
    );
    assert!(error.message.ends_with('-'), "message: {:?}", error.message);
    assert_eq!(stderr(&dash), "");

    let dev = run("cd /dev/null").await;
    assert_eq!(dev.outcome, ExecutionOutcome::Denied);
    let error = dev.runtime_error.as_ref().expect("structured refusal");
    assert_eq!(error.code, flint_core::ErrorCode::IoDenied);
    assert!(
        error.message.contains("FlintIo rejected an undeclared Read effect on")
            && error.message.contains("dev"),
        "message: {:?}",
        error.message
    );
    // `./-` is not the sentinel: it is an ordinary missing directory.
    let spelled = run("cd ./-").await;
    assert_eq!(spelled.shell_exit_code, Some(1));
    assert_eq!(
        stderr(&spelled),
        "cd: ./-: No such file or directory\n"
    );
}

// --- Errors are classified, not flattened, and confinement stays fatal. ---

#[tokio::test]
async fn resolve_failures_keep_their_class() {
    // A file is not a directory -- not "missing".
    let not_dir = run("touch afile; cd afile").await;
    assert_eq!(not_dir.shell_exit_code, Some(1));
    assert_eq!(stderr(&not_dir), "cd: afile: Not a directory\n");

    // Missing stays missing, with the operand as written.
    let missing = run("cd nope").await;
    assert_eq!(missing.shell_exit_code, Some(1));
    assert_eq!(stderr(&missing), "cd: nope: No such file or directory\n");
}

#[tokio::test]
async fn confinement_denies_leaving_the_workspace() {
    // Standalone's LocalHost requires a workspace_root, so leaving it is a
    // structured denial -- the same boundary embedded reaches through the
    // host's Cwd policy (a host-configuration difference recorded under
    // F-01; see the module docs).
    for script in ["cd ..", "cd /"] {
        let result = run(script).await;
        assert_eq!(result.outcome, ExecutionOutcome::Denied, "{script}");
        let error = result.runtime_error.as_ref().expect("structured refusal");
        assert_eq!(error.code, flint_core::ErrorCode::PolicyDenied, "{script}");
    }
}

// --- The tilde rule (HOME-driven) agrees; the seed inputs do not. ---

#[tokio::test]
async fn tilde_expansion_follows_the_shell_home() {
    // With HOME in the shell, `cd ~` enters it.
    let followed = run("export HOME=\"$(pwd)/sub\"; mkdir sub; cd ~; pwd").await;
    assert_eq!(followed.shell_exit_code, Some(0), "stderr: {:?}", stderr(&followed));
    assert!(
        stdout(&followed).trim_end().ends_with("sub"),
        "stdout: {:?}",
        stdout(&followed)
    );

    // Without it the word stays literal and cd reports it as written. The
    // reference reaches a home here too, but only because its shell seeds an
    // ambient USERPROFILE -- the C23 D-30 host-construction difference this
    // side deliberately does not carry.
    let literal = run("unset HOME; cd ~").await;
    assert_eq!(literal.shell_exit_code, Some(1));
    assert_eq!(stderr(&literal), "cd: ~: No such file or directory\n");
}

fn result_status(result: &flint_runtime::ExecutionResult) -> Option<i32> {
    result.shell_exit_code
}
