//! Ordered multi-file `grep` semantics transferred from embedded Flint.
//!
//! The standalone implementation used to read only the first file while
//! accepting the whole operand list. These tests pin the embedded/reference
//! contract before the implementation is changed.

use async_trait::async_trait;
use flint_core::ErrorCode;
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityRequest, CapabilityResolution, CapabilityResolver, EventSink,
    EvidenceSink, ExecutionLimits, ExecutionOutcome, ExecutionRequest, FlintRuntime, HostError,
    LocalHost, LocalHostOptions, PolicyDecision, PolicyEngine, RuntimeEvent, WorkspaceMutationEvent,
    WorkspaceMutationSink,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

const SETUP: &str =
    "printf 'needle-a\\n' > a.txt; printf 'needle-b\\n' > b.txt; printf 'other\\n' > none.txt";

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

fn stdout(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stdout.retained).into_owned()
}

fn stderr(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stderr.retained).into_owned()
}

#[tokio::test]
async fn matching_files_are_searched_in_operand_order_with_prefixes() {
    let result = run(&format!("{SETUP}; grep needle a.txt b.txt")).await;

    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "a.txt:needle-a\nb.txt:needle-b\n");
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn later_match_is_found_when_the_first_file_has_no_match() {
    let result = run(&format!("{SETUP}; grep needle none.txt b.txt")).await;

    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "b.txt:needle-b\n");
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn an_earlier_match_survives_a_later_nonmatching_file() {
    let result = run(&format!("{SETUP}; grep needle a.txt none.txt")).await;

    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "a.txt:needle-a\n");
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn no_matching_file_returns_status_one_without_diagnostics() {
    let result = run(&format!("{SETUP}; grep needle none.txt none.txt")).await;

    assert_eq!(result.shell_exit_code, Some(1));
    assert_eq!(stdout(&result), "");
    assert_eq!(stderr(&result), "");
}

#[tokio::test]
async fn missing_then_matching_file_keeps_the_match_and_returns_status_two() {
    // Embedded Flint bases automatic prefixes on successfully searchable
    // targets. With one valid target left after the missing operand, its
    // output is unprefixed; Git grep's original-operand rule is recorded as a
    // deliberate reference difference rather than broadened in this slice.
    let result = run(&format!("{SETUP}; grep needle missing.txt b.txt")).await;

    assert_eq!(result.shell_exit_code, Some(2));
    assert_eq!(stdout(&result), "needle-b\n");
    assert_eq!(stderr(&result), "grep: missing.txt: No such file or directory\n");
}

#[tokio::test]
async fn matching_then_missing_file_keeps_ordered_output_and_status_two() {
    let result = run(&format!("{SETUP}; grep needle a.txt missing.txt")).await;

    assert_eq!(result.shell_exit_code, Some(2));
    assert_eq!(stdout(&result), "needle-a\n");
    assert_eq!(stderr(&result), "grep: missing.txt: No such file or directory\n");
}

#[tokio::test]
async fn several_valid_files_are_processed_before_a_failing_operand() {
    let result = run(&format!("{SETUP}; grep needle a.txt b.txt missing.txt")).await;

    assert_eq!(result.shell_exit_code, Some(2));
    assert_eq!(stdout(&result), "a.txt:needle-a\nb.txt:needle-b\n");
    assert_eq!(stderr(&result), "grep: missing.txt: No such file or directory\n");
}

#[tokio::test]
async fn multiple_failures_keep_operand_order_in_stderr() {
    let result = run(&format!(
        "{SETUP}; grep needle missing-a.txt missing-b.txt a.txt"
    ))
    .await;

    assert_eq!(result.shell_exit_code, Some(2));
    assert_eq!(stdout(&result), "needle-a\n");
    assert_eq!(
        stderr(&result),
        "grep: missing-a.txt: No such file or directory\ngrep: missing-b.txt: No such file or directory\n"
    );
}

#[tokio::test]
async fn line_numbers_keep_the_filename_then_line_number_prefix_order() {
    let result = run(&format!("{SETUP}; grep -n needle a.txt b.txt")).await;

    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "a.txt:1:needle-a\nb.txt:1:needle-b\n");
    assert_eq!(stderr(&result), "");
}

struct AllowCapabilities;

#[async_trait]
impl CapabilityResolver for AllowCapabilities {
    async fn resolve(
        &self,
        _request: CapabilityRequest,
    ) -> Result<CapabilityResolution, HostError> {
        Ok(CapabilityResolution::Unknown)
    }
}

struct DenySecondRead {
    requests: Arc<Mutex<Vec<AuthorizationRequest>>>,
}

#[async_trait]
impl PolicyEngine for DenySecondRead {
    async fn evaluate(
        &self,
        request: AuthorizationRequest,
    ) -> Result<PolicyDecision, HostError> {
        let deny = matches!(
            &request,
            AuthorizationRequest::FileRead { path, .. } if path.ends_with("b.txt")
        );
        self.requests.lock().unwrap().push(request);
        if deny {
            Ok(PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "second grep operand denied".into(),
                steer: None,
            })
        } else {
            Ok(PolicyDecision::Allow)
        }
    }
}

struct NoopEvidence;

#[async_trait]
impl EvidenceSink for NoopEvidence {
    async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct NoopEvents;

#[async_trait]
impl EventSink for NoopEvents {
    async fn emit(&self, _event: RuntimeEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct NoopMutations;

#[async_trait]
impl WorkspaceMutationSink for NoopMutations {
    async fn append(&self, _event: WorkspaceMutationEvent) -> Result<(), HostError> {
        Ok(())
    }
}

#[tokio::test]
async fn denied_second_operand_is_authorized_and_denied_before_search() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("a.txt"), "needle-a\n").unwrap();
    std::fs::write(workspace.path().join("b.txt"), "needle-b\n").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(DenySecondRead {
            requests: requests.clone(),
        }))
        .capability_resolver(Arc::new(AllowCapabilities))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(NoopMutations))
        .build()
        .unwrap();

    let result = runtime
        .execute(request(
            "grep needle a.txt b.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.runtime_error.unwrap().code, ErrorCode::PolicyDenied);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(matches!(
        &requests[0],
        AuthorizationRequest::FileRead { path, .. } if path.ends_with("a.txt")
    ));
    assert!(matches!(
        &requests[1],
        AuthorizationRequest::FileRead { path, .. } if path.ends_with("b.txt")
    ));
}
