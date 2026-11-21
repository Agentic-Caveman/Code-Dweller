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

async fn host() -> (tempfile::TempDir, tempfile::TempDir, LocalHost) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    (workspace, state, host)
}

#[tokio::test]
async fn pipeline_negation_preserves_output_status_and_status_expansion() {
    let (workspace, state, host) = host().await;

    for (script, status, stdout, stderr) in [
        ("! true", Some(1), b"".as_slice(), b"".as_slice()),
        ("! false", Some(0), b"".as_slice(), b"".as_slice()),
        (
            "! sort missing.txt",
            Some(0),
            b"".as_slice(),
            b"sort: cannot read: missing.txt: No such file or directory\n".as_slice(),
        ),
        ("! printf 'x\n' | grep y", Some(0), b"".as_slice(), b"".as_slice()),
        ("! printf 'x\n' | grep x", Some(1), b"x\n".as_slice(), b"".as_slice()),
    ] {
        let result = host
            .runtime()
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "script={script}");
        assert_eq!(result.shell_exit_code, status, "script={script}");
        assert_eq!(result.stdout.retained, stdout, "script={script}");
        assert_eq!(result.stderr.retained, stderr, "script={script}");
    }

    let result = host
        .runtime()
        .execute(request(
            "! false; echo $?; ! false && echo yes; ! true || echo fallback",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"0\nyes\nfallback\n");
    let finished = result
        .evidence
        .iter()
        .find(|event| event.kind == "command_finished")
        .unwrap();
    assert_eq!(
        finished.fields.get("exitCode").and_then(|value| value.as_i64()),
        Some(1),
        "evidence retains the raw command status while the shell reports the negated status"
    );
}

#[tokio::test]
async fn redirects_preserve_order_status_and_generic_descriptor_subset() {
    let (workspace, state, host) = host().await;

    let result = host
        .runtime()
        .execute(request(
            "cat missing.txt 2>err.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());
    assert_eq!(
        std::fs::read(workspace.path().join("err.txt")).unwrap(),
        b"cat: missing.txt: No such file or directory\n"
    );

    let result = host
        .runtime()
        .execute(request(
            "cat missing.txt 2>>err.txt; cat missing.txt 2>>err.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(result.stderr.retained.is_empty());
    assert_eq!(
        std::fs::read(workspace.path().join("err.txt")).unwrap(),
        b"cat: missing.txt: No such file or directory\ncat: missing.txt: No such file or directory\ncat: missing.txt: No such file or directory\n"
    );

    let result = host
        .runtime()
        .execute(request(
            "cat missing.txt &>both.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());
    assert_eq!(
        std::fs::read(workspace.path().join("both.txt")).unwrap(),
        b"cat: missing.txt: No such file or directory\n"
    );

    let result = host
        .runtime()
        .execute(request(
            "cat missing.txt >merged.txt 2>&1",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());
    assert_eq!(
        std::fs::read(workspace.path().join("merged.txt")).unwrap(),
        b"cat: missing.txt: No such file or directory\n"
    );

    let result = host
        .runtime()
        .execute(request(
            "cat missing.txt 2>&1 >split.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.shell_exit_code, Some(1));
    assert_eq!(
        result.stdout.retained,
        b"cat: missing.txt: No such file or directory\n"
    );
    assert!(result.stderr.retained.is_empty());
    assert!(std::fs::read(workspace.path().join("split.txt")).unwrap().is_empty());

    let result = host
        .runtime()
        .execute(request(
            "printf x 1>&2",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(result.stdout.retained.is_empty());
    assert_eq!(result.stderr.retained, b"x");

    let result = host
        .runtime()
        .execute(request("cat 0<&-", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());
}

#[tokio::test]
async fn denied_combined_redirect_is_reported_before_writing() {
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    let state = parent.path().join("state");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let denied = parent.path().join("denied.txt");
    // The out-of-root denial under test is HOST containment (C36 ruling).
    let host = LocalHost::open_contained(LocalHostOptions {
        workspace_root: workspace.clone(),
        state_root: state.clone(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request("echo x &> ../denied.txt", &workspace, &state))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert!(result.runtime_error.is_some());
    assert!(!denied.exists());
}
