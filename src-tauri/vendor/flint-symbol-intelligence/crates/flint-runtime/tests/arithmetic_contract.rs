use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

fn request(script: &str, cwd: &Path, state: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script: script.into(),
        cwd: cwd.into(),
        state_root: state.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits {
            timeout: Duration::from_secs(2),
            ..ExecutionLimits::default()
        },
        correlation: BTreeMap::new(),
    }
}

#[tokio::test]
async fn c07_arithmetic_context_and_failure_effects() {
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
        .execute(request(
            "printf '<%s>|<%s>|<%s>\\n' $((1 + 2)) \"$((1 + 2))\" pre$((1 + 2))post; printf '<%s>\\n' \"$(printf '%s' $((1 + 2)))\"",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"<3>|<3>|<pre3post>\n<3>\n");

    let result = host
        .runtime()
        .execute(request(
            "X=3; printf '<%s>|<%s>|<%s>\\n' $((X + 1)) $((X * 2)) $((X + 0)); printf '<%s>|<%s>\\n' \"$(X=4; printf '%s' $((X + 1)))\" $((X + 1))",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"<4>|<6>|<3>\n<5>|<4>\n");

    let result = host
        .runtime()
        .execute(request(
            "printf '%s' $((1 / 0)) > marker.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&flint_core::ErrorCode::ArithmeticError)
    );
    assert!(!workspace.path().join("marker.txt").exists());

    let result = host
        .runtime()
        .execute(request(
            "BAD=abc; printf '%s' $((BAD + 1)) > invalid-variable.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&flint_core::ErrorCode::ArithmeticError)
    );
    assert!(!workspace.path().join("invalid-variable.txt").exists());
}
