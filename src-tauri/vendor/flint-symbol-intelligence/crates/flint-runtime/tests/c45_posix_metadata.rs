//! C45 POSIX side of the metadata platform split.
//!
//! `df` is the one metadata builtin whose behavior is deliberately split: the
//! Windows reference queries the volume under the operand, while POSIX refuses
//! because the executed receipt has no POSIX `df` row. The Windows receipt
//! lives in `c45_metadata_parity.rs` and is Windows-only; this asserts the
//! refusal on the platform that refuses, so the split is covered on both sides
//! rather than only on the platform that answers.

#![cfg(not(windows))]

use flint_core::error::ErrorCode;
use flint_runtime::{
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions,
};
use std::collections::BTreeMap;

#[tokio::test]
async fn c45_df_refuses_on_posix() {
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
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    let error = result
        .runtime_error
        .expect("a refusal carries a structured error");
    assert_eq!(error.code, ErrorCode::ExecutionFailed);
    assert!(
        error
            .message
            .starts_with("df: could not query disk space for "),
        "got {:?}",
        error.message
    );
}
