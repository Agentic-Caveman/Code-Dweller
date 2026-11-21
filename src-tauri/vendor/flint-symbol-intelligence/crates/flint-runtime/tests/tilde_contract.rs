use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

fn request(
    script: &str,
    cwd: &Path,
    state: &Path,
    environment: BTreeMap<String, String>,
) -> ExecutionRequest {
    ExecutionRequest {
        script: script.into(),
        cwd: cwd.into(),
        state_root: state.into(),
        environment,
        limits: ExecutionLimits {
            timeout: Duration::from_secs(2),
            ..ExecutionLimits::default()
        },
        correlation: BTreeMap::new(),
    }
}

#[tokio::test]
async fn c05_tilde_contract_uses_controlled_home_state_and_boundaries() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let home = BTreeMap::from([
        (String::from("HOME"), String::from("C:/home-a")),
        (String::from("USERPROFILE"), String::from("C:/home-b")),
    ]);
    for (word, expected) in [
        ("~", "<C:/home-a>\n"),
        ("~/file", "<C:/home-a/file>\n"),
        ("~/dir/file", "<C:/home-a/dir/file>\n"),
        ("pre~", "<pre~>\n"),
        ("x/~", "<x/~>\n"),
        ("\"~\"", "<~>\n"),
        ("'~'", "<~>\n"),
        (r"\~", "<~>\n"),
        ("~user", "<~user>\n"),
        ("~+", "<~+>\n"),
        ("~-", "<~->\n"),
        (r"~/a\ b", "<C:/home-a/a b>\n"),
        ("\"~/a b\"", "<~/a b>\n"),
    ] {
        let result = host
            .runtime()
            .execute(request(
                &format!("printf '<%s>\\n' {word}"),
                workspace.path(),
                state.path(),
                home.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "word={word}");
        assert_eq!(result.shell_exit_code, Some(0), "word={word}");
        assert_eq!(result.stdout.retained, expected.as_bytes(), "word={word}");
        assert!(result.stderr.retained.is_empty(), "word={word}");
    }

    let fallback = BTreeMap::from([(String::from("USERPROFILE"), String::from("C:/home-b"))]);
    let result = host
        .runtime()
        .execute(request(
            "printf '<%s>\\n' ~",
            workspace.path(),
            state.path(),
            fallback,
        ))
        .await
        .unwrap();
    assert_eq!(result.stdout.retained, b"<C:/home-b>\n");

    let empty_home = BTreeMap::from([
        (String::from("HOME"), String::new()),
        (String::from("USERPROFILE"), String::from("C:/home-b")),
    ]);
    let result = host
        .runtime()
        .execute(request(
            "printf '[%s][%s]\\n' ~ marker",
            workspace.path(),
            state.path(),
            empty_home,
        ))
        .await
        .unwrap();
    assert_eq!(result.stdout.retained, b"[][marker]\n");

    let result = host
        .runtime()
        .execute(request(
            "printf '<%s>\\n' ~",
            workspace.path(),
            state.path(),
            BTreeMap::new(),
        ))
        .await
        .unwrap();
    assert_eq!(result.stdout.retained, b"<~>\n");

    for (environment, word, expected) in [
        (
            BTreeMap::from([(String::from("HOME"), String::from("C:/Users/Test Home"))]),
            "~",
            "<C:/Users/Test Home>\n",
        ),
        (
            BTreeMap::from([(String::from("HOME"), String::from(r"C:\Users\Test Home"))]),
            "~",
            "<C:\\Users\\Test Home>\n",
        ),
        (
            BTreeMap::from([(String::from("HOME"), String::from("C:/home-a/"))]),
            "~/file",
            "<C:/home-a//file>\n",
        ),
    ] {
        let result = host
            .runtime()
            .execute(request(
                &format!("printf '<%s>\\n' {word}"),
                workspace.path(),
                state.path(),
                environment,
            ))
            .await
            .unwrap();
        assert_eq!(result.stdout.retained, expected.as_bytes(), "word={word}");
    }
}

#[tokio::test]
async fn c05_tilde_uses_mutable_shell_state_and_nested_isolation() {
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
            "HOME=C:/first; printf '<%s>\\n' ~; HOME=C:/second; printf '<%s>\\n' ~; printf '<%s>|<%s>\\n' \"$(HOME=C:/inner; printf '%s' ~)\" ~",
            workspace.path(),
            state.path(),
            BTreeMap::from([(String::from("USERPROFILE"), String::from("C:/fallback"))]),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(
        result.stdout.retained,
        b"<C:/first>\n<C:/second>\n<C:/inner>|<C:/second>\n"
    );
}
