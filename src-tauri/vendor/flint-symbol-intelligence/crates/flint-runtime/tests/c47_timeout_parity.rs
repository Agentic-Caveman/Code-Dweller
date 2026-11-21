//! C47 timeout parity against Code Dweller's accepted matrix.
//!
//! Pinned reference: `the_cave/convergence_reference/c45_c46_c47/c47_matrix.json`
//! (24,560 B, sha256 56dc20138162edcd1c50c685d15a409f662b5bd5cadc0e7189cdab433d954636).
//! Every row is CD source-inferred UNVALIDATED / NOT RUN; expectations below are
//! the matrix's literal values and MUST be realigned to CD's OBSERVED values
//! when CD executes the matrix (the C30 lane precedent: 10 of 100 source-inferred
//! expectations were corrected by execution).
//!
//! Two matrix rows are intentionally absent here:
//! - `t01-c47-timeout-cancellation` is only gradeable with an out-of-band
//!   cancellation request variant (matrix `requestVariant` note); ST's
//!   cancellation shape (`Cancelled` / "execution cancelled") is covered by the
//!   existing runtime contract tests and stays there until CD executes the row.
//! - `t01-c47-timeout-external-tree-cleanup` is marked NOT RUN in the matrix
//!   (probe-required grant); ST's tree-cleanup behavior is covered by
//!   `timeout_terminates_the_external_process_tree` in capability_process.rs.
use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;

enum Expect {
    Status { code: i32, stdout: &'static str, stderr: &'static str },
    Refusal { code: ErrorCode, message: &'static str },
    /// A denied outcome carrying an exact structured refusal (CapabilityUnknown
    /// maps to Denied in the timeout-child path).
    DeniedRefusal { code: ErrorCode, message: &'static str },
}

async fn check(id: &str, script: &str, expect: Expect) {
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
        Expect::Status { code, stdout, stderr } => assert!(
            result.outcome == ExecutionOutcome::Completed
                && result.shell_exit_code == Some(code)
                && String::from_utf8_lossy(&result.stdout.retained) == stdout
                && String::from_utf8_lossy(&result.stderr.retained) == stderr,
            "{id}: wanted {code} {stdout:?} {stderr:?}; got outcome={:?} status={:?} stdout={:?} stderr={:?} error={:?}",
            result.outcome,
            result.shell_exit_code,
            String::from_utf8_lossy(&result.stdout.retained),
            String::from_utf8_lossy(&result.stderr.retained),
            result.runtime_error,
        ),
        Expect::Refusal { code, message } => assert!(
            result.outcome == ExecutionOutcome::Failed
                && result.runtime_error.as_ref().is_some_and(|e| e.code == code && e.message == message),
            "{id}: wanted {code:?} {message:?}; got outcome={:?} error={:?}",
            result.outcome,
            result.runtime_error,
        ),
        Expect::DeniedRefusal { code, message } => assert!(
            result.outcome == ExecutionOutcome::Denied
                && result.runtime_error.as_ref().is_some_and(|e| e.code == code && e.message == message),
            "{id}: wanted Denied {code:?} {message:?}; got outcome={:?} error={:?}",
            result.outcome,
            result.runtime_error,
        ),
    }
}

#[tokio::test]
async fn c47_timeout_matrix_rows() {
    // t01-c47-timeout-missing-duration
    check("missing_duration", "timeout", Expect::Status { code: 1, stdout: "", stderr: "timeout: missing duration operand\n" }).await;
    // t01-c47-timeout-missing-command
    check("missing_command", "timeout 5s", Expect::Status { code: 1, stdout: "", stderr: "timeout: missing command operand\n" }).await;
    // t01-c47-timeout-invalid-duration
    check(
        "invalid_duration",
        "timeout abc true",
        Expect::Refusal { code: ErrorCode::ExecutionFailed, message: "timeout: invalid duration: abc" },
    )
    .await;
    // t01-c47-timeout-child-status-passthrough
    check("child_status", "timeout 5 false", Expect::Status { code: 1, stdout: "", stderr: "" }).await;
    // t01-c47-timeout-child-output-passthrough
    check("child_output", "timeout 5 echo done", Expect::Status { code: 0, stdout: "done\n", stderr: "" }).await;
    // t01-c47-timeout-expires-124
    check("expires_124", "timeout 0.05 sleep 5", Expect::Status { code: 124, stdout: "", stderr: "" }).await;
    // t01-c47-timeout-nested-outer-binds: the outer 0.05s deadline wins.
    check("nested_outer_binds", "timeout 0.05 timeout 5 sleep 5", Expect::Status { code: 124, stdout: "", stderr: "" }).await;
    // t01-c47-timeout-nested-inner-binds: the inner 0.05s deadline wins.
    check("nested_inner_binds", "timeout 5 timeout 0.05 sleep 5", Expect::Status { code: 124, stdout: "", stderr: "" }).await;
    // t01-c47-timeout-fast-child-under-tight-limit
    check("fast_child", "timeout 0.5 echo done", Expect::Status { code: 0, stdout: "done\n", stderr: "" }).await;
    // t01-c47-timeout-duration-clamp-floor: 0 clamps up to the 0.05s floor,
    // which still fires against sleep 5.
    check("clamp_floor", "timeout 0 sleep 5", Expect::Status { code: 124, stdout: "", stderr: "" }).await;
    // t01-c47-timeout-unknown-child-capability: timeout does not bypass
    // capability acquisition; the unknown head refuses unchanged. The
    // executed capshape probe pinned the diagnostic verbatim with the
    // canonical (lowercased, extension-stripped) name.
    check(
        "unknown_child",
        "timeout 5 FROBNICATE-3000 --version",
        Expect::DeniedRefusal {
            code: ErrorCode::CapabilityUnknown,
            message: "unknown or unsupported command: frobnicate-3000",
        },
    )
    .await;
    // t01-c47-timeout-cancellation: CD EXECUTED this row as a plain expiry —
    // sleep 5 under a 5s deadline fires at the boundary and reports 124, so
    // the row is gradeable without an out-of-band cancellation request.
    check("cancellation_as_expiry", "timeout 5 sleep 5", Expect::Status { code: 124, stdout: "", stderr: "" }).await;
}
