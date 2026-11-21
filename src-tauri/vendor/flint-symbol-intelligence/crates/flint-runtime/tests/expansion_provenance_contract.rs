use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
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
async fn c04_glob_provenance_is_per_character() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for name in ["aa", "ab", "alpha.txt", "beta.txt", "pre-alpha.txt", "literal-star.txt", "other.bin"] {
        std::fs::write(workspace.path().join(name), name).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let environment = BTreeMap::from([
        (String::from("X"), String::from("a")),
        (String::from("G"), String::from("*.txt")),
        (String::from("STAR"), String::from("*")),
    ]);
    let cases = [
        ("$G", "<alpha.txt>\n<beta.txt>\n<literal-star.txt>\n<pre-alpha.txt>\n"),
        ("\"$G\"", "<*.txt>\n"),
        ("pre$G", "<pre-alpha.txt>\n"),
        ("\"pre-\"$G", "<pre-alpha.txt>\n"),
        ("$STAR\".txt\"", "<alpha.txt>\n<beta.txt>\n<literal-star.txt>\n<pre-alpha.txt>\n"),
        ("$STAR\"literal*\"", "<*literal*>\n"),
        ("\"literal*\"$STAR", "<literal**>\n"),
        ("'literal*'$STAR", "<literal**>\n"),
        ("\\*$G", "<**.txt>\n"),
        ("$G\\*", "<*.txt*>\n"),
        ("$X?", "<aa>\n<ab>\n"),
        ("\"$X\"*", "<aa>\n<ab>\n<alpha.txt>\n"),
        ("$X\"*\"", "<a*>\n"),
        ("\"$X*\"", "<a*>\n"),
        ("\"$X\"[ab]", "<aa>\n<ab>\n"),
        ("$(printf '*.txt')", "<alpha.txt>\n<beta.txt>\n<literal-star.txt>\n<pre-alpha.txt>\n"),
        ("\"pre-\"$(printf '*.txt')", "<pre-alpha.txt>\n"),
    ];
    for (word, expected) in cases {
        let result = host
            .runtime()
            .execute(request(
                &format!("printf '<%s>\\n' {word}"),
                workspace.path(),
                state.path(),
                environment.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "word={word}");
        assert_eq!(result.stdout.retained, expected.as_bytes(), "word={word}");
    }
}

#[tokio::test]
async fn c20_escaped_backslashes_stay_literal_across_runtime_globbing() {
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    let outside = parent.path().join("outside");
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.join("CaseDir/Alpha")).unwrap();
    std::fs::create_dir_all(workspace.join("CaseDir/Beta")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(workspace.join("CaseDir/Alpha/Foo.RS"), "alpha").unwrap();
    std::fs::write(workspace.join("CaseDir/Beta/Foo.RS"), "beta").unwrap();
    std::fs::write(outside.join("Secret.RS"), "outside").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.clone(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for (pattern, expected) in [
        (r"CaseDir\\Alpha\\*.RS", "<CaseDir\\Alpha\\*.RS>\n"),
        (r"..\\outside\\*.RS", "<..\\outside\\*.RS>\n"),
        ("CaseDir/Alpha/*.RS", "<CaseDir/Alpha/Foo.RS>\n"),
        ("CaseDir/*/Foo.RS", "<CaseDir/Alpha/Foo.RS>\n<CaseDir/Beta/Foo.RS>\n"),
    ] {
        let result = host
            .runtime()
            .execute(request(
                &format!("printf '<%s>\\n' {pattern}"),
                &workspace,
                state.path(),
                BTreeMap::new(),
            ))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{pattern}: {result:?}");
        assert_eq!(result.stdout.retained, expected.as_bytes(), "{pattern}");
    }

    #[cfg(windows)]
    {
        let expected = format!(
            "<{}/CaseDir/Alpha/Foo.RS>\n",
            workspace.to_string_lossy().replace('\\', "/")
        );
        for (form, pattern) in [
            (
                "quoted",
                format!("'{}\\CaseDir\\Alpha\\'*.RS", workspace.display()),
            ),
            (
                "unquoted drive",
                format!("{}\\CaseDir\\Alpha\\*.RS", workspace.display()),
            ),
        ] {
            let result = host
                .runtime()
                .execute(request(
                    &format!("printf '<%s>\\n' {pattern}"),
                    &workspace,
                    state.path(),
                    BTreeMap::new(),
                ))
                .await
                .unwrap();
            assert_eq!(result.outcome, ExecutionOutcome::Completed, "{form}: {result:?}");
            assert_eq!(result.stdout.retained, expected.as_bytes(), "{form}");
        }
    }

    // C36 model: printf declares no file reads, so expanding an out-of-root
    // pattern is an UNDECLARED Read effect. The reference host's policy allows
    // the glob effect, and the runtime's filesystem refuses the undeclared
    // candidate read: Failed/IoDenied, fail-closed, nothing emitted.
    let denied = host
        .runtime()
        .execute(request(
            "printf '<%s>\\n' ../outside/*.RS",
            &workspace,
            state.path(),
            BTreeMap::new(),
        ))
        .await
        .unwrap();
    assert_eq!(denied.outcome, ExecutionOutcome::Failed, "{denied:?}");
    assert_eq!(
        denied.runtime_error.as_ref().map(|error| error.code.clone()),
        Some(flint_core::ErrorCode::IoDenied)
    );
    assert!(denied.runtime_error.as_ref().unwrap().steer.is_some());
    assert!(denied.stdout.retained.is_empty());
}
