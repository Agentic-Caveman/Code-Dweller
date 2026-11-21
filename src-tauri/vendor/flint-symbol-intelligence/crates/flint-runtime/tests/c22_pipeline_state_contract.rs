use flint_core::ErrorCode;
use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

async fn run(
    host: &LocalHost,
    script: &str,
    workspace: &Path,
    state: &Path,
    limits: ExecutionLimits,
) -> flint_runtime::ExecutionResult {
    host.runtime()
        .execute(ExecutionRequest {
            script: script.into(),
            cwd: workspace.into(),
            state_root: state.into(),
            environment: BTreeMap::new(),
            limits,
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn c22_pipeline_state_and_stream_matrix() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let root = workspace.path().to_string_lossy().into_owned();
    let cases: Vec<(&str, &str, String, i32, String)> = vec![
        ("stdin/stdout", "printf x | cat", "x".into(), 0, "".into()),
        ("three stages", "printf x | cat | cat", "x".into(), 0, "".into()),
        ("last stage succeeds", "false | true", "".into(), 0, "".into()),
        ("last stage fails", "true | false", "".into(), 1, "".into()),
        ("negate success", "! true", "".into(), 1, "".into()),
        ("negate failure", "! false", "".into(), 0, "".into()),
        ("negate final pipeline status", "! false | true", "".into(), 1, "".into()),
        ("status after success pipeline", "false | true; echo $?", "0\n".into(), 0, "".into()),
        ("status after failing pipeline", "true | false; echo $?", "1\n".into(), 0, "".into()),
        (
            "status after prior failure",
            "false; printf '%s' \"$?\" | printf '%s' \"$?\"; echo; echo $?",
            "1\n0\n".into(),
            0,
            "".into(),
        ),
        ("pipeline under and", "false | true && echo yes", "yes\n".into(), 0, "".into()),
        ("failed pipeline under and", "true | false && echo no", "".into(), 1, "".into()),
        ("successful pipeline under or", "false | true || echo no", "".into(), 0, "".into()),
        ("failed pipeline under or", "true | false || echo yes", "yes\n".into(), 0, "".into()),
        (
            "stage assignments do not reach siblings or parent",
            "X=outer; X=inner | echo \"$X\"; echo \"$X\"",
            "outer\nouter\n".into(),
            0,
            "".into(),
        ),
        (
            "last-stage assignment does not reach parent",
            "X=outer; printf x | X=inner; echo \"$X\"",
            "outer\n".into(),
            0,
            "".into(),
        ),
        (
            "first-stage assignment does not reach parent",
            "X=outer; X=inner | cat; echo \"$X\"",
            "outer\n".into(),
            0,
            "".into(),
        ),
        (
            "braced expansion assignment stays stage-local",
            "X=; printf '%s' \"${X:=inner}\" | echo \"$X\"; echo \"$X\"",
            "\n\n".into(),
            0,
            "".into(),
        ),
        (
            "single-stage cwd persists",
            "mkdir -p sub; cd sub; touch single-stage-marker",
            "".into(),
            0,
            "".into(),
        ),
        (
            "pipeline cwd is isolated and parent remains unchanged",
            "mkdir -p sub; cd sub | pwd; pwd",
            format!("{root}\n{root}\n"),
            0,
            "".into(),
        ),
        ("pwd output flows through cat", "pwd | cat", format!("{root}\n"), 0, "".into()),
        (
            "stderr is aggregated and never becomes pipeline stdin",
            "cat missing-a | cat missing-b | cat; echo $?",
            "0\n".into(),
            0,
            "cat: missing-a: No such file or directory\ncat: missing-b: No such file or directory\n".into(),
        ),
        (
            "pipeline member sees prior completed status",
            "false; printf '%s' \"$?\" | printf '%s' \"$?\"; echo",
            "1\n".into(),
            0,
            "".into(),
        ),
        (
            "command substitution contains a pipeline",
            "echo \"$(printf x | cat)\"",
            "x\n".into(),
            0,
            "".into(),
        ),
        (
            "pipeline after completed pipeline reaches substitution",
            "false | true; echo \"$(echo $?)\"",
            "0\n".into(),
            0,
            "".into(),
        ),
        (
            "substitution status inside a pipeline member",
            "false; printf '%s|%s\\n' \"$(true)\" \"$?\" | cat; echo $?",
            "|0\n0\n".into(),
            0,
            "".into(),
        ),
        (
            "nested pipeline status reaches later expansion",
            "false; printf '%s|%s\\n' \"$(printf x | false)\" \"$?\"",
            "|1\n".into(),
            0,
            "".into(),
        ),
    ];

    let mut mismatches = Vec::new();
    for (name, script, expected_stdout, expected_status, expected_stderr) in cases {
        let result = run(
            &host,
            script,
            workspace.path(),
            state.path(),
            ExecutionLimits {
                timeout: Duration::from_secs(10),
                ..ExecutionLimits::default()
            },
        )
        .await;
        let actual_stdout = text(&result.stdout.retained);
        let actual_stderr = text(&result.stderr.retained);
        if result.outcome != ExecutionOutcome::Completed
            || result.shell_exit_code != Some(expected_status)
            || actual_stdout != expected_stdout
            || actual_stderr != expected_stderr
            || result.runtime_error.is_some()
        {
            mismatches.push(format!(
                "{name} ({script:?}): outcome={:?}, status={:?}, stdout={actual_stdout:?}, stderr={actual_stderr:?}, error={:?}; expected status={expected_status}, stdout={expected_stdout:?}, stderr={expected_stderr:?}",
                result.outcome, result.shell_exit_code, result.runtime_error
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    assert!(workspace.path().join("sub/single-stage-marker").exists());
}

#[tokio::test]
async fn c22_pipeline_errors_remain_structured_and_limits_stay_request_wide() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let default_limits = ExecutionLimits {
        timeout: Duration::from_secs(10),
        ..ExecutionLimits::default()
    };

    let result = run(
        &host,
        "cat < missing-input.txt | cat; echo SHOULD_NOT_RUN",
        workspace.path(),
        state.path(),
        default_limits.clone(),
    )
    .await;
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(result.runtime_error.as_ref().unwrap().code, ErrorCode::ExecutionFailed);
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());

    let result = run(
        &host,
        "rg --version | cat; echo SHOULD_NOT_RUN",
        workspace.path(),
        state.path(),
        default_limits.clone(),
    )
    .await;
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.shell_exit_code, None);
    assert!(matches!(
        result.runtime_error.as_ref().unwrap().code,
        ErrorCode::CapabilityRequired | ErrorCode::CapabilityUnknown
    ));
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());

    let mut limited = default_limits;
    limited.combined_observed_bytes = 1;
    let result = run(
        &host,
        "printf ab | cat",
        workspace.path(),
        state.path(),
        limited,
    )
    .await;
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(result.runtime_error.as_ref().unwrap().code, ErrorCode::OutputLimitExceeded);
}
