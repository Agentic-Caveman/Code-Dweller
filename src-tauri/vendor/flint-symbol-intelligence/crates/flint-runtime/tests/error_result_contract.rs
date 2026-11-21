//! C09 error/result boundary contracts.
//!
//! The two Flint implementations may use different public wrappers, but they
//! must agree on the boundary that matters to a shell caller:
//! structural refusals and runtime failures do not become command statuses;
//! modeled command failures do, and execution continues through the shell's
//! status machinery.

use flint_core::ErrorCode;
use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::path::Path;

fn request(script: &str, cwd: &Path, state_root: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script: script.to_string(),
        cwd: cwd.to_path_buf(),
        state_root: state_root.to_path_buf(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits::default(),
        correlation: BTreeMap::new(),
    }
}

async fn run(
    script: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Result<flint_runtime::ExecutionResult, flint_core::FlintError>,
) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open_contained(LocalHostOptions {
        workspace_root: workspace.path().to_path_buf(),
        state_root: state.path().to_path_buf(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(request(script, workspace.path(), state.path()))
        .await;
    (workspace, state, result)
}

fn stdout(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stdout.retained).into_owned()
}

fn stderr(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stderr.retained).into_owned()
}

#[tokio::test]
async fn c09_structural_refusals_have_identified_terminal_results_without_effects() {
    let (workspace, _state, result) =
        run("printf before > marker.txt; echo 'unterminated").await;
    let result = result.expect("pre-dispatch parse refusal has a structured result");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.evidence.len(), 1);
    assert_eq!(result.evidence[0].kind, "execution_failed");
    let error = result.runtime_error.as_ref().expect("parse refusal is retained");
    assert_eq!(error.code, ErrorCode::ParseError);
    assert_eq!(error.message, "unterminated quote");
    assert!(error.span.is_some());
    assert!(!workspace.path().join("marker.txt").exists());

    let (workspace, _state, result) =
        run("printf before > marker.txt; for x in y; do echo x; done").await;
    let result = result.expect("pre-dispatch refusal has a structured result");
    let error = result.runtime_error.as_ref().expect("unsupported flow is retained");
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
    assert_eq!(error.construct.as_deref(), Some("for/select control flow"));
    assert_eq!(result.evidence.len(), 1);
    assert_eq!(result.evidence[0].kind, "execution_failed");
    assert!(!workspace.path().join("marker.txt").exists());

    let (workspace, _state, result) =
        run("printf before > marker.txt; select item in choice").await;
    let result = result.expect("pre-dispatch refusal has a structured result");
    let error = result.runtime_error.as_ref().expect("select refusal is retained");
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
    assert_eq!(error.construct.as_deref(), Some("for/select control flow"));
    assert_eq!(result.evidence.len(), 1);
    assert_eq!(result.evidence[0].kind, "execution_failed");
    assert!(!workspace.path().join("marker.txt").exists());
}

#[tokio::test]
async fn c09_authorization_denial_is_a_denied_result_without_command_status() {
    let (workspace, _state, result) =
        run("printf denied > ../denied.txt; echo SHOULD_NOT_RUN > marker.txt").await;
    let result = result.expect("post-start authorization denial is a terminal result");
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.shell_exit_code, None);
    let error = result
        .runtime_error
        .as_ref()
        .expect("denial carries a structured error");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).is_empty());
    assert!(!workspace.path().join("marker.txt").exists());
}

#[tokio::test]
async fn c09_modeled_command_failures_are_statuses_and_continue() {
    let (_workspace, _state, result) = run(
        "printf 'present\\n' > input.txt; grep needle input.txt; printf 'grep:%s\\n' $?; false; printf 'false:%s\\n' $?; cat missing-input.txt; printf 'cat:%s\\n' $?",
    )
    .await;
    let result = result.expect("modeled command failures are results");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "grep:1\nfalse:1\ncat:1\n");
    assert_eq!(stderr(&result), "cat: missing-input.txt: No such file or directory\n");
    assert!(result.runtime_error.is_none());
}

#[tokio::test]
async fn c09_operational_failure_is_not_a_refusal_or_command_status() {
    let (workspace, _state, result) =
        run("cat < missing-input.txt; echo SHOULD_NOT_RUN").await;
    let result = result.expect("runtime failures resolve the standalone result envelope");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    let error = result
        .runtime_error
        .as_ref()
        .expect("runtime failure carries an error");
    // Raw filesystem I/O has its own runtime-failure class, separate from the
    // authorization refusal class.
    assert_eq!(error.code, ErrorCode::ExecutionFailed);
    assert_eq!(error.io_failure, Some(flint_core::IoFailure::NotFound));
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).is_empty());
    assert!(!workspace.path().join("SHOULD_NOT_RUN").exists());

    let (workspace, _state, result) =
        run("rm missing-path; echo SHOULD_NOT_RUN > marker.txt").await;
    let result = result.expect("failed mutation resolves the runtime result envelope");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::ExecutionFailed)
    );
    assert_eq!(
        result.runtime_error.as_ref().and_then(|error| error.io_failure),
        Some(flint_core::IoFailure::NotFound)
    );
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).is_empty());
    assert!(!workspace.path().join("marker.txt").exists());

    let (_workspace, _state, result) = run("rm -f missing-path; printf after").await;
    let result = result.expect("-f suppresses a missing target only");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "after");
    assert!(result.runtime_error.is_none());

    let (workspace, _state, result) =
        run("printf data > parent-file; rm -f parent-file/child; echo SHOULD_NOT_RUN > marker.txt")
            .await;
    let result = result.expect("forced non-directory traversal is still an operational failure");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    let error = result.runtime_error.as_ref().expect("typed operational failure");
    assert_eq!(error.code, ErrorCode::ExecutionFailed);
    assert_eq!(error.io_failure, Some(flint_core::IoFailure::NotADirectory));
    assert!(!workspace.path().join("marker.txt").exists());

    let (workspace, _state, result) = run(
        "mkdir nonempty; touch nonempty/child; rm -f nonempty; echo SHOULD_NOT_RUN > marker.txt",
    )
    .await;
    let result = result.expect("forced directory removal failure is not suppressed");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    let error = result.runtime_error.as_ref().expect("typed operational failure");
    assert_eq!(error.code, ErrorCode::ExecutionFailed);
    assert_eq!(error.io_failure, Some(flint_core::IoFailure::Other));
    assert!(!workspace.path().join("marker.txt").exists());
}

#[tokio::test]
async fn c09_success_has_a_completed_result_without_an_error() {
    let (_workspace, _state, result) = run("printf success").await;
    let result = result.expect("successful execution returns a result");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "success");
    assert!(stderr(&result).is_empty());
    assert!(result.runtime_error.is_none());
}

#[tokio::test]
async fn c09_nested_status_and_stderr_propagate_without_promoting_command_failure() {
    let (_workspace, _state, result) = run("echo \"$(cat missing-input.txt)\"").await;
    let result = result.expect("an inner command failure remains a command status");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "\n");
    assert_eq!(stderr(&result), "cat: missing-input.txt: No such file or directory\n");
    assert!(result.runtime_error.is_none());

    let (_workspace, _state, result) = run(r#"X="$(cat missing-input.txt)""#).await;
    let result = result.expect("assignment-only substitution keeps inner command status");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(stdout(&result).is_empty());
    assert_eq!(stderr(&result), "cat: missing-input.txt: No such file or directory\n");
    assert!(result.runtime_error.is_none());

    let (workspace, _state, result) =
        run(r#"echo "$(cat missing-input.txt)" 2>outer.err"#).await;
    let result = result.expect("substitution stderr follows the outer stderr route");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "\n");
    assert!(stderr(&result).is_empty());
    assert_eq!(
        std::fs::read(workspace.path().join("outer.err")).unwrap(),
        b"cat: missing-input.txt: No such file or directory\n"
    );

    let (workspace, _state, result) =
        run(r#"X="$(cat missing-input.txt)" 2>outer.err"#).await;
    let result = result.expect("assignment-only substitution stderr routes to redirected file");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).is_empty());
    assert_eq!(
        std::fs::read(workspace.path().join("outer.err")).unwrap(),
        b"cat: missing-input.txt: No such file or directory\n"
    );

    let (_workspace, _state, result) =
        run("printf 'x\\n' | grep needle; printf 'pipeline:%s\\n' $?").await;
    let result = result.expect("a nonzero pipeline member remains a shell status");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "pipeline:1\n");
    assert!(stderr(&result).is_empty());
    assert!(result.runtime_error.is_none());
}

#[tokio::test]
async fn c09_directory_symlink_missing_child_is_suppressed_by_rm_f() {
    let ws = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    let real_dir = ws.path().join("real_dir");
    std::fs::create_dir(&real_dir).unwrap();
    let link_dir = ws.path().join("link_dir");
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_dir(&real_dir, &link_dir);
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(&real_dir, &link_dir);

    if link_dir.exists() {
        let host = LocalHost::open_contained(LocalHostOptions {
            workspace_root: ws.path().into(),
            state_root: st.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
        let result = host
            .runtime()
            .execute(request(
                "rm -f link_dir/missing_child; printf after",
                ws.path(),
                st.path(),
            ))
            .await
            .expect("rm -f through directory symlink to missing child is suppressed");
        assert_eq!(result.outcome, ExecutionOutcome::Completed);
        assert_eq!(result.shell_exit_code, Some(0));
        assert_eq!(stdout(&result), "after");
        assert!(stderr(&result).is_empty());
    }
}

#[tokio::test]
async fn c29_rm_continues_after_an_operationally_failed_operand() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("later.txt"), b"keep until rm").unwrap();
    let host = LocalHost::open_contained(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "rm missing.txt later.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::ExecutionFailed)
    );
    assert_eq!(
        result.runtime_error.as_ref().and_then(|error| error.io_failure),
        Some(flint_core::IoFailure::NotFound)
    );
    assert!(!workspace.path().join("later.txt").exists());
}

