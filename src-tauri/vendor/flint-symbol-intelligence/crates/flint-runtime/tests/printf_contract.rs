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

#[tokio::test]
async fn c26_printf_conversion_escape_and_numeric_matrix() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let invalid_number = host
        .runtime()
        .execute(request(
            r"printf '<%d>\n' not-a-number",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(invalid_number.outcome, ExecutionOutcome::Completed);
    assert_eq!(invalid_number.shell_exit_code, Some(1));
    assert_eq!(invalid_number.stdout.retained, b"<0>\n");
    assert_eq!(
        invalid_number.stderr.retained,
        b"printf: not-a-number: invalid number\n"
    );
    assert!(invalid_number.runtime_error.is_none());

    let partial_number = host
        .runtime()
        .execute(request(
            r"printf '<%d>' 12abc",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(partial_number.outcome, ExecutionOutcome::Completed);
    assert_eq!(partial_number.shell_exit_code, Some(1));
    assert_eq!(partial_number.stdout.retained, b"<12>");
    assert_eq!(
        partial_number.stderr.retained,
        b"printf: 12abc: invalid number\n"
    );

    let invalid_octal = host
        .runtime()
        .execute(request(r"printf '<%d>' 09", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(invalid_octal.shell_exit_code, Some(1));
    assert_eq!(invalid_octal.stdout.retained, b"<0>");
    assert_eq!(
        invalid_octal.stderr.retained,
        b"printf: 09: invalid octal number\n"
    );

    let overflow = host
        .runtime()
        .execute(request(
            r"printf '<%d>' '9223372036854775808'",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(overflow.shell_exit_code, Some(1));
    assert_eq!(overflow.stdout.retained, b"<9223372036854775807>");
    assert_eq!(
        overflow.stderr.retained,
        b"printf: 9223372036854775808: Numerical result out of range\n"
    );

    for (script, expected) in [
        (
            r"printf '<%d>|<%d>|<%d>' 010 0x10 -0x2",
            b"<8>|<16>|<-2>".as_slice(),
        ),
        (
            r"printf '%s|%d|%c|%%' text -007 Ω",
            b"text|-7|\xce|%".as_slice(),
        ),
        (
            r"printf '[%s:%d]\n' first 12 second",
            b"[first:12]\n[second:0]\n".as_slice(),
        ),
        (
            r"printf '<%s|%d|%c>'",
            b"<|0|\0>".as_slice(),
        ),
        (r"printf 'tail%'", b"tail%".as_slice()),
        (
            r"printf 'A\nB\tC\rD\0E\\F\qZ\\'",
            b"A\nB\tC\rD\0E\\F\\qZ\\".as_slice(),
        ),
        (r"printf '\a\b\e\f\v'", b"\x07\x08\x1b\x0c\x0b".as_slice()),
        (r"printf 'x\012y'", b"x\ny".as_slice()),
    ] {
        let result = host
            .runtime()
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap_or_else(|error| panic!("{script}: {error}"));

        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{script}");
        assert_eq!(result.shell_exit_code, Some(0), "{script}");
        assert_eq!(result.stdout.retained, expected, "{script}");
        assert!(result.runtime_error.is_none(), "{script}");
    }
}
