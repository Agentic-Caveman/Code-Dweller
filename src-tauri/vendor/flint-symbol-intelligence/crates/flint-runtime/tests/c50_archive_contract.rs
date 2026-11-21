use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;
use std::path::Path;

fn request(script: String, cwd: &Path, state: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script,
        cwd: cwd.into(),
        state_root: state.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits::default(),
        correlation: BTreeMap::new(),
    }
}

#[tokio::test]
async fn c50_archive_commands_match_the_shared_production_fixture() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("one.txt"), b"one").unwrap();
    std::fs::write(workspace.path().join("two.txt"), b"two").unwrap();
    std::fs::write(workspace.path().join("-"), b"dash").unwrap();
    std::fs::create_dir(workspace.path().join("tar-out")).unwrap();
    std::fs::create_dir(workspace.path().join("zip-out")).unwrap();
    std::fs::write(workspace.path().join("zip-out/one.txt"), b"old").unwrap();
    std::fs::write(workspace.path().join("malformed.tgz"), b"not gzip").unwrap();
    std::fs::write(workspace.path().join("malformed.zip"), b"not a zip").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/c50_archive_commands.json")).unwrap();
    assert_eq!(fixture["version"], 1);
    for case in fixture["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let command = case["command"].as_str().unwrap();
        let expected_outcome = case["outcome"].as_str().unwrap();
        let expected_stdout = case["stdout"].as_str().unwrap();
        let result = host
            .runtime()
            .execute(request(
                command.to_string(),
                workspace.path(),
                state.path(),
            ))
            .await
            .unwrap();

        match expected_outcome {
            "success" => {
                assert_eq!(result.outcome, ExecutionOutcome::Completed, "{id}: {result:?}");
                assert_eq!(result.shell_exit_code, Some(0), "{id}: {result:?}");
                assert_eq!(result.stdout.retained, expected_stdout.as_bytes(), "{id}");
            }
            "failure" => {
                assert_eq!(result.outcome, ExecutionOutcome::Failed, "{id}: {result:?}");
                assert_eq!(result.stdout.retained, expected_stdout.as_bytes(), "{id}");
            }
            other => panic!("unknown fixture outcome {other:?} for {id}"),
        }
    }

    assert_eq!(std::fs::read(workspace.path().join("tar-out/one.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(workspace.path().join("tar-out/two.txt")).unwrap(), b"two");
    assert_eq!(std::fs::read(workspace.path().join("zip-out/one.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(workspace.path().join("zip-out/two.txt")).unwrap(), b"two");
    assert!(!workspace.path().join("c50-list-out").exists());
    assert!(!workspace.path().join("rejected-out").exists());
    assert!(!workspace.path().join("malformed-out").exists());
    assert!(!workspace.path().join("rejected.tar").exists());
    assert!(!workspace.path().join("rejected.zip").exists());
    assert!(!workspace.path().join("rejected-missing.zip").exists());
    assert!(!workspace.path().join("first").exists());
    assert!(!workspace.path().join("second").exists());
    assert!(!workspace.path().join("-q").exists());
}
