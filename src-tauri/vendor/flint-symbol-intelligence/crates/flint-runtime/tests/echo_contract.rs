use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::time::Duration;

// C25: the exact `-n`/dash-argument matrix -- only a leading `-n` disables
// the trailing newline, every other dash argument stays argv text
// (reconciled both sides per the C25 completion record).
#[tokio::test]
async fn echo_recognizes_only_exact_leading_n_and_preserves_dash_arguments() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for (script, expected) in [
        ("echo -e", b"-e\n".to_vec()),
        ("echo -- -n", b"-- -n\n".to_vec()),
        ("echo -nn", b"-nn\n".to_vec()),
        ("echo -n -e", b"-e".to_vec()),
        ("echo value -n", b"value -n\n".to_vec()),
        ("echo -n", b"".to_vec()),
        ("echo -n value", b"value".to_vec()),
    ] {
        let result = host
            .runtime()
            .execute(ExecutionRequest {
                script: script.into(),
                cwd: workspace.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits {
                    timeout: Duration::from_secs(2),
                    ..ExecutionLimits::default()
                },
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{script}");
        assert_eq!(result.shell_exit_code, Some(0), "{script}");
        assert_eq!(result.stdout.retained, expected, "{script}");
    }
}
