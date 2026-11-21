//! C45 df/realpath/readlink/stat parity against Code Dweller's executed receipt.
//!
//! Pinned reference: `the_cave/convergence_reference/c45_c46_c47/`
//! `CD_C45_C46_C47_EXECUTION_RECEIPT.md` (10,662 B,
//! sha256 079c10bbd9c2c9a072140d0c62f255b63171f220455df825f49de553c7242748).
//! Path-bearing outputs are normalized per the matrix's catalogs
//! (`workspace-abs`, `rfc3339-mtime`, `stat-dir-size`, `df-row-windows`).
// The receipt was executed on Windows: it pins `df-row-windows`, backslash
// separators, and Windows OS error strings. POSIX differs by design (`df`
// refuses), so this file is Windows-only. The POSIX side of that split is
// asserted in c45_posix_metadata.rs.
#![cfg(windows)]

use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

enum Expect {
    Ok { status: i32, stdout: Vec<String>, stderr: &'static str },
    Err { code: ErrorCode, message_starts: &'static str, message_ends: &'static str },
}

/// The workspace root the way the runtime displays it: canonicalized with the
/// verbatim prefix stripped (`workspace-abs` normalization).
fn display_root(root: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(root).unwrap();
    let text = canonical.to_string_lossy().into_owned();
    PathBuf::from(text.trim_start_matches(r"\\?\UNC\").trim_start_matches(r"\\?\").to_string())
}

fn strip_verbatim(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    text.trim_start_matches(r"\\?\UNC\").trim_start_matches(r"\\?\").to_string()
}

fn rfc3339_shape(value: &str) -> bool {
    // `Modify: \d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?\+00:00`
    let rest = value.strip_prefix("Modify: ").unwrap_or(value);
    let bytes = rest.as_bytes();
    if bytes.len() < 20 { return false; }
    let digits = |slice: &[u8]| slice.iter().all(|b| b.is_ascii_digit());
    let date_ok = digits(&bytes[0..4]) && bytes[4] == b'-'
        && digits(&bytes[5..7]) && bytes[7] == b'-'
        && digits(&bytes[8..10]) && bytes[10] == b'T';
    let time_ok = digits(&bytes[11..13]) && bytes[13] == b':'
        && digits(&bytes[14..16]) && bytes[16] == b':'
        && digits(&bytes[17..19]);
    let zone_ok = rest[19..].starts_with('+') || rest[19..].starts_with('.');
    date_ok && time_ok && zone_ok
}

async fn check(id: &str, script: &str, fixture: Option<(&str, &[u8])>, expect: Expect) {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    if let Some((path, body)) = fixture {
        std::fs::write(root.path().join(path), body).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: root.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(ExecutionRequest {
            script: script.to_string(),
            cwd: root.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: ExecutionLimits::default(),
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    match expect {
        Expect::Ok { status, stdout, stderr } => {
            assert_eq!(result.outcome, ExecutionOutcome::Completed, "{id}");
            assert_eq!(result.shell_exit_code, Some(status), "{id}");
            let got = String::from_utf8_lossy(&result.stdout.retained).into_owned();
            let lines: Vec<String> = if got.is_empty() { Vec::new() } else { got.lines().map(String::from).collect() };
            assert_eq!(lines.len(), stdout.len(), "{id}: stdout line count {got:?}");
            for (i, (got_line, want)) in lines.iter().zip(stdout.iter()).enumerate() {
                if want == "<RFC3339>" {
                    assert!(rfc3339_shape(got_line), "{id}: line {i} is not an RFC3339 mtime: {got_line:?}");
                } else if want.starts_with("<SIZE_TAB>") {
                    assert!(
                        got_line.starts_with("  Size: ") && got_line.contains(want.trim_start_matches("<SIZE_TAB>")),
                        "{id}: line {i} is not the fs-dependent size line: {got_line:?}"
                    );
                } else {
                    assert_eq!(got_line, want, "{id}: line {i}");
                }
            }
            assert_eq!(String::from_utf8_lossy(&result.stderr.retained), stderr, "{id}: stderr");
        }
        Expect::Err { code, message_starts, message_ends } => {
            let error = result.runtime_error.as_ref().unwrap_or_else(|| panic!("{id}: expected a refusal"));
            assert_eq!(error.code, code, "{id}: code");
            assert!(
                error.message.starts_with(message_starts) && error.message.ends_with(message_ends),
                "{id}: message {:?} does not match {message_starts:?}..{message_ends:?}",
                error.message
            );
        }
    }
}

#[tokio::test]
async fn c45_metadata_rows_match_the_executed_reference() {
    // t01-c45-df-default: pinned header + one volume row whose numbers are
    // machine-specific (`df-row-windows`).
    {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: root.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
        let result = host
            .runtime()
            .execute(ExecutionRequest {
                script: "df".to_string(),
                cwd: root.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed);
        assert_eq!(result.shell_exit_code, Some(0));
        let text = String::from_utf8_lossy(&result.stdout.retained).into_owned();
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("Filesystem     1K-blocks       Used  Available Use% Mounted on"),
            "pinned df header, got {text:?}"
        );
        let row = lines.next().expect("one volume row");
        let mount = format!("{}\\.", strip_verbatim(root.path()));
        let tokens: Vec<&str> = row.split_whitespace().collect();
        assert_eq!(tokens.len(), 6, "volume row shape: {row:?}");
        assert_eq!(tokens[0], "volume", "volume row shape: {row:?}");
        assert!(tokens[1].parse::<u64>().is_ok() && tokens[2].parse::<u64>().is_ok()
            && tokens[3].parse::<u64>().is_ok(), "numeric fields: {row:?}");
        let pct = tokens[4].strip_suffix('%').expect("Use% field");
        assert!(pct.parse::<u64>().is_ok(), "Use% field: {row:?}");
        assert_eq!(tokens[5], mount, "mount point is the workspace: {row:?}");
        assert!(lines.next().is_none(), "exactly one row: {text:?}");
        assert_eq!(String::from_utf8_lossy(&result.stderr.retained), "");
    }

    // t01-c45-df-dot-operand: same shape with the `.` operand.
    {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: root.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
        let result = host
            .runtime()
            .execute(ExecutionRequest {
                script: "df .".to_string(),
                cwd: root.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed);
        assert_eq!(result.shell_exit_code, Some(0));
        let text = String::from_utf8_lossy(&result.stdout.retained).into_owned();
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("Filesystem     1K-blocks       Used  Available Use% Mounted on"),
            "pinned df header, got {text:?}"
        );
        let row = lines.next().expect("one volume row");
        let mount = format!("{}\\.", strip_verbatim(root.path()));
        let tokens: Vec<&str> = row.split_whitespace().collect();
        assert_eq!(tokens.len(), 6, "volume row shape: {row:?}");
        assert_eq!(tokens[0], "volume", "volume row shape: {row:?}");
        assert!(tokens[1].parse::<u64>().is_ok() && tokens[2].parse::<u64>().is_ok()
            && tokens[3].parse::<u64>().is_ok(), "numeric fields: {row:?}");
        assert!(tokens[4].strip_suffix('%').is_some_and(|p| p.parse::<u64>().is_ok()), "Use%: {row:?}");
        assert_eq!(tokens[5], mount, "mount point is the workspace: {row:?}");
        assert!(lines.next().is_none(), "exactly one row: {text:?}");
    }

    // t01-c45-df-missing-target: the query refuses with the joined path.
    check(
        "df_missing",
        "df no-such-dir",
        None,
        Expect::Err {
            code: ErrorCode::ExecutionFailed,
            message_starts: "df: could not query disk space for ",
            message_ends: "no-such-dir",
        },
    )
    .await;

    // t01-c45-realpath-dot: the workspace itself, verbatim prefix stripped.
    {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: root.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
        let result = host
            .runtime()
            .execute(ExecutionRequest {
                script: "realpath .".to_string(),
                cwd: root.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed);
        assert_eq!(result.shell_exit_code, Some(0));
        let expected = format!("{}\n", strip_verbatim(&display_root(root.path())));
        assert_eq!(String::from_utf8_lossy(&result.stdout.retained), expected);
    }

    // t01-c45-realpath-file
    {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), b"hello\n").unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: root.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
        let result = host
            .runtime()
            .execute(ExecutionRequest {
                script: "realpath a.txt".to_string(),
                cwd: root.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();
        assert_eq!(result.shell_exit_code, Some(0));
        let expected = format!("{}\\a.txt\n", strip_verbatim(&display_root(root.path())));
        assert_eq!(String::from_utf8_lossy(&result.stdout.retained), expected);
    }

    // t01-c45-realpath-missing: the operational open failure.
    check(
        "realpath_missing",
        "realpath no-such-file",
        None,
        Expect::Err {
            code: ErrorCode::ExecutionFailed,
            message_starts: "Flint could not open ",
            message_ends: "no-such-file: The system cannot find the file specified. (os error 2)",
        },
    )
    .await;

    // t01-c45-realpath-no-operand: ok, EMPTY stdout.
    check("realpath_no_operand", "realpath", None, Expect::Ok { status: 0, stdout: Vec::new(), stderr: "" }).await;

    // t01-c45-readlink-regular: SILENT status 1 — empty stdout AND stderr.
    check(
        "readlink_regular",
        "readlink a.txt",
        Some(("a.txt", b"hello\n".as_slice())),
        Expect::Ok { status: 1, stdout: Vec::new(), stderr: "" },
    )
    .await;

    // t01-c45-readlink-missing-operand
    check(
        "readlink_missing_operand",
        "readlink",
        None,
        Expect::Ok { status: 1, stdout: Vec::new(), stderr: "readlink: missing operand\n" },
    )
    .await;

    // t01-c45-readlink-f-canonical: the canonicalization read is NOT in
    // readlink's declared-effect grant.
    check(
        "readlink_f",
        "readlink -f a.txt",
        Some(("a.txt", b"hello\n".as_slice())),
        Expect::Err {
            code: ErrorCode::IoDenied,
            message_starts: "FlintIo rejected an undeclared Read effect on ",
            message_ends: "\\a.txt",
        },
    )
    .await;

    // t01-c45-stat-file
    check(
        "stat_file",
        "stat a.txt",
        Some(("a.txt", b"hello\n".as_slice())),
        Expect::Ok {
            status: 0,
            stdout: vec!["  File: a.txt".into(), "  Size: 6\tregular file".into(), "<RFC3339>".into(), "Access: read-write".into()],
            stderr: "",
        },
    )
    .await;

    // t01-c45-stat-directory: the size is fs-dependent (`stat-dir-size`).
    check(
        "stat_directory",
        "stat .",
        None,
        Expect::Ok {
            status: 0,
            stdout: vec!["  File: .".into(), "<SIZE_TAB>\tdirectory".into(), "<RFC3339>".into(), "Access: read-write".into()],
            stderr: "",
        },
    )
    .await;

    // t01-c45-stat-flag-value-form: a format operand is treated as a PATH;
    // reading it is undeclared and refused.
    check(
        "stat_flag_value",
        "stat -c %s a.txt",
        Some(("a.txt", b"hello\n".as_slice())),
        Expect::Err {
            code: ErrorCode::IoDenied,
            message_starts: "FlintIo rejected an undeclared Read effect on ",
            message_ends: "\\%s",
        },
    )
    .await;

    // t01-c45-stat-no-operand: ok, EMPTY stdout.
    check("stat_no_operand", "stat", None, Expect::Ok { status: 0, stdout: Vec::new(), stderr: "" }).await;
}
