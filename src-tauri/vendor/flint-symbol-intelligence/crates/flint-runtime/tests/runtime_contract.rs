use flint_core::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, LocalHost, LocalHostOptions, OutputDescriptor};

#[test]
fn foundation_defaults_leave_archive_budgets_to_the_caller() {
    let limits = ExecutionLimits::default();
    assert_eq!(limits.stdout_retained_bytes, 1024 * 1024);
    assert_eq!(limits.stderr_retained_bytes, 1024 * 1024);
    assert_eq!(limits.combined_observed_bytes, 64 * 1024 * 1024);
    assert_eq!(limits.network_response_bytes, 16 * 1024 * 1024);
    assert_eq!(limits.archive_entries, u64::MAX);
    assert_eq!(limits.archive_expanded_bytes, u64::MAX);
    assert_eq!(limits.process_count, 32);
}

#[test]
fn output_retention_does_not_change_observed_digest() {
    let descriptor = OutputDescriptor::from_bytes(b"abcdef", 3);
    assert_eq!(descriptor.retained, b"abc");
    assert_eq!(descriptor.observed_bytes, 6);
    assert!(descriptor.truncated);
    assert_eq!(descriptor.sha256.len(), 64);
}

#[test]
fn outcome_is_serializable_and_distinguishes_completion() {
    assert_eq!(
        serde_json::to_string(&ExecutionOutcome::Completed).unwrap(),
        "\"completed\""
    );
    assert_eq!(
        serde_json::to_string(&ExecutionOutcome::TimedOut).unwrap(),
        "\"timedOut\""
    );
}

#[tokio::test]
async fn local_host_rejects_nested_state_and_malformed_capability_state() {
    let workspace = tempfile::tempdir().unwrap();
    let nested_state = workspace.path().join(".flint-state");
    let error = match LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: nested_state,
        noninteractive: true,
    })
    .await
    {
        Ok(_) => panic!("nested state root must fail"),
        Err(error) => error,
    };
    assert_eq!(error.code, ErrorCode::InvalidPath);

    let state = tempfile::tempdir().unwrap();
    std::fs::write(
        state.path().join("capabilities-v1.json"),
        br#"{"schemaVersion":1,"commands":[],"unexpected":true}"#,
    )
    .unwrap();
    let error = match LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    {
        Ok(_) => panic!("malformed registry must fail closed"),
        Err(error) => error,
    };
    assert_eq!(error.code, ErrorCode::InternalError);
}
