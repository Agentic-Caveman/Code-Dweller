use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::path::Path;

fn request(script: &str, cwd: &Path, state_root: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script: script.into(),
        cwd: cwd.into(),
        state_root: state_root.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits::default(),
        correlation: BTreeMap::new(),
    }
}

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
        .execute(request(script, workspace.path(), state.path()))
        .await
        .unwrap()
}

fn assert_builtin_status(result: &flint_runtime::ExecutionResult, name: &str, status: i64) {
    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{name}");
    assert_eq!(result.shell_exit_code, Some(status as i32), "{name}");
    assert!(result.runtime_error.is_none(), "{name}");
    assert!(!result
        .evidence
        .iter()
        .any(|event| event.kind == "capability_resolution"),
        "{name} fell through to capability resolution");
    assert!(result.evidence.iter().any(|event| {
        event.kind == "command_finished"
            && event.fields.get("command").and_then(serde_json::Value::as_str) == Some(name)
            && event.fields.get("kind").and_then(serde_json::Value::as_str) == Some("builtin")
            && event.fields.get("exitCode").and_then(serde_json::Value::as_i64) == Some(status)
    }), "{name} did not finish as a builtin with status {status}");
}

#[tokio::test]
async fn c24_forms_ignore_arguments_when_invoked_directly() {
    for (script, name, status) in [
        (": first -ignored", ":", 0),
        ("true --ignored", "true", 0),
        ("false argument", "false", 1),
    ] {
        let result = run(script).await;
        assert_builtin_status(&result, name, status);
        assert!(result.stdout.retained.is_empty(), "{script}");
        assert!(result.stderr.retained.is_empty(), "{script}");
    }
}

#[tokio::test]
async fn c24_forms_keep_argument_and_status_semantics_later_in_a_command_list() {
    let result = run(
        "printf start; : --colon; printf 'colon:%s\\n' $?; true --truthy; printf 'true:%s\\n' $?; false --falsehood; printf 'false:%s\\n' $?",
    )
    .await;

    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(
        String::from_utf8_lossy(&result.stdout.retained),
        "startcolon:0\ntrue:0\nfalse:1\n"
    );
    assert!(result.stderr.retained.is_empty());
    assert!(result.runtime_error.is_none());
    assert!(!result
        .evidence
        .iter()
        .any(|event| event.kind == "capability_resolution"));
    for (name, status) in [(":", 0), ("true", 0), ("false", 1)] {
        assert!(result.evidence.iter().any(|event| {
            event.kind == "command_finished"
                && event.fields.get("command").and_then(serde_json::Value::as_str)
                    == Some(name)
                && event.fields.get("kind").and_then(serde_json::Value::as_str)
                    == Some("builtin")
                && event.fields.get("exitCode").and_then(serde_json::Value::as_i64)
                    == Some(status)
        }), "{name} did not finish as a builtin with status {status}");
    }
}
